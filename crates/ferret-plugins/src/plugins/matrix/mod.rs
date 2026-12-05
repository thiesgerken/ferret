//! The joined rooms of one Matrix account, read over the client-server API. The homeserver is
//! their origin: most rooms are portals of bridges, which ferret neither runs nor configures.

mod content;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use ferret_api::internal::RunStats;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{StatusCode, Url};
use schemars::JsonSchema;
use serde::{
    Deserialize, Serialize,
    de::{DeserializeOwned, IgnoredAny},
};
use serde_json::{Map, Value, json};

use super::{
    Outcome, PluginError, Run,
    chat::{self, Changes, ChatOrigin, Cursor, Segments, Settings},
};
use content::{Classified, Content, Event};

pub const NAME: &str = "matrix";
const MAX_REQUESTS: usize = 20_000;
const CURSOR_VERSION: u32 = 1;
/// A `/sync` filter that leaves out every room: what it returns is just the current token.
const HEAD_FILTER: &str =
    r#"{"room":{"rooms":[]},"presence":{"types":[]},"account_data":{"types":[]}}"#;
/// A `/sync` filter that keeps each room's part of the response small: it only has to tell
/// which rooms changed, never what they contain. Left rooms are left out by default, but a leave
/// is a change.
const CHANGES_FILTER: &str = r#"{"room":{"include_leave":true,"timeline":{"limit":1},"state":{"lazy_load_members":true},"ephemeral":{"types":[]},"account_data":{"types":[]}},"presence":{"types":[]},"account_data":{"types":[]}}"#;
/// Events per `/messages` page; homeservers cap it lower if they want.
const PAGE_EVENTS: &str = "1000";
/// The sub-source of rooms without a bridge.
const NATIVE: &str = "native";
/// What matrix.to permalinks percent-encode in an identifier, as its own links do.
const PERMALINK: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'!')
    .remove(b'$')
    .remove(b'-')
    .remove(b'_')
    .remove(b'.');

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Matrix account")]
pub struct MatrixConfig {
    /// The homeserver's client-server API root, reached directly by the worker.
    homeserver_url: String,
    /// An access token of the account, with full access to it.
    #[schemars(extend("writeOnly" = true))]
    access_token: String,
    /// The account's full user ID; the homeserver's `/whoami` must return it.
    #[schemars(extend("pattern" = "^@[^:]+:.+$", "x-ferret-preserve-credentials" = true))]
    expected_user_id: String,
    /// Exact room IDs the account has joined. Empty includes every unencrypted room.
    #[serde(default)]
    #[schemars(extend("x-ferret-preserve-credentials" = true))]
    allow_chats: BTreeSet<String>,
    /// Exact room IDs. Takes precedence over allow_chats; unknown IDs fail closed.
    #[serde(default)]
    #[schemars(extend("x-ferret-preserve-credentials" = true))]
    block_chats: BTreeSet<String>,
}

/// A joined room as its current state describes it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Room {
    id: String,
    name: Option<String>,
    encrypted: bool,
    space: bool,
    /// The protocol ID of the bridge whose portal this room is, from `m.bridge`.
    network: Option<String>,
    bridgebot: Option<String>,
    /// Everyone with a membership in the room, current or past.
    members: BTreeMap<String, Member>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Member {
    name: Option<String>,
    joined: bool,
}

impl Room {
    fn network(&self) -> &str {
        self.network.as_deref().unwrap_or(NATIVE)
    }

