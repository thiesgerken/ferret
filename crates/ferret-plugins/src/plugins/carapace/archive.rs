//! Parses carapace's session archives: the `conversation.json` that
//! `carapace/session/archive.py` commits for a session, with its whole event history. Like the
//! mirror, an archive that doesn't parse is an error rather than skipped, since its turns would
//! just be missing.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::plugins::PluginError;

#[derive(Debug)]
pub struct Archive {
    pub session: SessionInfo,
    /// The session's events in order. An event's index is its `seq`.
    pub history: Vec<Event>,
}

#[derive(Debug)]
pub struct SessionInfo {
    pub session_id: String,
    pub origin: SessionOrigin,
    /// `None` for a session carapace never titled.
    pub title: Option<String>,
    pub created_at: DateTime<Utc>,
    /// Set for a session carapace copied from another one. Archives of other sessions, and those
    /// written before carapace recorded it, lack it.
    pub forked_from: Option<Fork>,
}

/// Who started a session, in carapace's words: not the origin a document comes from.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionOrigin {
    User,
    /// carapace called automations jobs up to schema version 2.
    Automation,
}

/// An archive as one schema version writes it. The versions differ in how `session` names the
/// session's origin, which `Origin` reads.
#[derive(Deserialize)]
struct Versioned<Origin> {
    session: VersionedSession<Origin>,
    history: Vec<Event>,
}

#[derive(Deserialize)]
struct VersionedSession<Origin> {
    session_id: String,
    #[serde(flatten)]
    origin: Origin,
    title: Option<String>,
    created_at: DateTime<Utc>,
    forked_from: Option<Fork>,
}

/// Schema version 1: the channel a session is reached on, e.g. `cli`, `web` or `job`.
#[derive(Deserialize)]
struct OriginV1 {
    channel_type: String,
}

