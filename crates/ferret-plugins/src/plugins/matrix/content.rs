//! What a room's timeline events mean for its segments.

use serde::Deserialize;
use serde_json::Value;

use super::super::chat;

#[derive(Deserialize)]
pub struct Event {
    pub event_id: String,
    #[serde(rename = "type")]
    pub kind: String,
    /// Present on state events only.
    pub state_key: Option<String>,
    pub sender: String,
    pub origin_server_ts: i64,
    pub content: Value,
}

impl Event {
    /// The event as segments see it; anything but a message is skipped.
    pub fn classify(&self) -> Classified<'_> {
        if self.kind == "m.room.message" && self.state_key.is_none() {
            classify(&self.content)
        } else {
            Classified::Skipped
        }
    }

    /// Whether the event only adds to the end of its room's segments: a new message or something
    /// segments skip, such as a reaction. An edit, a redaction or a state change, such as a rename
    /// or a member's new display name, can change earlier segments.
    pub fn appends(&self) -> bool {
        self.state_key.is_none()
            && self.kind != "m.room.redaction"
            && !matches!(self.classify(), Classified::Edit { .. })
    }
}

/// A message event as segments see it. New messages and skipped messages only add to a room's
/// timeline; edits change what segments already show.
#[derive(Debug, PartialEq)]
pub enum Classified<'a> {
    /// A message segments show.
    Message(Content<'a>),
    /// New content for the earlier message `original`.
    Edit {
        original: &'a str,
        content: Content<'a>,
    },
    /// A message segments skip: a kind they don't show, such as a location, or a redacted
    /// message, whose content is gone. A redacted edit is one too, because redaction strips the
    /// relation to its original.
    Skipped,
}

/// A message's content as segments show it: text, or one attachment with its caption.
#[derive(Debug, PartialEq)]
pub struct Content<'a> {
    pub body: Option<&'a str>,
    pub attachment: Option<chat::Attachment<'a>>,
}

pub fn classify(content: &Value) -> Classified<'_> {
    let relation = &content["m.relates_to"];
    if relation["rel_type"] == "m.replace" {
        return match (
            relation["event_id"].as_str(),
            message_content(&content["m.new_content"]),
        ) {
            (Some(original), Some(content)) => Classified::Edit { original, content },
            _ => Classified::Skipped,
        };
    }
    message_content(content).map_or(Classified::Skipped, Classified::Message)
}

fn message_content(content: &Value) -> Option<Content<'_>> {
    let body = content["body"].as_str()?;
    let kind = match content["msgtype"].as_str()? {
        "m.text" | "m.emote" | "m.notice" => {
            let relation = &content["m.relates_to"];
            // A thread's fallback reply to its previous message quotes nothing.
            let quoting =
                relation["m.in_reply_to"].is_object() && relation["is_falling_back"] != true;
            let body = if quoting {
                strip_reply_fallback(body)
            } else {
                body
            };
            return (!body.trim().is_empty()).then_some(Content {
                body: Some(body),
                attachment: None,
            });
        }
        "m.image" => "image",
        "m.file" => "file",
        "m.video" => "video",
        // mautrix bridges mark voice messages with MSC3245's flag.
        "m.audio" if content["org.matrix.msc3245.voice"].is_object() => "voice note",
        "m.audio" => "audio",
        // Including no msgtype at all: a redacted message.
        _ => return None,
    };
    // Since Matrix 1.10, a `filename` that differs from the body makes the body a caption.
    let (filename, caption) = match content["filename"].as_str() {
        Some(filename) if filename != body => (filename, Some(body)),
        _ => (body, None),
    };
    Some(Content {
        body: None,
        attachment: Some(chat::Attachment {
            kind: Some(kind),
            filename: Some(filename).filter(|filename| !filename.is_empty()),
            mime_type: content["info"]["mimetype"].as_str(),
            size: content["info"]["size"].as_i64(),
            caption: caption.filter(|caption| !caption.trim().is_empty()),
        }),
    })
}