    /// The joined members other than the account and the bridge bot.
    fn others<'a>(&'a self, account: &'a str) -> impl Iterator<Item = (&'a str, &'a Member)> {
        self.members
            .iter()
            .filter(move |(id, member)| {
                member.joined && *id != account && Some(*id) != self.bridgebot.as_ref()
            })
            .map(|(id, member)| (id.as_str(), member))
    }

    fn direct(&self, account: &str) -> bool {
        self.others(account).count() == 1
    }

    /// The room name, else the other member's display name in a direct chat, else the room ID.
    fn title<'a>(&'a self, account: &'a str) -> Option<&'a str> {
        self.name.as_deref().or_else(|| {
            self.direct(account)
                .then(|| self.others(account).next())
                .flatten()
                .and_then(|(_, member)| member.name.as_deref())
        })
    }

    /// `Me` for the account, else the member's current display name, else the user ID.
    fn sender(&self, account: &str, user: &str) -> String {
        if user == account {
            return "Me".to_owned();
        }
        self.members
            .get(user)
            .and_then(|member| member.name.clone())
            .unwrap_or_else(|| user.to_owned())
    }
}

#[derive(Deserialize)]
struct WhoAmI {
    user_id: String,
}

#[derive(Deserialize)]
struct JoinedRooms {
    joined_rooms: Vec<String>,
}

#[derive(Deserialize)]
struct StateEvent {
    #[serde(rename = "type")]
    kind: String,
    state_key: String,
    content: Value,
}

#[derive(Deserialize)]
struct SyncResponse {
    next_batch: String,
    #[serde(default)]
    rooms: SyncRooms,
}

#[derive(Default, Deserialize)]
struct SyncRooms {
    #[serde(default)]
    join: BTreeMap<String, JoinedRoom>,
    #[serde(default)]
    leave: BTreeMap<String, IgnoredAny>,
}

#[derive(Deserialize)]
struct JoinedRoom {
    #[serde(default)]
    timeline: SyncEvents,
    #[serde(default)]
    state: SyncEvents,
}

impl JoinedRoom {
    /// Whether anything happened in the room, rather than only to its counters.
    fn changed(&self) -> bool {
        !self.timeline.events.is_empty() || !self.state.events.is_empty()
    }
}

#[derive(Default, Deserialize)]
struct SyncEvents {
    #[serde(default)]
    events: Vec<IgnoredAny>,
}

#[derive(Deserialize)]
struct Context {
    event: Event,
    end: String,
}

#[derive(Deserialize)]
struct MessagesPage {
    chunk: Vec<Event>,
    end: Option<String>,
}

struct Homeserver {
    http: reqwest::Client,
    /// The client-server API root.
    api: Url,
    access_token: String,
    expected_user_id: String,
    requests: AtomicUsize,
    /// Where appending to each room starts, kept from run to run.
    anchors: Mutex<BTreeMap<String, Anchor>>,
    /// The rooms this run rebuilt and appended to, for the run log.
    rebuilt: Mutex<BTreeSet<String>>,
    appended: Mutex<BTreeSet<String>>,
}

/// Where a room's last read ended: what appending to it reads again, and what it reads anew.
#[derive(Clone, Serialize, Deserialize)]
struct Anchor {
    /// The event that opens the room's last segment. Segments are cut greedily from the start,
    /// so appending re-renders the last segment from here and never moves an earlier boundary.
    opener: String,
    /// The room's last event the read saw, of any type: what comes after it is new.
    last: String,
}

/// What a run keeps for the next one.
#[derive(Serialize, Deserialize)]
struct State {
    #[serde(flatten)]
    cursor: Cursor<Room, String>,
    anchors: BTreeMap<String, Anchor>,
}

impl Homeserver {
    async fn get<T: DeserializeOwned>(
        &self,
        path: &[&str],
        params: &[(&str, &str)],
    ) -> Result<T, PluginError> {
        Self::json(self.request(path, params).await?).await
    }

    async fn request(
        &self,
        path: &[&str],
        params: &[(&str, &str)],
    ) -> Result<reqwest::Response, PluginError> {
        if self.requests.fetch_add(1, Ordering::Relaxed) >= MAX_REQUESTS {
            return Err("Matrix request budget exhausted; no sweep".into());
        }
        let mut url = self.api.clone();
        url.path_segments_mut()
            .expect("an HTTP(S) URL has path segments")
            .extend(["_matrix", "client", "v3"])
            .extend(path);
        Ok(self
            .http
            .get(url)
            .bearer_auth(&self.access_token)
            .query(params)
            .send()
            .await
            .map_err(|_| "Matrix homeserver request failed")?)
    }

