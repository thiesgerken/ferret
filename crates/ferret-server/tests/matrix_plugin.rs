use crate::common;

use std::time::Duration;

use common::{TestServer, start_server};
use ferret_api::{ContentType, Document};
use ferret_plugins::{plugins::PluginOptions, worker::Worker};
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

/// The test homeserver's registration token (docker-compose.yml, nix/check-services.sh).
const REGISTRATION_TOKEN: &str = "ferret-test";

/// The test homeserver (see .cargo/config.toml). Every test registers accounts of its own, so
/// tests share no rooms.
struct Homeserver {
    url: String,
    http: reqwest::Client,
}

struct Account {
    user_id: String,
    token: String,
}

impl Homeserver {
    fn new() -> Self {
        Self {
            url: std::env::var("FERRET_TEST_MATRIX").expect("FERRET_TEST_MATRIX is set"),
            http: reqwest::Client::new(),
        }
    }

    async fn register(&self, name: &str) -> Account {
        let response: Value = self
            .http
            .post(format!("{}/_matrix/client/v3/register", self.url))
            .json(&json!({
                "username": format!("{name}-{}", Uuid::now_v7().simple()),
                "password": "a test password",
                "auth": {"type": "m.login.registration_token", "token": REGISTRATION_TOKEN},
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        Account {
            user_id: response["user_id"].as_str().expect("registered").to_owned(),
            token: response["access_token"].as_str().unwrap().to_owned(),
        }
    }

    async fn call(&self, account: &Account, method: Method, path: &str, body: Value) -> Value {
        let response = self
            .http
            .request(method, format!("{}/_matrix/client/v3{path}", self.url))
            .bearer_auth(&account.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success(), "{path}: {response:?}");
        response.json().await.unwrap()
    }

    /// A room `creator` makes with `body` (as `/createRoom` takes it) and the `members` join.
    async fn room(&self, creator: &Account, members: &[&Account], mut body: Value) -> String {
        let invites: Vec<_> = members.iter().map(|member| &member.user_id).collect();
        body["invite"] = json!(invites);
        let created = self.call(creator, Method::POST, "/createRoom", body).await;
        let room = created["room_id"].as_str().unwrap().to_owned();
        for member in members {
            self.call(
                member,
                Method::POST,
                &format!("/rooms/{room}/join"),
                json!({}),
            )
            .await;
        }
        room
    }

    async fn send(&self, account: &Account, room: &str, text: &str) -> String {
        let content = json!({"msgtype": "m.text", "body": text});
        self.event(account, room, "m.room.message", content).await
    }

    async fn event(&self, account: &Account, room: &str, kind: &str, content: Value) -> String {
        let path = format!("/rooms/{room}/send/{kind}/{}", Uuid::now_v7());
        let sent = self.call(account, Method::PUT, &path, content).await;
        sent["event_id"].as_str().unwrap().to_owned()
    }

    async fn edit(&self, account: &Account, room: &str, original: &str, text: &str) -> String {
        let content = json!({
            "msgtype": "m.text",
            "body": format!("* {text}"),
            "m.new_content": {"msgtype": "m.text", "body": text},
            "m.relates_to": {"rel_type": "m.replace", "event_id": original},
        });
        self.event(account, room, "m.room.message", content).await
    }

    async fn redact(&self, account: &Account, room: &str, event: &str) {
        let path = format!("/rooms/{room}/redact/{event}/{}", Uuid::now_v7());
        self.call(account, Method::PUT, &path, json!({})).await;
    }

    async fn state(&self, account: &Account, room: &str, kind: &str, key: &str, content: Value) {
        let path = format!("/rooms/{room}/state/{kind}/{key}");
        self.call(account, Method::PUT, &path, content).await;
    }

    async fn leave(&self, account: &Account, room: &str) {
        let path = format!("/rooms/{room}/leave");
        self.call(account, Method::POST, &path, json!({})).await;
    }

    fn config(&self, account: &Account, expected: &str, allow: &[&str], block: &[&str]) -> Value {
        json!({
            "homeserver_url": self.url,
            "access_token": account.token,
            "expected_user_id": expected,
            "allow_chats": allow,
            "block_chats": block,
        })
    }
}

/// `m.bridge` as mautrix bridges set it on a portal.
fn bridge(protocol: &str, bot: &Account) -> Value {
    json!({
        "bridgebot": bot.user_id,
        "protocol": {"id": protocol, "displayname": protocol},
        "channel": {"id": "a-chat"},
    })
}

async fn setup(server: &TestServer, config: Value) -> (Worker, Uuid, String) {
    let worker = Worker {
        internal: server.internal(),
        public_url: server.public_url(),
        name: "matrix-test-worker".into(),
        options: PluginOptions::default(),
    };
    let worker_id = worker.register().await;
    let cookie = server.sign_in().await;
    let created = server.graphql(&cookie, "mutation ($input: NewConnection!) { createConnection(input: $input) { id } }", json!({"input": {"name":"Matrix", "icon":"message-circle", "plugin":"matrix", "source":"chat/matrix", "config":config.to_string(), "schedule":"0 * * * *"}})).await;
    assert!(created["errors"].is_null(), "{created}");
    (
        worker,
        worker_id,
        created["data"]["createConnection"]["id"]
            .as_str()
            .unwrap()
            .to_owned(),
    )
}

async fn due(server: &TestServer, id: &str) {
    let cookie = server.sign_in().await;
    let response = server
        .graphql(
            &cookie,
            "mutation ($id: ID!) { runConnectionNow(id: $id) }",
            json!({"id":id}),
        )
        .await;
    assert!(response["errors"].is_null(), "{response}");
}

async fn update(server: &TestServer, id: &str, config: Value) {
    let cookie = server.sign_in().await;
    let response = server.graphql(&cookie, "mutation ($id: ID!, $input: ConnectionUpdate!) { updateConnection(id: $id, input: $input) { id } }", json!({"id":id, "input": {"name":"Matrix", "icon":"message-circle", "config":config.to_string(), "schedule":"0 * * * *", "enabled":true}})).await;
    assert!(response["errors"].is_null(), "{response}");
    due(server, id).await;
}

async fn execute(
    worker: &Worker,
    worker_id: Uuid,
    pool: &PgPool,
) -> (String, Option<String>, Value, String) {
    assert!(worker.work_once(worker_id, Duration::ZERO).await.unwrap());
    sqlx::query_as("select status,error,jsonb_build_object('put',put,'unchanged',unchanged,'deleted',deleted),log from plugin_runs order by started_at desc limit 1").fetch_one(pool).await.unwrap()
}

async fn documents(server: &TestServer, pool: &PgPool) -> Vec<Document> {
    let ids: Vec<Uuid> = sqlx::query_scalar("select id from documents")
        .fetch_all(pool)
        .await
        .unwrap();
    let api = server.admin_api().await;
    let mut docs = Vec::new();
    for id in ids {
        docs.push(api.document(id).await.unwrap());
    }
    docs
}

fn in_room<'a>(docs: &'a [Document], room: &str) -> Vec<&'a Document> {
    docs.iter()
        .filter(|doc| doc.thread.as_deref() == Some(room))
        .collect()
}

async fn committed_syncs(pool: &PgPool) -> i64 {
    sqlx::query_scalar("select count(*) from syncs where committed_at is not null")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = false)]