/// Schema version 2. Its `job_id` is left unread: version 1 has none.
#[derive(Deserialize)]
struct OriginV2 {
    origin: OriginV2Kind,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum OriginV2Kind {
    User,
    Job,
}

/// Schema versions 3 and 4, which differ only in fields left unread: version 3's
/// `automation_id`, and version 4's `owner`, which is what the session belonged to when it was
/// committed rather than who started it.
#[derive(Deserialize)]
struct OriginV3 {
    origin: SessionOrigin,
}

impl From<OriginV1> for SessionOrigin {
    /// As carapace's own migration of its sessions maps them: every channel but a job's was the
    /// user's.
    fn from(OriginV1 { channel_type }: OriginV1) -> Self {
        match channel_type.as_str() {
            "job" => SessionOrigin::Automation,
            _ => SessionOrigin::User,
        }
    }
}

impl From<OriginV2> for SessionOrigin {
    fn from(OriginV2 { origin }: OriginV2) -> Self {
        match origin {
            OriginV2Kind::User => SessionOrigin::User,
            OriginV2Kind::Job => SessionOrigin::Automation,
        }
    }
}

impl From<OriginV3> for SessionOrigin {
    fn from(OriginV3 { origin }: OriginV3) -> Self {
        origin
    }
}

impl<Origin: Into<SessionOrigin>> From<Versioned<Origin>> for Archive {
    fn from(Versioned { session, history }: Versioned<Origin>) -> Self {
        Archive {
            session: SessionInfo {
                session_id: session.session_id,
                origin: session.origin.into(),
                title: session.title,
                created_at: session.created_at,
                forked_from: session.forked_from,
            },
            history,
        }
    }
}

/// Where a copied session came from.
#[derive(Debug, Deserialize)]
pub struct Fork {
    /// How many leading events of the history are the source session's, copied with their
    /// timestamps.
    pub event_count: usize,
}

/// One event of a session's history. Events stored before carapace stamped them on write have no
/// `timestamp`.
#[derive(Debug, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum Event {
    User(UserMessage),
    Assistant(AgentMessage),
    ToolCall(ToolCall),
    ToolResult(ToolResult),
    /// The server's answer to the slash command right before it.
    Command,
    /// Thinking, approvals and anything else no turn shows.
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
pub struct UserMessage {
    pub content: String,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    pub timestamp: Option<DateTime<Utc>>,
    /// Shared by the messages of one turn. Events written before turns had ids have none.
    pub turn_id: Option<String>,
    /// Set when an automation sent the message instead of the user. Older runs have none.
    pub trigger: Option<Trigger>,
}

/// The automation run that sent a message.
#[derive(Debug, Deserialize)]
pub struct Trigger {
    /// The automation's name when it fired.
    pub automation_name: String,
}

#[derive(Debug, Deserialize)]
pub struct Attachment {
    pub name: String,
    pub mime: Option<String>,
}

/// The agent's answer, or narration between its tool calls.
#[derive(Debug, Deserialize)]
pub struct AgentMessage {
    pub content: String,
    pub usage: Option<Usage>,
    pub timestamp: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
pub struct Usage {
    pub model: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ToolCall {
    pub tool: String,
    #[serde(default)]
    pub args: Map<String, Value>,
    /// Pairs the call with its result.
    pub tool_id: Option<String>,
    pub timestamp: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
pub struct ToolResult {
    pub tool: String,
    /// A string, or JSON for structured results.
    #[serde(default)]
    pub result: Value,
    pub exit_code: Option<i64>,
    pub tool_id: Option<String>,
    pub timestamp: Option<DateTime<Utc>>,
}

impl Event {
    pub fn timestamp(&self) -> Option<DateTime<Utc>> {
        match self {
            Event::User(message) => message.timestamp,
            Event::Assistant(message) => message.timestamp,
            Event::ToolCall(call) => call.timestamp,
            Event::ToolResult(result) => result.timestamp,
            Event::Command | Event::Other => None,
        }
    }
}

pub fn parse(json: &str) -> Result<Archive, PluginError> {
    // Read first, so another version fails as such rather than on the first field it changed.
    #[derive(Deserialize)]
    struct Version {
        schema_version: u64,
    }
    let Version { schema_version } = serde_json::from_str(json)?;
    Ok(match schema_version {
        1 => serde_json::from_str::<Versioned<OriginV1>>(json)?.into(),
        2 => serde_json::from_str::<Versioned<OriginV2>>(json)?.into(),
        3 | 4 => serde_json::from_str::<Versioned<OriginV3>>(json)?.into(),
        _ => return Err(format!("unknown archive schema_version {schema_version}").into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARCHIVE: &str =
        include_str!("../../../fixtures/carapace/sessions/2026/09/s-trip/conversation.json");
    const ARCHIVE_V2: &str =
        include_str!("../../../fixtures/carapace/sessions/2026/09/s-backup/conversation.json");
    const ARCHIVE_V4: &str =
        include_str!("../../../fixtures/carapace/sessions/2026/12/s-digest/conversation.json");

    #[test]
    fn an_archive_parses_into_its_session_and_events() {
        let archive = parse(ARCHIVE).unwrap();

        assert_eq!(archive.session.session_id, "s-trip");
        assert_eq!(archive.session.origin, SessionOrigin::User);
        assert_eq!(archive.session.title.as_deref(), Some("Weekend trip"));
        assert!(archive.session.forked_from.is_none());
        assert_eq!(archive.history.len(), 20);
        assert!(matches!(&archive.history[1], Event::User(message) if message.timestamp.is_none()));
        assert!(matches!(archive.history[2], Event::Other), "thinking");
        assert!(
            archive
                .history
                .iter()
                .any(|event| matches!(event, Event::Command))
        );
    }

    #[test]
    fn a_version_2_archive_names_the_origin_itself_and_a_job_is_an_automation() {
        let archive = parse(ARCHIVE_V2).unwrap();

        assert_eq!(archive.session.session_id, "s-backup");
        assert_eq!(archive.session.origin, SessionOrigin::Automation);
        assert_eq!(
            archive.session.title.as_deref(),
            Some("Nightly backup check")
        );
        assert_eq!(archive.history.len(), 4);

        let by_user = ARCHIVE_V2
            .replace("\"origin\": \"job\"", "\"origin\": \"user\"")
            .replace("\"job_id\": \"backup-check\"", "\"job_id\": null");
        assert_eq!(parse(&by_user).unwrap().session.origin, SessionOrigin::User);
    }

    #[test]
    fn a_version_1_session_is_an_automations_only_on_the_job_channel() {
        let on_channel = |channel: &str| {
            let session = ARCHIVE.replace(
                "\"channel_type\": \"cli\"",
                &format!("\"channel_type\": \"{channel}\""),
            );
            parse(&session).unwrap().session.origin
        };

        assert_eq!(on_channel("job"), SessionOrigin::Automation);
        assert_eq!(on_channel("web"), SessionOrigin::User);
        assert_eq!(on_channel("matrix"), SessionOrigin::User);
    }

    #[test]
    fn versions_3_and_4_keep_who_started_the_session_apart_from_its_owner() {
        let archive = parse(ARCHIVE_V4).unwrap();

        assert_eq!(archive.session.session_id, "s-digest");
        assert_eq!(
            archive.session.origin,
            SessionOrigin::User,
            "owned, not started, by an automation"
        );
        let Event::User(prompt) = &archive.history[0] else {
            panic!("a user event");
        };
        assert_eq!(prompt.turn_id.as_deref(), Some("t-1"));
        assert_eq!(
            prompt
                .trigger
                .as_ref()
                .map(|trigger| trigger.automation_name.as_str()),
            Some("Morning digest")
        );

        let version_3 = ARCHIVE_V4
            .replace("\"schema_version\": 4", "\"schema_version\": 3")
            .replace("\"origin\": \"user\"", "\"origin\": \"automation\"")
            .replace(
                "\"owner\": {\n      \"id\": \"morning-digest\",\n      \"kind\": \"automation\"\n    }",
                "\"automation_id\": \"morning-digest\"",
            );
        assert!(version_3.contains("\"automation_id\": \"morning-digest\""));
        assert_eq!(
            parse(&version_3).unwrap().session.origin,
            SessionOrigin::Automation
        );
    }

    #[test]
    fn an_archive_in_another_versions_shape_fails() {
        let origin_as_version_1 =
            ARCHIVE_V2.replace("\"schema_version\": 2", "\"schema_version\": 1");
        let channel_as_version_2 =
            ARCHIVE.replace("\"schema_version\": 1", "\"schema_version\": 2");

        assert!(
            parse(&origin_as_version_1)
                .unwrap_err()
                .to_string()
                .starts_with("missing field `channel_type`")
        );
        assert!(
            parse(&channel_as_version_2)
                .unwrap_err()
                .to_string()
                .starts_with("missing field `origin`")
        );
    }

    #[test]
    fn an_origin_carapace_does_not_know_fails() {
        let unknown = ARCHIVE_V2.replace("\"origin\": \"job\"", "\"origin\": \"webhook\"");
        let job_in_version_4 = ARCHIVE_V4.replace("\"origin\": \"user\"", "\"origin\": \"job\"");

        assert!(
            parse(&unknown)
                .unwrap_err()
                .to_string()
                .starts_with("unknown variant `webhook`")
        );
        assert!(
            parse(&job_in_version_4)
                .unwrap_err()
                .to_string()
                .starts_with("unknown variant `job`")
        );
    }

    #[test]
    fn another_schema_version_or_broken_json_fails() {
        let newer = ARCHIVE.replace("\"schema_version\": 1", "\"schema_version\": 5");

        assert_eq!(
            parse(&newer).unwrap_err().to_string(),
            "unknown archive schema_version 5"
        );
        assert!(parse(&ARCHIVE[..ARCHIVE.len() / 2]).is_err());
        assert!(parse(r#"{"schema_version": 1, "session": {}, "history": []}"#).is_err());
    }
}
