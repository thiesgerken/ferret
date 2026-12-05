//! What chat plugins share: Markdown segments of a chat's messages, and the finite reconciliation
//! of a chat origin's inventory and change journal into those segments.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    time::Duration,
};

use chrono::{DateTime, Utc};
use ferret_api::{ContentType, DocumentPut, PutResponse, internal::RunStats};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{PluginError, Run};

pub const SEGMENT_CHARS: usize = 8_000;
/// About one segment per day of conversation, but a conversation running past midnight stays in
/// one segment.
pub const PAUSE_SECONDS: i64 = 24 * 3_600;
const MESSAGE_SEPARATOR: &str = "\n\n";
/// Markdown's hard line break as two trailing spaces: unlike a trailing backslash, it stays
/// invisible in search snippets.
const LINE_BREAK: &str = "  \n";

/// A chat as segments see it.
pub struct Chat<'a> {
    pub id: &'a str,
    pub kind: &'a str,
    /// The chat's name, or its ID for an unnamed chat.
    pub title: String,
}

impl<'a> Chat<'a> {
    pub fn new(id: &'a str, kind: &'a str, name: Option<&str>) -> Self {
        Self {
            id,
            kind,
            title: name.unwrap_or(id).chars().take(256).collect(),
        }
    }
}

/// A message as segments see it, with its sender already resolved by the plugin.
pub struct Message<'a> {
    /// Unique within its chat; a segment is named after the message that opens it.
    pub id: String,
    pub sender: String,
    /// Unix seconds.
    pub ts: i64,
    pub edited: bool,
    pub attachments: Vec<Attachment<'a>>,
    pub body: Option<&'a str>,
    /// Recorded in the metadata of a segment this message opens, next to its ID.
    pub segment_meta: Map<String, Value>,
    /// Where the message opens at its origin; the URL of a segment this message opens.
    pub url: Option<String>,
}

/// Attachment metadata; the binary itself is never indexed.
#[derive(Clone, Debug, PartialEq)]
pub struct Attachment<'a> {
    pub kind: Option<&'a str>,
    pub filename: Option<&'a str>,
    pub mime_type: Option<&'a str>,
    /// Bytes.
    pub size: Option<i64>,
    pub caption: Option<&'a str>,
}

/// Checks a connection to a chat archive API (private HTTP with a hexadecimal bearer secret,
/// pinned to one store) and returns its URL without a trailing slash. `plugin` names the plugin in
/// errors.
pub fn validate_connection(
    plugin: &str,
    url: &str,
    token: &str,
    expected_store_id: &str,
) -> Result<String, PluginError> {
    let url = origin_url(plugin, url)?;
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(
            format!("{plugin} requires a 64-character hexadecimal archive bearer token").into(),
        );
    }
    if expected_store_id.len() != 32
        || !expected_store_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(format!(
            "{plugin} expected_store_id must be 32 lowercase hexadecimal characters"
        )
        .into());
    }
    Ok(url)
}