async fn joined_rooms_become_segments_by_network_until_the_account_leaves(pool: PgPool) {
    let homeserver = Homeserver::new();
    let me = homeserver.register("me").await;
    let alice = homeserver.register("alice").await;
    let bot = homeserver.register("whatsappbot").await;
    let ghost = homeserver.register("whatsapp").await;
    let ghost2 = homeserver.register("whatsapp").await;

    // A native direct chat without a name: titled after Alice.
    let native = homeserver
        .room(
            &me,
            &[&alice],
            json!({"preset": "private_chat", "is_direct": true}),
        )
        .await;
    let first = homeserver.send(&alice, &native, "Hello from Alice").await;
    homeserver.send(&me, &native, "Hello back").await;
    // A bridged group: the bridge bot and two ghosts, one with a name only in this room.
    let group = homeserver
        .room(&me, &[&bot, &ghost, &ghost2], json!({"name": "Climbing"}))
        .await;
    homeserver
        .state(
            &me,
            &group,
            "m.bridge",
            "whatsapp",
            bridge("whatsapp", &bot),
        )
        .await;
    let member = json!({"membership": "join", "displayname": "Ghost Bob"});
    homeserver
        .state(&ghost, &group, "m.room.member", &ghost.user_id, member)
        .await;
    homeserver.send(&ghost, &group, "Bridged message").await;
    // A bridged direct chat: the bridge bot doesn't count as a member.
    let bridged_direct = homeserver.room(&me, &[&bot, &ghost2], json!({})).await;
    homeserver
        .state(
            &me,
            &bridged_direct,
            "m.bridge",
            "whatsapp",
            bridge("whatsapp", &bot),
        )
        .await;
    homeserver
        .send(&ghost2, &bridged_direct, "Direct over the bridge")
        .await;
    // An unnamed group, no longer a portal since its bridge state was cleared: native, titled
    // with its room ID.
    let unnamed = homeserver.room(&me, &[&alice, &ghost], json!({})).await;
    homeserver
        .state(
            &me,
            &unnamed,
            "m.bridge",
            "whatsapp",
            bridge("whatsapp", &bot),
        )
        .await;
    homeserver
        .state(&me, &unnamed, "m.bridge", "whatsapp", json!({}))
        .await;
    homeserver.send(&alice, &unnamed, "Unnamed group").await;
    let encryption = json!({"type": "m.room.encryption", "state_key": "", "content": {"algorithm": "m.megolm.v1.aes-sha2"}});
    let encrypted = homeserver
        .room(
            &me,
            &[&alice],
            json!({"name": "Secret", "initial_state": [encryption]}),
        )
        .await;
    homeserver
        .send(&alice, &encrypted, "Encryptedsentinel")
        .await;
    let space = json!({"name": "A space", "creation_content": {"type": "m.space"}});
    homeserver.room(&me, &[], space).await;

    let server = start_server(pool.clone()).await;
    let config = homeserver.config(&me, &me.user_id, &[], &[]);
    let (worker, wid, id) = setup(&server, config).await;
    let (status, error, _, log) = execute(&worker, wid, &pool).await;
    assert_eq!(status, "succeeded", "{error:?}");
    assert!(
        log.contains("6 rooms, 1 encrypted rooms skipped, 4 rooms rebuilt"),
        "{log}"
    );
    let docs = documents(&server, &pool).await;
    assert_eq!(docs.len(), 4);
    assert!(
        docs.iter()
            .all(|doc| doc.content_type == ContentType::Markdown)
    );
    assert!(
        docs.iter()
            .all(|doc| !doc.text.contains("Encryptedsentinel"))
    );

    let native = in_room(&docs, &native);
    assert_eq!(native[0].source, "chat/matrix/native");
    let alice_name = alice.user_id[1..].split(':').next().unwrap();
    assert_eq!(native[0].title.as_deref(), Some(alice_name));
    assert_eq!(native[0].authors, [alice_name, "Me"]);
    assert_eq!(native[0].meta["chat_kind"], "direct");
    assert_eq!(native[0].meta["network"], "native");
    let expected_url = format!(
        "https://matrix.to/#/{}/{first}",
        native[0].thread.as_deref().unwrap().replace(':', "%3A")
    );
    assert_eq!(native[0].url.as_deref(), Some(expected_url.as_str()));

    let group = in_room(&docs, &group);
    assert_eq!(group[0].source, "chat/matrix/whatsapp");
    assert_eq!(group[0].title.as_deref(), Some("Climbing"));
    assert_eq!(group[0].authors, ["Ghost Bob"]);
    assert_eq!(group[0].meta["chat_kind"], "group");
    assert_eq!(group[0].meta["network"], "whatsapp");

    let bridged_direct_docs = in_room(&docs, &bridged_direct);
    assert_eq!(bridged_direct_docs[0].source, "chat/matrix/whatsapp");
    assert_eq!(bridged_direct_docs[0].meta["chat_kind"], "direct");
    let ghost2_name = ghost2.user_id[1..].split(':').next().unwrap();
    assert_eq!(bridged_direct_docs[0].title.as_deref(), Some(ghost2_name));

    let unnamed_docs = in_room(&docs, &unnamed);
    assert_eq!(unnamed_docs[0].title.as_deref(), Some(unnamed.as_str()));
    assert_eq!(unnamed_docs[0].source, "chat/matrix/native");

    // Nothing changed: no room is read again.
    due(&server, &id).await;
    let (status, error, stats, log) = execute(&worker, wid, &pool).await;
    assert_eq!(status, "succeeded", "{error:?}");
    assert_eq!(
        (stats["put"].as_i64(), stats["unchanged"].as_i64()),
        (Some(0), Some(0))
    );
    assert!(log.contains("0 rooms rebuilt"), "{log}");

    homeserver.leave(&me, &bridged_direct).await;
    due(&server, &id).await;
    let (status, error, stats, _) = execute(&worker, wid, &pool).await;
    assert_eq!(status, "succeeded", "{error:?}");
    assert_eq!(stats["deleted"], 1, "{stats}");
    let docs = documents(&server, &pool).await;
    assert!(in_room(&docs, &bridged_direct).is_empty());
    assert_eq!(docs.len(), 3);
}