    async fn json<T: DeserializeOwned>(response: reqwest::Response) -> Result<T, PluginError> {
        let status = response.status();
        if !status.is_success() {
            let errcode = response
                .json::<Value>()
                .await
                .ok()
                .and_then(|body| body["errcode"].as_str().map(str::to_owned))
                .unwrap_or_default();
            return Err(format!("Matrix homeserver returned HTTP {status} {errcode}; check the homeserver URL, the access token and that the account is still in the room").into());
        }
        response
            .json()
            .await
            .map_err(|_| "Matrix homeserver returned invalid data".into())
    }

    /// A room's events in timeline order, all of them or those after the pagination token
    /// `from`. ponytail: they are held in memory, because an edit can arrive any time after its
    /// original. Read the room twice, edits first, if rooms outgrow that.
    async fn timeline(
        &self,
        room: &str,
        mut from: Option<String>,
    ) -> Result<Vec<Event>, PluginError> {
        let mut events = Vec::new();
        loop {
            let mut params = vec![("dir", "f"), ("limit", PAGE_EVENTS)];
            if let Some(from) = &from {
                params.push(("from", from));
            }
            let page: MessagesPage = self.get(&["rooms", room, "messages"], &params).await?;
            events.extend(page.chunk);
            // Only an omitted `end` ends the timeline: a page can come back empty with more
            // behind it. A repeated token would loop forever.
            match page.end {
                Some(end) if from.as_ref() != Some(&end) => from = Some(end),
                _ => return Ok(events),
            }
        }
    }

    /// Puts the segments of a room's `events`, which start where a segment opens, and remembers
    /// where the next append starts.
    async fn index(
        &self,
        run: &Run,
        room: &Room,
        events: &[Event],
        stats: &mut RunStats,
    ) -> Result<(), PluginError> {
        let account = self.expected_user_id.as_str();
        let kind = if room.direct(account) {
            "direct"
        } else {
            "group"
        };
        let shared = chat::Chat::new(&room.id, kind, room.title(account));
        let source = Self::source(&run.source, room);
        let mut segments = Segments::new(&source, &shared);
        for message in messages(room, account, events) {
            if let Some(document) = segments.push(message)? {
                chat::put(run, &document, stats).await?;
            }
        }
        let last_segment = segments.finish();
        let anchor = last_segment
            .as_ref()
            .zip(events.last())
            .map(|(segment, last)| Anchor {
                opener: segment.meta["first_message_id"]
                    .as_str()
                    .expect("a segment names its first message")
                    .to_owned(),
                last: last.event_id.clone(),
            });
        if let Some(document) = last_segment {
            chat::put(run, &document, stats).await?;
        }
        let mut anchors = self.anchors.lock().expect("the anchors' lock");
        match anchor {
            Some(anchor) => anchors.insert(room.id.clone(), anchor),
            None => anchors.remove(&room.id),
        };
        Ok(())
    }

    /// The current sync token, with the rooms changed since `since`, if given.
    async fn sync(&self, since: Option<&str>) -> Result<SyncResponse, PluginError> {
        let filter = if since.is_some() {
            CHANGES_FILTER
        } else {
            HEAD_FILTER
        };
        let mut params = vec![("timeout", "0"), ("filter", filter)];
        params.extend(since.map(|since| ("since", since)));
        let response = self.request(&["sync"], &params).await?;
        if rejects_token(since.is_some(), response.status()) {
            return Err(Box::new(chat::Expired));
        }
        Self::json(response).await
    }