/// Drops the quote a reply's body starts with for clients without reply support: its `>` lines
/// and the blank line after them.
fn strip_reply_fallback(body: &str) -> &str {
    let mut rest = body;
    while rest.starts_with('>') {
        rest = rest.split_once('\n').map_or("", |(_, after)| after);
    }
    rest.strip_prefix('\n').unwrap_or(rest)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn text(body: &str) -> Classified<'_> {
        Classified::Message(Content {
            body: Some(body),
            attachment: None,
        })
    }

    fn event(kind: &str, state_key: Option<&str>, content: Value) -> Event {
        Event {
            event_id: "$e".to_owned(),
            kind: kind.to_owned(),
            state_key: state_key.map(str::to_owned),
            sender: "@alice:example.org".to_owned(),
            origin_server_ts: 0,
            content,
        }
    }

    #[test]
    fn only_new_messages_and_skipped_kinds_append() {
        let message = json!({"msgtype": "m.text", "body": "Hi"});
        let reaction =
            json!({"m.relates_to": {"rel_type": "m.annotation", "event_id": "$m", "key": "+1"}});
        for appending in [
            event("m.room.message", None, message.clone()),
            event(
                "m.room.message",
                None,
                json!({"msgtype": "m.location", "body": "Here"}),
            ),
            event("m.reaction", None, reaction),
            event("m.sticker", None, json!({"body": "A sticker"})),
        ] {
            assert!(appending.appends(), "{}", appending.kind);
        }
        let edit = json!({
            "msgtype": "m.text",
            "body": "* Hi!",
            "m.new_content": {"msgtype": "m.text", "body": "Hi!"},
            "m.relates_to": {"rel_type": "m.replace", "event_id": "$m"},
        });
        for rewriting in [
            event("m.room.message", None, edit),
            event("m.room.redaction", None, json!({"redacts": "$m"})),
            event("m.room.name", Some(""), json!({"name": "Renamed"})),
            event(
                "m.room.member",
                Some("@alice:example.org"),
                json!({"membership": "join", "displayname": "A"}),
            ),
        ] {
            assert!(!rewriting.appends(), "{}", rewriting.kind);
        }
        // A state event is never a message, whatever its content.
        assert_eq!(
            event("m.room.message", Some(""), message).classify(),
            Classified::Skipped
        );
    }

    #[test]
    fn texts_emotes_and_notices_show_their_body() {
        for msgtype in ["m.text", "m.emote", "m.notice"] {
            let content = json!({"msgtype": msgtype, "body": "Hi"});
            assert_eq!(classify(&content), text("Hi"));
        }
    }

    #[test]
    fn a_reply_loses_its_quote_but_a_thread_message_keeps_its_text() {
        let reply = json!({
            "msgtype": "m.text",
            "body": "> <@alice:example.org> Question\n> second line\n\nAnswer",
            "m.relates_to": {"m.in_reply_to": {"event_id": "$question"}},
        });
        assert_eq!(classify(&reply), text("Answer"));
        let in_thread = json!({
            "msgtype": "m.text",
            "body": "> Quoted on purpose",
            "m.relates_to": {"rel_type": "m.thread", "event_id": "$root", "is_falling_back": true, "m.in_reply_to": {"event_id": "$root"}},
        });
        assert_eq!(classify(&in_thread), text("> Quoted on purpose"));
    }

    #[test]
    fn media_become_one_attachment_with_its_caption() {
        let captioned = json!({
            "msgtype": "m.image",
            "body": "Sunset",
            "filename": "beach.jpg",
            "info": {"mimetype": "image/jpeg", "size": 1_234_567},
        });
        let Classified::Message(Content {
            body: None,
            attachment: Some(attachment),
        }) = classify(&captioned)
        else {
            panic!("an attachment");
        };
        assert_eq!(
            (attachment.kind, attachment.filename, attachment.caption),
            (Some("image"), Some("beach.jpg"), Some("Sunset"))
        );
        assert_eq!(
            (attachment.mime_type, attachment.size),
            (Some("image/jpeg"), Some(1_234_567))
        );
        let voice =
            json!({"msgtype": "m.audio", "body": "voice.ogg", "org.matrix.msc3245.voice": {}});
        let Classified::Message(Content {
            attachment: Some(attachment),
            ..
        }) = classify(&voice)
        else {
            panic!("an attachment");
        };
        assert_eq!(
            (attachment.kind, attachment.filename, attachment.caption),
            (Some("voice note"), Some("voice.ogg"), None)
        );
        let audio = json!({"msgtype": "m.audio", "body": "song.mp3"});
        let Classified::Message(Content {
            attachment: Some(attachment),
            ..
        }) = classify(&audio)
        else {
            panic!("an attachment");
        };
        assert_eq!(attachment.kind, Some("audio"));
    }

    #[test]
    fn edits_name_their_original_and_carry_the_new_content() {
        let edit = json!({
            "msgtype": "m.text",
            "body": "* Fixed",
            "m.new_content": {"msgtype": "m.text", "body": "Fixed"},
            "m.relates_to": {"rel_type": "m.replace", "event_id": "$original"},
        });
        assert_eq!(
            classify(&edit),
            Classified::Edit {
                original: "$original",
                content: Content {
                    body: Some("Fixed"),
                    attachment: None
                }
            }
        );
    }

    #[test]
    fn redacted_and_unknown_messages_are_skipped() {
        for skipped in [
            json!({}),
            json!({"msgtype": "m.location", "body": "Here", "geo_uri": "geo:0,0"}),
            json!({"msgtype": "m.text", "body": "  "}),
            json!({"msgtype": "m.text", "body": "* x", "m.relates_to": {"rel_type": "m.replace"}}),
        ] {
            assert_eq!(classify(&skipped), Classified::Skipped);
        }
    }
}