#[sqlx::test(migrations = false)]
async fn a_token_of_another_account_fails_before_any_write_or_sweep(pool: PgPool) {
    let homeserver = Homeserver::new();
    let me = homeserver.register("me").await;
    let other = homeserver.register("other").await;
    let room = homeserver.room(&me, &[], json!({"name": "Notes"})).await;
    homeserver.send(&me, &room, "A note").await;
    let server = start_server(pool.clone()).await;

    let config = homeserver.config(&other, &me.user_id, &[], &[]);
    let (worker, wid, id) = setup(&server, config).await;
    let (status, error, _, _) = execute(&worker, wid, &pool).await;
    assert_eq!(status, "failed");
    assert!(error.unwrap().contains("expected_user_id"));
    let syncs: i64 = sqlx::query_scalar("select count(*) from syncs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(syncs, 0, "a mismatch fails before starting any sync");

    update(&server, &id, homeserver.config(&me, &me.user_id, &[], &[])).await;
    assert_eq!(execute(&worker, wid, &pool).await.0, "succeeded");
    let committed = committed_syncs(&pool).await;
    // The other account has joined no room: a sweep with its token would empty the source.
    update(
        &server,
        &id,
        homeserver.config(&other, &me.user_id, &[], &[]),
    )
    .await;
    let (status, error, _, _) = execute(&worker, wid, &pool).await;
    assert_eq!(status, "failed");
    assert!(error.unwrap().contains("expected_user_id"));
    assert_eq!(committed_syncs(&pool).await, committed);
    assert_eq!(documents(&server, &pool).await.len(), 1);
}

#[sqlx::test(migrations = false)]
async fn filters_select_rooms_and_unknown_room_ids_fail_closed(pool: PgPool) {
    let homeserver = Homeserver::new();
    let me = homeserver.register("me").await;
    let rooms = [
        homeserver.room(&me, &[], json!({"name": "One"})).await,
        homeserver.room(&me, &[], json!({"name": "Two"})).await,
        homeserver.room(&me, &[], json!({"name": "Three"})).await,
    ];
    for room in &rooms {
        homeserver.send(&me, room, "A message").await;
    }
    let server = start_server(pool.clone()).await;

    let config = homeserver.config(&me, &me.user_id, &[&rooms[0], &rooms[1]], &[&rooms[1]]);
    let (worker, wid, id) = setup(&server, config).await;
    let (status, error, _, _) = execute(&worker, wid, &pool).await;
    assert_eq!(status, "succeeded", "{error:?}");
    let docs = documents(&server, &pool).await;
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].thread.as_deref(), Some(rooms[0].as_str()));

    let unknown = "!not-joined:example.org";
    update(
        &server,
        &id,
        homeserver.config(&me, &me.user_id, &[], &[unknown]),
    )
    .await;
    let (status, error, _, _) = execute(&worker, wid, &pool).await;
    assert_eq!(status, "failed");
    assert!(error.unwrap().contains("missing chat ID"));
    assert_eq!(documents(&server, &pool).await.len(), 1);
}