    /// Fails unless the token belongs to `expected_user_id`, so a token of another account never
    /// sweeps the source.
    async fn whoami(&self) -> Result<(), PluginError> {
        let whoami: WhoAmI = self.get(&["account", "whoami"], &[]).await?;
        if whoami.user_id != self.expected_user_id {
            return Err("Matrix access token does not belong to expected_user_id; check the token before deliberately updating the connection configuration".into());
        }
        Ok(())
    }

    async fn room(&self, id: String) -> Result<Room, PluginError> {
        let state: Vec<StateEvent> = self.get(&["rooms", &id, "state"], &[]).await?;
        let mut room = Room {
            id,
            name: None,
            encrypted: false,
            space: false,
            network: None,
            bridgebot: None,
            members: BTreeMap::new(),
        };
        for event in state {
            let text = |key: &str| {
                event.content[key]
                    .as_str()
                    .filter(|text| !text.trim().is_empty())
                    .map(str::to_owned)
            };
            match event.kind.as_str() {
                "m.room.name" => room.name = text("name"),
                "m.room.encryption" => room.encrypted = true,
                "m.room.create" => room.space = event.content["type"] == "m.space",
                // Empty content is cleared state: the room is no longer a portal. Of several bridge
                // events, whichever the homeserver lists first wins (ponytail: a portal of two
                // bridges is unheard of).
                "m.bridge"
                    if room.network.is_none()
                        && event
                            .content
                            .as_object()
                            .is_some_and(|content| !content.is_empty()) =>
                {
                    let network = event.content["protocol"]["id"]
                        .as_str()
                        .ok_or("Matrix bridge state lacks its protocol ID")?;
                    if network.is_empty() || network.contains('/') || network != network.trim() {
                        return Err(format!(
                            "Matrix bridge protocol ID {network:?} cannot name a source"
                        )
                        .into());
                    }
                    room.network = Some(network.to_owned());
                    room.bridgebot = text("bridgebot");
                }
                "m.room.member" => {
                    let member = Member {
                        name: text("displayname"),
                        joined: event.content["membership"] == "join",
                    };
                    room.members.insert(event.state_key, member);
                }
                _ => {}
            }
        }
        Ok(room)
    }
}

impl ChatOrigin for Homeserver {
    type Chat = Room;
    /// A `/sync` token: the change journal is `/sync` itself.
    type Checkpoint = String;

    /// Joined rooms with timeline or state events since `after` changed, and so did the rooms
    /// the account left.
    async fn changes(&self, after: Option<&String>) -> Result<Changes<String>, PluginError> {
        self.whoami().await?;
        let sync = self.sync(after.map(String::as_str)).await?;
        let changed = sync
            .rooms
            .join
            .into_iter()
            .filter(|(_, room)| room.changed())
            .map(|(id, _)| id);
        Ok(Changes {
            high: sync.next_batch,
            chats: changed.chain(sync.rooms.leave.into_keys()).collect(),
            status: format!("Matrix account {}", self.expected_user_id),
        })
    }