/// Checks an origin's API root (HTTP(S) without credentials, query or fragment) and returns it
/// without a trailing slash. `plugin` names the plugin in errors.
pub fn origin_url(plugin: &str, url: &str) -> Result<String, PluginError> {
    let url = reqwest::Url::parse(url)
        .map_err(|_| format!("{plugin} requires an absolute HTTP(S) URL"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(format!(
            "{plugin} requires an HTTP(S) URL without credentials, query or fragment"
        )
        .into());
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

pub fn http_client() -> Result<reqwest::Client, PluginError> {
    Ok(reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

pub fn digest_id(value: &str) -> String {
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(value.as_bytes()) {
        write!(hex, "{byte:02x}").expect("formatting into a string");
    }
    hex
}

pub fn timestamp(ts: i64) -> Result<DateTime<Utc>, PluginError> {
    DateTime::from_timestamp(ts, 0).ok_or_else(|| "Chat message timestamp is out of range".into())
}

pub async fn put(
    run: &Run,
    document: &DocumentPut,
    stats: &mut RunStats,
) -> Result<(), PluginError> {
    match run.api.put_document(document).await? {
        PutResponse::Created { .. } | PutResponse::Updated { .. } => stats.put += 1,
        PutResponse::Unchanged { .. } => stats.unchanged += 1,
        PutResponse::Excluded => {}
    }
    Ok(())
}

/// One message as a Markdown block: a bold sender line, then attachments, text and captions, joined
/// by hard line breaks because the viewer renders single newlines as spaces.
pub fn message_block(message: &Message, at: DateTime<Utc>, with_date: bool) -> String {
    let stamp = at.format(if with_date {
        "%Y-%m-%d %H:%M UTC"
    } else {
        "%H:%M"
    });
    let edited = if message.edited { " (edited)" } else { "" };
    let mut lines = vec![format!(
        "**{}** · {stamp}{edited}",
        escape_inline(&message.sender)
    )];
    lines.extend(message.attachments.iter().filter_map(attachment_line));
    let captions = message
        .attachments
        .iter()
        .filter_map(|attachment| attachment.caption);
    for text in message.body.into_iter().chain(captions) {
        // Untrimmed indentation would turn a line after a blank one into a code block.
        lines.extend(
            text.trim()
                .lines()
                .map(|line| escape_block_start(line.trim())),
        );
    }
    lines.join(LINE_BREAK)
}

pub fn attachment_line(attachment: &Attachment) -> Option<String> {
    let size = attachment.size.filter(|size| *size > 0).map(human_size);
    let parts: Vec<_> = [attachment.kind, attachment.filename, attachment.mime_type]
        .into_iter()
        .flatten()
        .map(escape_inline)
        .chain(size)
        .collect();
    (!parts.is_empty()).then(|| format!("Attachment: {}", parts.join(" · ")))
}

pub fn human_size(bytes: i64) -> String {
    if bytes < 1_000 {
        return format!("{bytes} B");
    }
    let mut size = bytes as f64 / 1_000.0;
    for unit in ["kB", "MB", "GB"] {
        if size < 1_000.0 {
            return format!("{size:.1} {unit}");
        }
        size /= 1_000.0;
    }
    format!("{size:.1} TB")
}

/// Keeps a line of user text from opening a Markdown block (heading, list, quote, code fence,
/// table, HTML, thematic break, setext underline, link definition). Other punctuation like `:)`
/// stays unescaped, since agents read this text raw. Inline emphasis stays too, messengers' own
/// `*bold*` is close enough.
fn escape_block_start(line: &str) -> String {
    let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    // A table's delimiter row may also start with the alignment colon.
    let delimiter_row = line.contains('-')
        && line
            .chars()
            .all(|c| matches!(c, '|' | ':' | '-' | ' ' | '\t'));
    match line[digits..].chars().next() {
        Some('#' | '>' | '-' | '+' | '*' | '=' | '_' | '`' | '~' | '|' | '<' | '[')
            if digits == 0 =>
        {
            format!("\\{line}")
        }
        Some(':') if delimiter_row => format!("\\{line}"),
        Some('.' | ')') if digits > 0 => format!("{}\\{}", &line[..digits], &line[digits..]),
        _ => line.to_owned(),
    }
}

/// Keeps text inside our own Markdown (the bold sender, attachment metadata) from closing it or
/// starting code, links or emphasis.
fn escape_inline(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '`' | '*' | '_' | '~' | '[' | ']' | '<') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// Splits one chat's messages, pushed in order, into segment documents.
pub struct Segments<'a> {
    source: &'a str,
    chat: &'a Chat<'a>,
    chat_hash: String,
    current: Option<DocumentPut>,
    current_chars: usize,
    previous: Option<DateTime<Utc>>,
}

impl<'a> Segments<'a> {
    pub fn new(source: &'a str, chat: &'a Chat<'a>) -> Self {
        Self {
            source,
            chat,
            chat_hash: digest_id(chat.id),
            current: None,
            current_chars: 0,
            previous: None,
        }
    }

    /// Adds a message to the open segment, or opens a new one and returns the completed one.
    pub fn push(&mut self, message: Message) -> Result<Option<DocumentPut>, PluginError> {
        let at = timestamp(message.ts)?;
        let continuation = self
            .previous
            .filter(|previous| (at - *previous).num_seconds() < PAUSE_SECONDS)
            .map(|previous| message_block(&message, at, at.date_naive() != previous.date_naive()))
            .filter(|block| {
                self.current_chars + MESSAGE_SEPARATOR.len() + block.chars().count()
                    <= SEGMENT_CHARS
            });
        let completed = match continuation {
            Some(block) => {
                let doc = self.current.as_mut().expect("segment");
                doc.text.push_str(MESSAGE_SEPARATOR);
                doc.text.push_str(&block);
                self.current_chars += MESSAGE_SEPARATOR.len() + block.chars().count();
                None
            }
            // One oversized message stays intact; the server's ordinary chunker handles its size.
            None => {
                let block = message_block(&message, at, true);
                self.current_chars = block.chars().count();
                self.current.replace(self.segment(&message, at, block))
            }
        };
        let doc = self.current.as_mut().expect("segment");
        if !doc.authors.contains(&message.sender) {
            doc.authors.push(message.sender);
        }
        doc.meta
            .insert("last_message_at".to_owned(), json!(at.to_rfc3339()));
        self.previous = Some(at);
        Ok(completed)
    }

    /// The open segment, once every message is pushed.
    pub fn finish(self) -> Option<DocumentPut> {
        self.current
    }

    fn segment(&self, first: &Message, at: DateTime<Utc>, text: String) -> DocumentPut {
        let mut meta = first.segment_meta.clone();
        meta.extend([
            ("chat_id".to_owned(), json!(self.chat.id)),
            ("chat_kind".to_owned(), json!(self.chat.kind)),
            ("first_message_id".to_owned(), json!(first.id)),
        ]);
        DocumentPut {
            source: self.source.to_owned(),
            external_id: format!("{}/{}", self.chat_hash, digest_id(&first.id)),
            content_type: ContentType::Markdown,
            title: Some(self.chat.title.clone()),
            text,
            url: first.url.clone(),
            thread: Some(self.chat.id.to_owned()),
            parent: None,
            authors: Vec::new(),
            created_at: Some(at),
            modified_at: None,
            meta,
        }
    }
}

/// What a connection selects from its origin; a change forces a full reconciliation.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub url: String,
    /// The identity the connection pins its origin to.
    // Signal and WhatsApp cursors saved before the field was origin-neutral call it
    // `expected_store_id`; reading them under that name keeps their next run incremental.
    #[serde(alias = "expected_store_id")]
    pub identity: String,
    pub allow_chats: BTreeSet<String>,
    pub block_chats: BTreeSet<String>,
}

impl Settings {
    pub fn allows(&self, id: &str) -> bool {
        !self.block_chats.contains(id)
            && (self.allow_chats.is_empty() || self.allow_chats.contains(id))
    }
}

#[derive(Serialize, Deserialize)]
pub struct Cursor<C, K> {
    pub version: u32,
    pub checkpoint: K,
    pub settings: Settings,
    pub chats: BTreeMap<String, C>,
}

/// What changed at an origin since a checkpoint, up to the journal's current head.
pub struct Changes<K> {
    /// The head the changes run up to: the next checkpoint.
    pub high: K,
    /// The chats with changes after the checkpoint; empty without one.
    pub chats: BTreeSet<String>,
    /// The origin's state, for the run log.
    pub status: String,
}

/// An origin's journal can no longer replay from a checkpoint; reconciliation restarts in
/// full.
#[derive(Debug)]
pub struct Expired;

impl std::fmt::Display for Expired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Chat journal checkpoint expired")
    }
}

impl std::error::Error for Expired {}

/// A chat origin's API: a chat inventory keyed by chat ID, and a change journal naming the chats
/// that changed.
pub trait ChatOrigin {
    type Chat: PartialEq + Serialize;
    /// A position in the change journal, opaque to the reconciliation.
    type Checkpoint: Serialize;

    /// The journal's head, and the chats with changes after `after`, if given. Must check the
    /// origin's identity first. Fails with [`Expired`] when the journal can no longer replay from
    /// `after`.
    async fn changes(
        &self,
        after: Option<&Self::Checkpoint>,
    ) -> Result<Changes<Self::Checkpoint>, PluginError>;
    /// The current inventory. Given the `previous` one, an origin may take its entries for chats
    /// outside `changed` as they are.
    async fn chats(
        &self,
        previous: Option<&BTreeMap<String, Self::Chat>>,
        changed: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, Self::Chat>, PluginError>;
    /// Must reach the origin and fail if its identity changed or the journal from `checkpoint`
    /// is no longer replayable: it is the last check before a sweep deletes documents.
    async fn recheck(&self, checkpoint: &Self::Checkpoint) -> Result<(), PluginError>;
    /// Whether the plugin indexes this kind of chat at all, before the connection's filters.
    fn indexable(chat: &Self::Chat) -> bool;
    /// The source a chat's segments go to, at or below the connection's source root.
    fn source(root: &str, _chat: &Self::Chat) -> String {
        root.to_owned()
    }
    async fn ingest_chat(
        &self,
        run: &Run,
        chat: &Self::Chat,
        stats: &mut RunStats,
    ) -> Result<(), PluginError>;
    /// Puts a changed chat's new messages without rewriting its earlier segments, if all that
    /// changed is messages added at its end. Returns whether it did; if not, it put nothing and
    /// the chat is rebuilt.
    async fn append_chat(
        &self,
        _run: &Run,
        _chat: &Self::Chat,
        _stats: &mut RunStats,
    ) -> Result<bool, PluginError> {
        Ok(false)
    }
}

/// Full when there is no usable cursor, incremental from the cursor's checkpoint otherwise, and
/// full again when the journal can no longer replay from it. Returns the next cursor.
pub async fn reconcile<A: ChatOrigin>(
    run: &Run,
    origin: &A,
    settings: &Settings,
    previous: Option<&Cursor<A::Chat, A::Checkpoint>>,
    cursor_version: u32,
    stats: &mut RunStats,
) -> Result<Cursor<A::Chat, A::Checkpoint>, PluginError> {
    match reconcile_from(run, origin, settings, previous, cursor_version, stats).await {
        Err(error) if error.is::<Expired>() => {
            run.log.line(
                "Journal replay range expired; restarting full reconciliation (lost replay range)",
            );
            reconcile_from(run, origin, settings, None, cursor_version, stats).await
        }
        result => result,
    }
}

async fn reconcile_from<A: ChatOrigin>(
    run: &Run,
    origin: &A,
    settings: &Settings,
    previous: Option<&Cursor<A::Chat, A::Checkpoint>>,
    cursor_version: u32,
    stats: &mut RunStats,
) -> Result<Cursor<A::Chat, A::Checkpoint>, PluginError> {
    let previous = previous.filter(|cursor| cursor.settings == *settings);
    let start = origin
        .changes(previous.map(|cursor| &cursor.checkpoint))
        .await?;
    run.log.line(start.status);
    let previous_chats = previous.map(|cursor| &cursor.chats);
    let mut chats = origin.chats(previous_chats, &start.chats).await?;
    validate_filters(settings, &chats)?;
    let (root_sync, affected) = match previous_chats {
        None => (
            Some(run.api.start_sync(&run.source).await?.sync_id),
            chats.keys().cloned().collect(),
        ),
        Some(previous_chats) => {
            let mut affected = start.chats;
            affected.extend(metadata_changes(previous_chats, &chats));
            (None, affected)
        }
    };
    let mut checkpoint = start.high;
    let mut syncs = Vec::new();
    // Nothing traversed, nothing to drain: what changed since the start, the next run reads.
    if !affected.is_empty() {
        update(
            run,
            origin,
            settings,
            previous_chats,
            &chats,
            &affected,
            &mut syncs,
            stats,
        )
        .await?;
        // Capture the replay boundary after traversal, not before it: backfill can arrive behind
        // both keysets. This fixed drain is finite even when the origin keeps changing.
        let end = origin.changes(Some(&checkpoint)).await?;
        let latest_chats = origin.chats(Some(&chats), &end.chats).await?;
        validate_filters(settings, &latest_chats)?;
        let mut affected = end.chats;
        affected.extend(metadata_changes(&chats, &latest_chats));
        update(
            run,
            origin,
            settings,
            Some(&chats),
            &latest_chats,
            &affected,
            &mut syncs,
            stats,
        )
        .await?;
        chats = latest_chats;
        checkpoint = end.high;
    }
    // No traversal failure authorizes any sweep. Recheck retention and identity immediately
    // before each destructive commit.
    let beginning = previous.map_or(&checkpoint, |cursor| &cursor.checkpoint);
    for sync in syncs.iter().copied().chain(root_sync) {
        origin.recheck(beginning).await?;
        stats.deleted += run.api.commit_sync(sync).await?.deleted;
    }
    run.log.line(format!(
        "{} put, {} unchanged, {} deleted; {} chats checked; unchanged chats skipped",
        stats.put,
        stats.unchanged,
        stats.deleted,
        chats.len()
    ));
    Ok(Cursor {
        version: cursor_version,
        checkpoint,
        settings: settings.clone(),
        chats,
    })
}

fn validate_filters<C>(
    settings: &Settings,
    chats: &BTreeMap<String, C>,
) -> Result<(), PluginError> {
    if settings
        .allow_chats
        .iter()
        .chain(&settings.block_chats)
        .any(|id| !chats.contains_key(id))
    {
        return Err("Chat filter references a missing chat ID the origin does not list; inspect the origin's chat inventory and update moved/removed IDs before retrying (filters fail closed)".into());
    }
    Ok(())
}

fn metadata_changes<C: PartialEq>(
    before: &BTreeMap<String, C>,
    after: &BTreeMap<String, C>,
) -> BTreeSet<String> {
    before
        .keys()
        .chain(after.keys())
        .filter(|id| before.get(*id) != after.get(*id))
        .cloned()
        .collect()
}

/// Updates every `affected` chat: appends to it if its inventory entry is unchanged and the origin
/// can, and otherwise rebuilds it in a thread sync at its source, and at the source it had
/// `before` if that differs, so segments a chat left behind are swept too. Appending needs no
/// sweep: nothing it doesn't put again goes away.
#[allow(clippy::too_many_arguments)]
async fn update<A: ChatOrigin>(
    run: &Run,
    origin: &A,
    settings: &Settings,
    before: Option<&BTreeMap<String, A::Chat>>,
    chats: &BTreeMap<String, A::Chat>,
    affected: &BTreeSet<String>,
    syncs: &mut Vec<Uuid>,
    stats: &mut RunStats,
) -> Result<(), PluginError> {
    for id in affected {
        let chat = chats.get(id);
        let included = chat.filter(|chat| A::indexable(chat) && settings.allows(id));
        let unchanged = before.and_then(|before| before.get(id)) == chat;
        if let Some(chat) = included.filter(|_| unchanged)
            && origin.append_chat(run, chat, stats).await?
        {
            continue;
        }
        let mut sources: BTreeSet<_> = [before.and_then(|before| before.get(id)), chat]
            .into_iter()
            .flatten()
            .map(|chat| A::source(&run.source, chat))
            .collect();
        // A chat neither inventory knows can only have segments at the root.
        if sources.is_empty() {
            sources.insert(run.source.clone());
        }
        for source in sources {
            syncs.push(run.api.start_thread_sync(&source, id).await?.sync_id);
        }
        if let Some(chat) = included {
            origin.ingest_chat(run, chat, stats).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_saved_under_the_store_id_name_still_match() {
        let settings = Settings {
            url: "http://archive.example.org".to_owned(),
            identity: "0123456789abcdef0123456789abcdef".to_owned(),
            allow_chats: BTreeSet::new(),
            block_chats: BTreeSet::from(["a-chat".to_owned()]),
        };
        let saved = json!({
            "url": "http://archive.example.org",
            "expected_store_id": "0123456789abcdef0123456789abcdef",
            "allow_chats": [],
            "block_chats": ["a-chat"],
        });
        let read: Settings = serde_json::from_value(saved).unwrap();
        assert!(
            read == settings,
            "a changed identity would force a full reconciliation"
        );
        let fresh = serde_json::to_value(&settings).unwrap();
        assert_eq!(fresh["identity"], "0123456789abcdef0123456789abcdef");
        assert!(serde_json::from_value::<Settings>(fresh).unwrap() == settings);
    }
}