#[sqlx::test(migrations = false)]
async fn messages_show_their_latest_content_without_what_segments_skip(pool: PgPool) {
    let homeserver = Homeserver::new();
    let me = homeserver.register("me").await;
    let alice = homeserver.register("alice").await;
    let room = homeserver
        .room(&me, &[&alice], json!({"name": "Everything"}))
        .await;
    let message = |msgtype: &str, body: &str| json!({"msgtype": msgtype, "body": body});
    let post = async |account: &Account, content: Value| {
        homeserver
            .event(account, &room, "m.room.message", content)
            .await
    };

    let question = homeserver.send(&alice, &room, "Questionsentinel").await;
    post(&alice, message("m.emote", "Emotesentinel")).await;
    post(&alice, message("m.notice", "Noticesentinel")).await;
    let image = json!({"msgtype": "m.image", "body": "Captionsentinel", "filename": "beach.jpg", "info": {"mimetype": "image/jpeg", "size": 1_234_567}});
    post(&alice, image).await;
    let file =
        json!({"msgtype": "m.file", "body": "report.pdf", "info": {"mimetype": "application/pdf"}});
    post(&alice, file).await;
    let voice = json!({"msgtype": "m.audio", "body": "voice.ogg", "info": {"mimetype": "audio/ogg"}, "org.matrix.msc3245.voice": {}});
    post(&alice, voice).await;
    post(&alice, message("m.video", "clip.mp4")).await;
    let reply = json!({
        "msgtype": "m.text",
        "body": "> <@alice:example.org> Questionsentinel\n\nAnswersentinel",
        "m.relates_to": {"m.in_reply_to": {"event_id": question}},
    });
    post(&me, reply).await;
    let in_thread = json!({
        "msgtype": "m.text",
        "body": "Threadsentinel",
        "m.relates_to": {"rel_type": "m.thread", "event_id": question, "is_falling_back": true, "m.in_reply_to": {"event_id": question}},
    });
    post(&alice, in_thread).await;
    let edited = homeserver.send(&me, &room, "Typosentinel").await;
    let gone = homeserver.send(&alice, &room, "Redactedsentinel").await;
    let twice = homeserver.send(&me, &room, "Draftsentinel").await;
    homeserver.send(&alice, &room, "Lastsentinel").await;
    // Everything segments skip.
    let reaction = json!({"m.relates_to": {"rel_type": "m.annotation", "event_id": question, "key": "Reactionsentinel"}});
    homeserver.event(&me, &room, "m.reaction", reaction).await;
    let sticker =
        json!({"body": "Stickersentinel", "url": "mxc://example.org/sticker", "info": {}});
    homeserver.event(&alice, &room, "m.sticker", sticker).await;
    let location =
        json!({"msgtype": "m.location", "body": "Locationsentinel", "geo_uri": "geo:52.5,13.4"});
    post(&alice, location).await;
    let poll = json!({"m.poll": {"question": {"m.text": [{"body": "Pollsentinel"}]}, "kind": "m.disclosed", "answers": []}, "m.text": [{"body": "Pollsentinel"}]});
    homeserver.event(&alice, &room, "m.poll.start", poll).await;
    let call = json!({"call_id": "a-call", "version": "1", "lifetime": 60_000, "offer": {"type": "offer", "sdp": "Callsentinel"}});
    homeserver.event(&alice, &room, "m.call.invite", call).await;
    // Edits after the fact, an edit of an edit, a redacted edit, an edit by someone else and a
    // redacted message.
    homeserver.edit(&me, &room, &edited, "Fixedsentinel").await;
    homeserver
        .edit(&me, &room, &twice, "Firsteditsentinel")
        .await;
    let second = homeserver
        .edit(&me, &room, &twice, "Secondeditsentinel")
        .await;
    homeserver.redact(&me, &room, &second).await;
    homeserver
        .edit(&alice, &room, &edited, "Hijacksentinel")
        .await;
    homeserver.redact(&alice, &room, &gone).await;

    let server = start_server(pool.clone()).await;
    let (worker, wid, _) = setup(&server, homeserver.config(&me, &me.user_id, &[], &[])).await;
    let (status, error, _, _) = execute(&worker, wid, &pool).await;
    assert_eq!(status, "succeeded", "{error:?}");
    let docs = documents(&server, &pool).await;
    assert_eq!(docs.len(), 1);
    let text = &docs[0].text;
    let order = [
        "Questionsentinel",
        "Emotesentinel",
        "Noticesentinel",
        "Attachment: image · beach.jpg · image/jpeg · 1.2 MB",
        "Captionsentinel",
        "Attachment: file · report.pdf · application/pdf",
        "Attachment: voice note · voice.ogg · audio/ogg",
        "Attachment: video · clip.mp4",
        "Answersentinel",
        "Threadsentinel",
        "Fixedsentinel",
        "Firsteditsentinel",
        "Lastsentinel",
    ];
    let positions: Vec<_> = order
        .iter()
        .map(|part| {
            text.find(part)
                .unwrap_or_else(|| panic!("{part} in {text}"))
        })
        .collect();
    assert!(positions.is_sorted(), "{text}");
    assert_eq!(text.matches("(edited)").count(), 2, "{text}");
    // The answer quotes the question only through the fallback, which is stripped.
    assert_eq!(text.matches("Questionsentinel").count(), 1, "{text}");
    for absent in [
        "Typosentinel",
        "Draftsentinel",
        "Secondeditsentinel",
        "Hijacksentinel",
        "Redactedsentinel",
        "Reactionsentinel",
        "Stickersentinel",
        "Locationsentinel",
        "Pollsentinel",
        "Callsentinel",
    ] {
        assert!(!text.contains(absent), "{absent} in {text}");
    }
}