    /// Reads the state of the joined rooms that changed or are new, and takes the others from
    /// `previous`.
    async fn chats(
        &self,
        previous: Option<&BTreeMap<String, Room>>,
        changed: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, Room>, PluginError> {
        if let Some(previous) = previous
            && changed.is_empty()
        {
            return Ok(previous.clone());
        }
        let joined: JoinedRooms = self.get(&["joined_rooms"], &[]).await?;
        let mut rooms = BTreeMap::new();
        for id in joined.joined_rooms {
            let unchanged = previous
                .and_then(|previous| previous.get(&id))
                .filter(|_| !changed.contains(&id));
            let room = match unchanged {
                Some(room) => room.clone(),
                None => self.room(id.clone()).await?,
            };
            rooms.insert(id, room);
        }
        Ok(rooms)
    }

    async fn recheck(&self, _: &String) -> Result<(), PluginError> {
        self.whoami().await
    }

    fn indexable(room: &Room) -> bool {
        !room.encrypted && !room.space
    }

    fn source(root: &str, room: &Room) -> String {
        format!("{root}/{}", room.network())
    }

    /// Reads the whole room. ponytail: this is the ceiling of every change that doesn't only
    /// append, such as an edit, a redaction or a rename, however small: a years-long chat is read
    /// in full. Chats with disappearing messages, whose bridges redact them on expiry, mostly
    /// take this path.
    async fn ingest_chat(
        &self,
        run: &Run,
        room: &Room,
        stats: &mut RunStats,
    ) -> Result<(), PluginError> {
        let events = self.timeline(&room.id, None).await?;
        self.index(run, room, &events, stats).await?;
        self.rebuilt
            .lock()
            .expect("the rebuilt rooms' lock")
            .insert(room.id.clone());
        Ok(())
    }

    /// Reads from the event that opens the room's last segment, and appends if everything after
    /// what the last read saw only adds messages or things segments skip.
    async fn append_chat(
        &self,
        run: &Run,
        room: &Room,
        stats: &mut RunStats,
    ) -> Result<bool, PluginError> {
        let anchor = self
            .anchors
            .lock()
            .expect("the anchors' lock")
            .get(&room.id)
            .cloned();
        let Some(anchor) = anchor else {
            return Ok(false);
        };
        let response = self
            .request(
                &["rooms", &room.id, "context", &anchor.opener],
                &[("limit", "0")],
            )
            .await?;
        // The opener can be gone (purged history) or hidden (history visibility): the room is
        // rebuilt then, rather than failing the run and with it every room's cursor.
        if matches!(
            response.status(),
            StatusCode::NOT_FOUND | StatusCode::FORBIDDEN
        ) {
            return Ok(false);
        }
        let context: Context = Self::json(response).await?;
        let mut events = vec![context.event];
        events.extend(self.timeline(&room.id, Some(context.end)).await?);
        let Some(seen) = events
            .iter()
            .position(|event| event.event_id == anchor.last)
        else {
            return Ok(false);
        };
        if !events[seen + 1..].iter().all(Event::appends) {
            return Ok(false);
        }
        self.index(run, room, &events, stats).await?;
        self.appended
            .lock()
            .expect("the appended rooms' lock")
            .insert(room.id.clone());
        Ok(true)
    }
}

/// A room's messages as segments show them, in timeline order: each with the content of its
/// latest edit. Matrix counts only edits by the original's sender, and the latest is the one
/// with the highest timestamp, then event ID.
fn messages<'a>(room: &Room, account: &str, events: &'a [Event]) -> Vec<chat::Message<'a>> {
    let classified: Vec<_> = events
        .iter()
        .map(|event| (event, event.classify()))
        .collect();
    let mut senders = HashMap::new();
    let mut latest_edits: HashMap<&str, (&Event, &Content)> = HashMap::new();
    for (event, classified) in &classified {
        match classified {
            Classified::Message(_) => {
                senders.insert(event.event_id.as_str(), event.sender.as_str());
            }
            Classified::Edit { original, content }
                if senders.get(original) == Some(&event.sender.as_str())
                    && latest_edits.get(original).is_none_or(|(latest, _)| {
                        (latest.origin_server_ts, &latest.event_id)
                            < (event.origin_server_ts, &event.event_id)
                    }) =>
            {
                latest_edits.insert(original, (event, content));
            }
            _ => {}
        }
    }
    classified
        .iter()
        .filter_map(|(event, classified)| {
            let Classified::Message(original) = classified else {
                return None;
            };
            let edit = latest_edits.get(event.event_id.as_str());
            let Content { body, attachment } = edit.map_or(original, |(_, content)| content);
            Some(chat::Message {
                id: event.event_id.clone(),
                sender: room.sender(account, &event.sender),
                ts: event.origin_server_ts.div_euclid(1_000),
                edited: edit.is_some(),
                attachments: attachment.iter().cloned().collect(),
                body: *body,
                segment_meta: Map::from_iter([("network".to_owned(), json!(room.network()))]),
                url: Some(permalink(&room.id, &event.event_id)),
            })
        })
        .collect()
}

