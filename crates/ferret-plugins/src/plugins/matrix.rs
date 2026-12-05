//! The joined rooms of one Matrix account, read over the client-server API. The homeserver is
//! their origin: most rooms are portals of bridges, which ferret neither runs nor configures.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicUsize, Ordering},
};

use ferret_api::internal::RunStats;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::Url;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};

use super::{
    Outcome, PluginError, Run,
    chat::{self, ChatOrigin, Journal, Segments, Settings},
};

pub const NAME: &str = "matrix";
const MAX_REQUESTS: usize = 20_000;
const CURSOR_VERSION: u32 = 1;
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
#[derive(PartialEq, Serialize)]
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

#[derive(PartialEq, Serialize)]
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
struct MessagesPage {
    chunk: Vec<Event>,
    end: Option<String>,
}

#[derive(Deserialize)]
struct Event {
    event_id: String,
    sender: String,
    origin_server_ts: i64,
    content: Value,
}

struct Homeserver {
    http: reqwest::Client,
    /// The client-server API root.
    api: Url,
    access_token: String,
    expected_user_id: String,
    requests: AtomicUsize,
}

impl Homeserver {
    async fn get<T: DeserializeOwned>(
        &self,
        path: &[&str],
        params: &[(&str, &str)],
    ) -> Result<T, PluginError> {
        if self.requests.fetch_add(1, Ordering::Relaxed) >= MAX_REQUESTS {
            return Err("Matrix request budget exhausted; no sweep".into());
        }
        let mut url = self.api.clone();
        url.path_segments_mut()
            .expect("an HTTP(S) URL has path segments")
            .extend(["_matrix", "client", "v3"])
            .extend(path);
        let response = self
            .http
            .get(url)
            .bearer_auth(&self.access_token)
            .query(params)
            .send()
            .await
            .map_err(|_| "Matrix homeserver request failed")?;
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
    // ponytail: no change journal yet, so every run is a full one. `/sync` becomes the journal,
    // with its token as the checkpoint, once runs go incremental.
    type Checkpoint = ();

    async fn journal(&self) -> Result<Journal<()>, PluginError> {
        self.whoami().await?;
        Ok(Journal {
            high: (),
            status: format!("Matrix account {}", self.expected_user_id),
        })
    }

    async fn chats(&self) -> Result<BTreeMap<String, Room>, PluginError> {
        let joined: JoinedRooms = self.get(&["joined_rooms"], &[]).await?;
        let mut rooms = BTreeMap::new();
        for id in joined.joined_rooms {
            let room = self.room(id.clone()).await?;
            rooms.insert(id, room);
        }
        Ok(rooms)
    }

    async fn changes(&self, _: &(), _: &()) -> Result<BTreeSet<String>, PluginError> {
        Ok(BTreeSet::new())
    }

    async fn recheck(&self, _: &()) -> Result<(), PluginError> {
        self.whoami().await
    }

    fn indexable(room: &Room) -> bool {
        !room.encrypted && !room.space
    }

    fn source(root: &str, room: &Room) -> String {
        format!("{root}/{}", room.network())
    }

    async fn ingest_chat(
        &self,
        run: &Run,
        room: &Room,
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
        let filter = json!({"types": ["m.room.message"]}).to_string();
        let mut from: Option<String> = None;
        loop {
            let mut params = vec![
                ("dir", "f"),
                ("limit", PAGE_EVENTS),
                ("filter", filter.as_str()),
            ];
            if let Some(from) = &from {
                params.push(("from", from));
            }
            let page: MessagesPage = self.get(&["rooms", &room.id, "messages"], &params).await?;
            for event in &page.chunk {
                if let Some(message) = message(room, account, event)
                    && let Some(document) = segments.push(message)?
                {
                    chat::put(run, &document, stats).await?;
                }
            }
            // Only an omitted `end` ends the timeline: a page whose events the filter dropped
            // comes back empty, with more behind it. A repeated token would loop forever.
            match page.end {
                Some(end) if from.as_ref() != Some(&end) => from = Some(end),
                _ => break,
            }
        }
        if let Some(document) = segments.finish() {
            chat::put(run, &document, stats).await?;
        }
        Ok(())
    }
}

/// A text message as segments see it; `None` for everything segments skip, including redacted
/// messages (their content is gone) and edits.
fn message<'a>(room: &Room, account: &str, event: &'a Event) -> Option<chat::Message<'a>> {
    let content = &event.content;
    // ponytail: an edit is skipped, so the original's text stays; rendering edits comes later.
    if content["msgtype"] != "m.text" || content["m.relates_to"]["rel_type"] == "m.replace" {
        return None;
    }
    let body = content["body"].as_str().filter(|body| !body.is_empty())?;
    Some(chat::Message {
        id: event.event_id.clone(),
        sender: room.sender(account, &event.sender),
        ts: event.origin_server_ts.div_euclid(1_000),
        edited: false,
        attachments: Vec::new(),
        body: Some(body),
        segment_meta: Map::from_iter([("network".to_owned(), json!(room.network()))]),
        url: Some(permalink(&room.id, &event.event_id)),
    })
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
    let homeserver = Homeserver {
        http: chat::http_client()?,
        api: Url::parse(&url)?,
        access_token: config.access_token,
        expected_user_id: settings.identity.clone(),
        requests: AtomicUsize::new(0),
    };
    let mut stats = RunStats::default();
    let cursor = chat::reconcile(
        run,
        &homeserver,
        &settings,
        None,
        CURSOR_VERSION,
        &mut stats,
    )
    .await?;
    let rooms = cursor.chats.values();
    run.log.line(format!(
        "{} rooms, {} encrypted rooms skipped, {} rooms rebuilt",
        rooms.len(),
        rooms.clone().filter(|room| room.encrypted).count(),
        rooms
            .filter(|room| Homeserver::indexable(room) && settings.allows(&room.id))
            .count()
    ));
    Ok(Outcome {
        state: serde_json::to_value(cursor)?,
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
        // A member who left keeps the display name they had.
        assert_eq!(room.sender(ME, "@whatsapp_2:example.org"), "Bob");
        assert_eq!(room.sender(ME, ME), "Me");
        assert_eq!(
            room.sender(ME, "@stranger:example.org"),
            "@stranger:example.org"
        );
    }

    #[test]
    fn permalinks_encode_the_server_part() {
        assert_eq!(
            permalink("!abc:example.org", "$Ev-en_t"),
            "https://matrix.to/#/!abc%3Aexample.org/$Ev-en_t"
        );
    }

    #[test]
    fn only_new_text_messages_render() {
        let room = room(&[(ME, None)]);
        let event = |content: Value| Event {
            event_id: "$e".to_owned(),
            sender: ME.to_owned(),
            origin_server_ts: 1_760_000_000_999,
            content,
        };
        let text = event(json!({"msgtype": "m.text", "body": "Hi"}));
        let message = message(&room, ME, &text).unwrap();
        assert_eq!((message.ts, message.body), (1_760_000_000, Some("Hi")));
        for skipped in [
            json!({}),
            json!({"msgtype": "m.image", "body": "photo.jpg"}),
            json!({"msgtype": "m.text", "body": "* Hi!", "m.relates_to": {"rel_type": "m.replace", "event_id": "$e"}}),
        ] {
            assert!(super::message(&room, ME, &event(skipped)).is_none());
        }
    }
}