#[sqlx::test(migrations = false)]
async fn later_runs_rebuild_only_what_changed_and_sweep_what_left(pool: PgPool) {
    let homeserver = Homeserver::new();
    let me = homeserver.register("me").await;
    let alice = homeserver.register("alice").await;
    let bot = homeserver.register("whatsappbot").await;
    let ghost = homeserver.register("whatsapp").await;
    let chat = homeserver
        .room(&me, &[&alice], json!({"name": "Chat"}))
        .await;
    let quiet = homeserver.room(&me, &[], json!({"name": "Quiet"})).await;
    let group = homeserver
        .room(&me, &[&bot, &ghost], json!({"name": "Group"}))
        .await;
    homeserver
        .state(
            &me,
            &group,
            "m.bridge",
            "whatsapp",
            bridge("whatsapp", &bot),
        )
        .await;
    let soon_secret = homeserver
        .room(&me, &[], json!({"name": "Soon secret"}))
        .await;
    homeserver.send(&alice, &chat, "Hello").await;
    for room in [&quiet, &group, &soon_secret] {
        homeserver.send(&me, room, "Hello").await;
    }
    homeserver.send(&ghost, &group, "From the bridge").await;
    let server = start_server(pool.clone()).await;
    let config = homeserver.config(&me, &me.user_id, &[], &[]);
    let (worker, wid, id) = setup(&server, config).await;
    assert_eq!(execute(&worker, wid, &pool).await.0, "succeeded");
    assert_eq!(documents(&server, &pool).await.len(), 4);

    homeserver.send(&alice, &chat, "Newsentinel").await;
    due(&server, &id).await;
    let (status, error, stats, log) = execute(&worker, wid, &pool).await;
    assert_eq!(status, "succeeded", "{error:?}");
    assert_eq!(
        (stats["put"].as_i64(), stats["unchanged"].as_i64()),
        (Some(1), Some(0))
    );
    assert!(
        log.contains("0 rooms rebuilt, 1 rooms appended to"),
        "{log}"
    );
    let docs = documents(&server, &pool).await;
    assert!(in_room(&docs, &chat)[0].text.contains("Newsentinel"));

    // A rename and a display name change are state events: their rooms re-render.
    homeserver
        .state(&me, &group, "m.room.name", "", json!({"name": "Renamed"}))
        .await;
    let member = json!({"membership": "join", "displayname": "Alice Renamed"});
    homeserver
        .state(&alice, &chat, "m.room.member", &alice.user_id, member)
        .await;
    due(&server, &id).await;
    let (status, error, _, log) = execute(&worker, wid, &pool).await;
    assert_eq!(status, "succeeded", "{error:?}");
    assert!(log.contains("2 rooms rebuilt"), "{log}");
    let docs = documents(&server, &pool).await;
    assert_eq!(in_room(&docs, &group)[0].title.as_deref(), Some("Renamed"));
    assert!(
        in_room(&docs, &chat)[0]
            .authors
            .contains(&"Alice Renamed".to_owned())
    );

    // Leaving the bridged group sweeps it at the source the previous run put it in.
    homeserver.leave(&me, &group).await;
    let encryption = json!({"algorithm": "m.megolm.v1.aes-sha2"});
    homeserver
        .state(&me, &soon_secret, "m.room.encryption", "", encryption)
        .await;
    due(&server, &id).await;
    let (status, error, stats, log) = execute(&worker, wid, &pool).await;
    assert_eq!(status, "succeeded", "{error:?}");
    assert_eq!(stats["deleted"], 2, "{stats}");
    assert!(log.contains("1 encrypted rooms skipped"), "{log}");
    let docs = documents(&server, &pool).await;
    assert!(in_room(&docs, &group).is_empty());
    assert!(in_room(&docs, &soon_secret).is_empty());

    // A settings change reconciles in full.
    update(
        &server,
        &id,
        homeserver.config(&me, &me.user_id, &[], &[&quiet]),
    )
    .await;
    let (status, error, stats, _) = execute(&worker, wid, &pool).await;
    assert_eq!(status, "succeeded", "{error:?}");
    assert_eq!(
        (stats["unchanged"].as_i64(), stats["deleted"].as_i64()),
        (Some(1), Some(1))
    );
    assert_eq!(documents(&server, &pool).await.len(), 1);
}