/// Whether a `/sync` response rejects its `since` token. Only one with a token can: a full
/// reconciliation's first `/sync` has none and fails the run on any error. Its drain's `/sync`
/// has one, and a rejection there fails the run because the shared reconciliation restarts only
/// once, so a client error never loops.
fn rejects_token(with_since: bool, status: StatusCode) -> bool {
    with_since
        && status.is_client_error()
        && !matches!(
            status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
        )
}

fn permalink(room: &str, event: &str) -> String {
    format!(
        "https://matrix.to/#/{}/{}",
        utf8_percent_encode(room, PERMALINK),
        utf8_percent_encode(event, PERMALINK)
    )
}

pub async fn run(run: &Run) -> Result<Outcome, PluginError> {
    let config: MatrixConfig = serde_json::from_value(run.config.clone())
        .map_err(|_| "Matrix configuration is invalid")?;
    let url = chat::origin_url("Matrix", &config.homeserver_url)?;
    if config.access_token.trim().is_empty() {
        return Err("Matrix requires an access token".into());
    }
    let settings = Settings {
        url: url.clone(),
        identity: config.expected_user_id,
        allow_chats: config.allow_chats,
        block_chats: config.block_chats,
    };
    let previous = if run.state == json!({}) {
        None
    } else {
        let state: State = serde_json::from_value(run.state.clone())
            .map_err(|_| "Matrix saved cursor is invalid")?;
        if state.cursor.version != CURSOR_VERSION {
            return Err("Matrix saved cursor version is unsupported".into());
        }
        Some(state)
    };
    let homeserver = Homeserver {
        http: chat::http_client()?,
        api: Url::parse(&url)?,
        access_token: config.access_token,
        expected_user_id: settings.identity.clone(),
        requests: AtomicUsize::new(0),
        anchors: Mutex::new(
            previous
                .as_ref()
                .map(|state| state.anchors.clone())
                .unwrap_or_default(),
        ),
        rebuilt: Mutex::default(),
        appended: Mutex::default(),
    };
    let mut stats = RunStats::default();
    let cursor = chat::reconcile(
        run,
        &homeserver,
        &settings,
        previous.as_ref().map(|state| &state.cursor),
        CURSOR_VERSION,
        &mut stats,
    )
    .await?;
    let mut anchors = homeserver.anchors.into_inner().expect("the anchors' lock");
    anchors.retain(|room, _| cursor.chats.contains_key(room));
    run.log.line(format!(
        "{} rooms, {} encrypted rooms skipped, {} rooms rebuilt, {} rooms appended to",
        cursor.chats.len(),
        cursor.chats.values().filter(|room| room.encrypted).count(),
        homeserver
            .rebuilt
            .into_inner()
            .expect("the rebuilt rooms' lock")
            .len(),
        homeserver
            .appended
            .into_inner()
            .expect("the appended rooms' lock")
            .len()
    ));
    Ok(Outcome {
        state: serde_json::to_value(State { cursor, anchors })?,
        stats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "@me:example.org";

    fn room(members: &[(&str, Option<&str>)]) -> Room {
        Room {
            id: "!room:example.org".to_owned(),
            name: None,
            encrypted: false,
            space: false,
            network: Some("whatsapp".to_owned()),
            bridgebot: Some("@whatsappbot:example.org".to_owned()),
            members: members
                .iter()
                .map(|(id, name)| {
                    let member = Member {
                        name: name.map(str::to_owned),
                        joined: true,
                    };
                    ((*id).to_owned(), member)
                })
                .collect(),
        }
    }

    #[test]
    fn a_direct_chat_counts_neither_the_account_nor_the_bridge_bot() {
        let mut room = room(&[
            (ME, Some("Me myself")),
            ("@whatsappbot:example.org", Some("WhatsApp bridge bot")),
            ("@whatsapp_1:example.org", Some("Alice")),
        ]);
        assert!(room.direct(ME));
        assert_eq!(room.title(ME), Some("Alice"));
        room.members.insert(
            "@whatsapp_2:example.org".to_owned(),
            Member {
                name: Some("Bob".to_owned()),
                joined: true,
            },
        );
        assert!(!room.direct(ME));
        assert_eq!(room.title(ME), None);
        room.members
            .get_mut("@whatsapp_2:example.org")
            .unwrap()
            .joined = false;
        assert!(room.direct(ME));
        assert_eq!(room.sender(ME, "@whatsapp_2:example.org"), "Bob");
        assert_eq!(room.sender(ME, ME), "Me");
        assert_eq!(
            room.sender(ME, "@stranger:example.org"),
            "@stranger:example.org"
        );
    }

    #[test]
    fn only_a_sync_from_a_token_can_reject_it() {
        assert!(rejects_token(true, StatusCode::BAD_REQUEST));
        assert!(rejects_token(true, StatusCode::NOT_FOUND));
        // A full reconciliation's first sync fails the run instead of restarting it.
        assert!(!rejects_token(false, StatusCode::BAD_REQUEST));
        for status in [
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::INTERNAL_SERVER_ERROR,
        ] {
            assert!(!rejects_token(true, status), "{status}");
        }
    }

    #[test]
    fn permalinks_encode_the_server_part() {
        assert_eq!(
            permalink("!abc:example.org", "$Ev-en_t"),
            "https://matrix.to/#/!abc%3Aexample.org/$Ev-en_t"
        );
    }

    #[test]
    fn a_message_shows_its_latest_edit_by_its_own_sender_at_its_place() {
        let room = room(&[(ME, None), ("@alice:example.org", Some("Alice"))]);
        let event = |id: &str, sender: &str, ts: i64, content: Value| Event {
            event_id: id.to_owned(),
            kind: "m.room.message".to_owned(),
            state_key: None,
            sender: sender.to_owned(),
            origin_server_ts: ts,
            content,
        };
        let text = |body: &str| json!({"msgtype": "m.text", "body": body});
        let edit_of = |original: &str, body: &str| {
            json!({
                "msgtype": "m.text",
                "body": format!("* {body}"),
                "m.new_content": {"msgtype": "m.text", "body": body},
                "m.relates_to": {"rel_type": "m.replace", "event_id": original},
            })
        };
        let edit = |body: &str| edit_of("$original", body);
        let events = [
            event("$original", ME, 1_000, text("Original")),
            event("$next", "@alice:example.org", 2_000, text("Next")),
            event("$b", ME, 3_000, edit("Second edit")),
            // Same timestamp: the higher event ID wins.
            event("$a", ME, 3_000, edit("Lower ID")),
            // Older edits arriving later lose to newer ones.
            event("$c", ME, 2_500, edit("Older")),
            event(
                "$d",
                "@alice:example.org",
                4_000,
                edit("Not Alice's to edit"),
            ),
            // A redacted edit no longer counts.
            event("$e", ME, 5_000, json!({})),
            // An edit of an edit is no edit at all.
            event("$f", ME, 6_000, edit_of("$b", "Edit of an edit")),
            // A redacted message stays gone, edits or not.
            event("$deleted", ME, 7_000, json!({})),
            event(
                "$g",
                ME,
                8_000,
                edit_of("$deleted", "Edit of a deleted message"),
            ),
        ];
        let messages = messages(&room, ME, &events);
        let shown: Vec<_> = messages
            .iter()
            .map(|message| {
                (
                    message.id.as_str(),
                    message.body,
                    message.edited,
                    message.ts,
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("$original", Some("Second edit"), true, 1),
                ("$next", Some("Next"), false, 2)
            ]
        );
        assert_eq!(
            messages[0].url.as_deref(),
            Some("https://matrix.to/#/!room%3Aexample.org/$original")
        );
    }
}