#[sqlx::test(migrations = false)]
async fn an_unusable_checkpoint_recovers_every_room(pool: PgPool) {
    let homeserver = Homeserver::new();
    let me = homeserver.register("me").await;
    let kept = homeserver.room(&me, &[], json!({"name": "Kept"})).await;
    let left = homeserver.room(&me, &[], json!({"name": "Left"})).await;
    homeserver.send(&me, &kept, "Hello").await;
    homeserver.send(&me, &left, "Hello").await;
    let server = start_server(pool.clone()).await;
    let (worker, wid, id) = setup(&server, homeserver.config(&me, &me.user_id, &[], &[])).await;
    assert_eq!(execute(&worker, wid, &pool).await.0, "succeeded");

    homeserver.send(&me, &kept, "Newsentinel").await;
    homeserver.leave(&me, &left).await;
    // Homeservers differ here: Synapse rejects an unknown token, which restarts the run as a full
    // reconciliation; tuwunel syncs from the start, so every room counts as changed.
    sqlx::query(
        "update connections set state = jsonb_set(state, '{checkpoint}', '\"not-a-token\"')",
    )
    .execute(&pool)
    .await
    .unwrap();
    due(&server, &id).await;
    let (status, error, stats, _) = execute(&worker, wid, &pool).await;
    assert_eq!(status, "succeeded", "{error:?}");
    assert_eq!(stats["deleted"], 1, "{stats}");
    let docs = documents(&server, &pool).await;
    assert_eq!(docs.len(), 1);
    assert!(docs[0].text.contains("Newsentinel"));
}

#[sqlx::test(migrations = false)]
async fn messages_sent_during_a_run_are_never_lost(pool: PgPool) {
    let homeserver = Homeserver::new();
    let me = homeserver.register("me").await;
    let rooms: Vec<_> = futures_util::future::join_all(
        (0..4).map(|n| homeserver.room(&me, &[], json!({"name": format!("Room {n}")}))),
    )
    .await;
    for room in &rooms {
        homeserver.send(&me, room, "Hello").await;
    }
    let server = start_server(pool.clone()).await;
    let (worker, wid, id) = setup(&server, homeserver.config(&me, &me.user_id, &[], &[])).await;
    assert_eq!(execute(&worker, wid, &pool).await.0, "succeeded");

    // Whatever the interleaving, the drain or the next run picks every message up.
    homeserver.send(&me, &rooms[0], "Starter").await;
    let writer = {
        let rooms = rooms.clone();
        let me = Account {
            user_id: me.user_id.clone(),
            token: me.token.clone(),
        };
        tokio::spawn(async move {
            let homeserver = Homeserver::new();
            for n in 0..20 {
                let room = &rooms[n % rooms.len()];
                homeserver
                    .send(&me, room, &format!("Concurrentsentinel{n:02}"))
                    .await;
            }
        })
    };
    due(&server, &id).await;
    assert_eq!(execute(&worker, wid, &pool).await.0, "succeeded");
    writer.await.unwrap();
    due(&server, &id).await;
    assert_eq!(execute(&worker, wid, &pool).await.0, "succeeded");
    let text: String = documents(&server, &pool)
        .await
        .into_iter()
        .map(|doc| doc.text)
        .collect();
    for n in 0..20 {
        assert!(
            text.contains(&format!("Concurrentsentinel{n:02}")),
            "message {n} lost"
        );
    }
}

/// What a full rebuild would put for each document, to compare runs by.
async fn snapshot(server: &TestServer, pool: &PgPool) -> Vec<Value> {
    let mut docs: Vec<_> = documents(server, pool)
        .await
        .into_iter()
        .map(|doc| {
            json!([
                doc.source,
                doc.external_id,
                doc.title,
                doc.text,
                doc.authors,
                doc.url,
                doc.thread,
                doc.created_at,
                doc.meta
            ])
        })
        .collect();
    docs.sort_by_key(|doc| doc[1].to_string());
    docs
}

#[sqlx::test(migrations = false)]
async fn appending_puts_the_segments_a_full_rebuild_would(pool: PgPool) {
    let homeserver = Homeserver::new();
    let me = homeserver.register("me").await;
    let alice = homeserver.register("alice").await;
    let room = homeserver
        .room(&me, &[&alice], json!({"name": "Long"}))
        .await;
    // Long messages fill segments, so the room has several and the last one is cut by size.
    let long = |n: usize| format!("Longsentinel{n} {}", "word ".repeat(600));
    for n in 0..5 {
        let author = if n % 2 == 0 { &me } else { &alice };
        homeserver.send(author, &room, &long(n)).await;
    }
    let server = start_server(pool.clone()).await;
    let (worker, wid, id) = setup(&server, homeserver.config(&me, &me.user_id, &[], &[])).await;
    assert_eq!(execute(&worker, wid, &pool).await.0, "succeeded");
    let before = documents(&server, &pool).await.len();
    assert!(before > 1);

    // Many new messages in one run, short and long, and kinds segments skip.
    for n in 0..30 {
        let author = if n % 3 == 0 { &alice } else { &me };
        let text = if n % 10 == 9 {
            long(100 + n)
        } else {
            format!("Short{n}")
        };
        homeserver.send(author, &room, &text).await;
    }
    let reaction =
        json!({"m.relates_to": {"rel_type": "m.annotation", "event_id": "$unknown", "key": "+1"}});
    homeserver
        .event(&alice, &room, "m.reaction", reaction)
        .await;
    homeserver.send(&me, &room, "Lastsentinel").await;
    due(&server, &id).await;
    let (status, error, stats, log) = execute(&worker, wid, &pool).await;
    assert_eq!(status, "succeeded", "{error:?}");
    assert!(
        log.contains("0 rooms rebuilt, 1 rooms appended to"),
        "{log}"
    );
    assert_eq!(stats["deleted"], 0, "{stats}");
    let after_first_append = documents(&server, &pool).await.len();
    assert!(after_first_append > before);

    // The next append starts from the anchor the first one wrote, after it cut new segments.
    for n in 0..4 {
        homeserver.send(&alice, &room, &long(200 + n)).await;
    }
    due(&server, &id).await;
    let (status, error, stats, log) = execute(&worker, wid, &pool).await;
    assert_eq!(status, "succeeded", "{error:?}");
    assert!(
        log.contains("0 rooms rebuilt, 1 rooms appended to"),
        "{log}"
    );
    assert_eq!(stats["deleted"], 0, "{stats}");
    let appended = snapshot(&server, &pool).await;
    assert!(appended.len() > after_first_append);
    let text: String = appended
        .iter()
        .map(|doc| doc[3].as_str().unwrap())
        .collect();
    assert!((200..204).all(|n| text.contains(&format!("Longsentinel{n} "))));

    // A full rebuild of the same room puts nothing new and removes nothing.
    sqlx::query("update connections set state = '{}'")
        .execute(&pool)
        .await
        .unwrap();
    due(&server, &id).await;
    let (status, error, stats, log) = execute(&worker, wid, &pool).await;
    assert_eq!(status, "succeeded", "{error:?}");
    assert!(
        log.contains("1 rooms rebuilt, 0 rooms appended to"),
        "{log}"
    );
    assert_eq!(
        (stats["put"].as_i64(), stats["deleted"].as_i64()),
        (Some(0), Some(0)),
        "{stats}"
    );
    assert_eq!(snapshot(&server, &pool).await, appended);
}

#[sqlx::test(migrations = false)]
async fn a_change_beyond_new_messages_rebuilds_the_room(pool: PgPool) {
    let homeserver = Homeserver::new();
    let me = homeserver.register("me").await;
    let room = homeserver.room(&me, &[], json!({"name": "Notes"})).await;
    let first = homeserver.send(&me, &room, "First").await;
    let second = homeserver.send(&me, &room, "Second").await;
    let server = start_server(pool.clone()).await;
    let (worker, wid, id) = setup(&server, homeserver.config(&me, &me.user_id, &[], &[])).await;
    assert_eq!(execute(&worker, wid, &pool).await.0, "succeeded");
    let run = async |expected: &str| {
        due(&server, &id).await;
        let (status, error, _, log) = execute(&worker, wid, &pool).await;
        assert_eq!(status, "succeeded", "{error:?}");
        assert!(log.contains(expected), "{expected} in {log}");
    };

    homeserver.edit(&me, &room, &first, "First, edited").await;
    run("1 rooms rebuilt, 0 rooms appended to").await;
    // What the last run already rendered doesn't count as new.
    homeserver.send(&me, &room, "Third").await;
    run("0 rooms rebuilt, 1 rooms appended to").await;
    homeserver.redact(&me, &room, &second).await;
    run("1 rooms rebuilt, 0 rooms appended to").await;
    homeserver
        .state(
            &me,
            &room,
            "m.room.name",
            "",
            json!({"name": "Renamed notes"}),
        )
        .await;
    run("1 rooms rebuilt, 0 rooms appended to").await;
    homeserver.send(&me, &room, "Fourth").await;
    run("0 rooms rebuilt, 1 rooms appended to").await;
    let docs = documents(&server, &pool).await;
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].title.as_deref(), Some("Renamed notes"));
    for (part, shown) in [
        ("First, edited", true),
        ("Second", false),
        ("Third", true),
        ("Fourth", true),
    ] {
        assert_eq!(
            docs[0].text.contains(part),
            shown,
            "{part} in {}",
            docs[0].text
        );
    }
}
