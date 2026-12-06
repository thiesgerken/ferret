# Plugins

## TLDR

A plugin turns one kind of origin into documents. It decides what a document is, the server only
chunks and indexes. v1 ships the bare minimum: **git** (repositories), **Paperless** and **carapace**.
[IMAP](#imap) and [AFFiNE](#affine) followed. Further plugins follow continuously, see [Roadmap](#roadmap).

## Contract

- **A connection** (a plugin configured by a user) **owns a source root** and may write into any
  source below it. The carapace
  plugin with root `carapace` writes `carapace/sessions`, `carapace/digests` and `carapace/facts`.
  Source names are paths, see [README](README.md#sources).
- **Ingest goes through the public REST API** with the run's token, which is scoped to the root and
  everything below it ([auth.md](auth.md#plugin-run-tokens)).
- **Incremental state** (last commit, last `modified` timestamp) lives in the connection's `state` and
  is only stored on success ([architecture.md](architecture.md#run-lifecycle)).
- **Deletions**, depending on what the origin offers:
  - The origin reports them (git diff): explicit `DELETE`.
  - The origin can list what exists (Paperless ids, IMAP UIDs): a sync, `seen` for every existing
    id, `PUT` for the changed ones, commit.
  - The origin is append-only (chat exports): no deletions.
- **External ids are stable** and derived from the origin's own ids, never from positions or
  timestamps of a run.

## v1

### git

Indexes files from a git repository: notes repos, code docs. Obsidian vaults synced with Syncthing
are the files plugin's job ([Roadmap](#roadmap)).

| Config | Meaning |
|---|---|
| `remote`, `branch`, `token` | repository to clone over HTTPS. `token` is write-only and sent as HTTP basic auth with the user `x-access-token`, which GitHub, GitLab and Gitea accept with a token as password. Changing `remote` needs it entered again, and so does a database restored without its `FERRET_CONFIG_KEY`. Branch, file filters, Markdown selection and browser-link templates explicitly preserve stored credentials |
| `include`, `exclude` | globs, e.g. `**/*.md`, `.obsidian/**` |
| `markdown` | globs of Markdown files, default `**/*.md`; everything else is `plain` |
| `url_template` | deep link with `{path}` (percent-encoded per segment) and `{commit}`, e.g. `obsidian://open?vault=main&file={path}` or `https://git.example.com/notes/src/commit/{commit}/{path}` |

- One document per file, `external_id = {path}`, `title` from the first `# ` heading of a
  Markdown file (deeper ones don't count), else its name in words (`product_review.md` becomes
  "Product Review": no extension, `_` and `-` as spaces, lowercase words capitalized). Other files
  keep their name (`main.rs`). `authors` from the last commit touching the file, `created_at` from
  the first.
- Only regular files: symlinks and submodules are skipped (a symlink could point at the worker's
  own files), so are files above 1 MiB and files that aren't UTF-8 text. Each skip is a line in
  the run log.
- Remotes are limited to HTTPS, so a connection can't reach the worker's filesystem or plain-HTTP
  services in the cluster. The worker's `FERRET_GIT_PROTOCOLS` (colon-separated, as git's
  `GIT_ALLOW_PROTOCOL` takes them, default `https`) widens that per deployment, e.g. to
  `https:file` for the compose demo's local repository. It applies to every user's connections
  on that worker, so with `file` any connection can read any repository the worker can. A git
  command that runs longer than 30 minutes fails the run.
- First run: full ingest inside a sync, commit at the end. Later runs:
  `git diff --name-status --no-renames <cursor> HEAD`, `PUT` changed files, `DELETE` removed ones
  (and files that can't be indexed any more), renames are both. The state stores the cursor
  (`HEAD` of the last successful run) and the indexing settings (remote, branch, globs,
  `url_template`, the title rule).
- Full sync instead when the cursor is no longer in the branch's history (force push) or the
  indexing settings changed, since files the diff doesn't mention may now be in or out.
- With `{commit}` in `url_template`, an unchanged file keeps the URL of the commit it was last
  indexed at. That commit shows the same content, so the link stays right.

### Paperless

- One document per Paperless document in the connection's root (e.g. `paperless`),
  `external_id` = Paperless id, `content_type = plain` with the OCR text from `content`.
- `meta`: correspondent, document type, tags (by name), archive serial number. `authors` = the
  correspondent. `created_at` = Paperless' `created` date at noon UTC (Paperless keeps only the
  date; noon keeps it in every time zone from UTC-11 to UTC+11). `url` =
  `{public_url}/documents/{id}/details`, `public_url` being the address people open (`url` when
  left out).
- Every run: a sync, list all ids (`/api/documents/?fields=id,modified`), `seen` for all of them,
  fetch the ones modified after the cursor (`id__in`, 100 at a time) and `PUT` them, commit.
  Deleted documents disappear with the sweep. Cursor = the newest `modified`, minus 10 minutes on
  the next run: Paperless sets `modified` before its save commits, so a save may commit after a
  listing with an older timestamp.
- Every list is paged `ordering=id`. Paperless's default order (`-created`, a date) has ties, and
  paging over ties can skip a document, which the sweep would then delete for good. A listing
  whose count changes between pages, or with an id twice, fails the run.
- The state stores the cursor and `url`/`public_url`. When they change, every document is fetched
  again, so links follow.
- Renaming a tag, correspondent or document type doesn't change a document's `modified`, so its
  documents keep the old name until they change otherwise.
- Requires Paperless-ngx 3.0 or later: requests pin API version 10, the newest 3.3 accepts
  (checked against v3.3.2's source). In 3.x, versions of a document stay out of the list, its
  `content` is the latest version's, and a new version bumps its `modified`.
- Auth: a Paperless API token (write-only config field, `Authorization: Token …`). Objects the
  token's user can't see are left out of `meta` with a line in the run log.
- The URL must reach Paperless directly, e.g. the in-cluster service
  (`http://paperless.apps-paperless.svc:8000`). A public hostname behind a login proxy answers
  with a redirect (302), which fails the run with that hint instead of being followed.
- Unlike git remotes, `url` may be any plain-HTTP address in the cluster, checked for neither
  scheme nor host. A user can point the worker at another in-cluster service, and the run log then
  tells which statuses it answers (never its bodies). Accepted for a household in v1. An
  admin-configured host allowlist for plugin targets is post-v1 (#21).

### carapace

Reads the user's carapace knowledge repo through its upstream remote. ferret never talks to
carapace itself.

**v1 parses the rendered Markdown** of the memory mirror (`src/carapace/memory/render.py`):

- YAML front matter: `kind`, `session_id`, `week_key`, `month_key`, `created_at`, `provenance`
  (digests: `period_key`, `coverage`).
- Body sections by heading: abstract (prose under the title), `## Outcomes`, `## Open loops`,
  `## On my mind`, `## Facts` with one `### <category>` per category, `## Friction`, `## Tags`.
- Fact lines: `- **<subject>**: <statement> _(<source_kind> · <confidence> confidence ·
  <durability or "dated until <date>"> · #<seq> ...)_`. render.py prints "dated until" whenever a
  fact has a `valid_until`, so a durable fact with one reads as dated. v2 fixes that.

This couples the plugin to carapace's render format. Parser tests run against fixtures rendered
by carapace, and a line that doesn't parse fails the run instead of being skipped.

**v2: JSON sidecars.** The mirror writes `ExtractionRecord` and `DigestRecord` as
`model_dump_json()` next to every Markdown file, and the plugin switches to those. carapace can then
change its rendering freely.

| Source | Documents | `external_id` | Text |
|---|---|---|---|
| `carapace/sessions` | one summary per session | `summary:{session_id}` | abstract, outcomes, open loops, on my mind |
| `carapace/sessions` | one per turn of a session archive | `turn:{session_id}:{seq}` | the rendered turn |
| `carapace/facts` | one per fact | `{session_id}/{hash of subject and statement}` | the fact, plus subject and category |
| `carapace/digests` | one per week and month | `{level}:{period_key}` | summary, highlights, open loops |
| `carapace/skills` | one per Markdown file under `skills/` | `{path}` | as in the git plugin, titled by the front matter's `name` |
| `carapace/files` | the repo's other Markdown files (workspace notes, research) | `{path}` | as in the git plugin |

- Fact `meta`: `category`, `subject`, `source_kind`, `confidence`, `durability`, `valid_until`,
  `session_id`. Summary `meta`: `week_key`, `month_key`,
  `provenance`. Turn `meta`: `session`, `session_title`, `session_started`,
  `session_origin` (who started the session, `user` or `automation`), `models` (the session's). Digest
  `meta`: `level`, `period_key`, `provenance`.
- A session's summary and turns share the source and the thread (`session_id`), since hits collapse
  per source and thread. Each turn's `parent` is the turn before it; the summary has none.
- A turn's `title` is its first user message on one line (120 characters), its `authors` the models
  that answered in it (not the user), `created_at` that message's timestamp (null for events
  carapace stored before stamping them, no fallback) and `modified_at` its latest event's.
- `created_at` (and `modified_at`) of summaries, facts and digests is when carapace extracted the
  record, the only timestamp the mirror has. A re-extraction moves it. A summary therefore sorts
  after its session's turns, as an epilogue.
- A fact that appears twice in one session (under two categories, say) is indexed once.
- `memory/facts/*.md` is ignored: it repeats the facts of the session files. So is every file
  other than Markdown and `conversation.json`: skills' code, lockfiles and configuration.
- Facts have no id of their own in carapace (`#<seq>` refers to source messages, several facts
  share them). The hash of subject and statement is stable as long as the fact is, and a reworded
  fact is a different fact.
- Incremental like the git plugin. The state stores the indexed commit and the indexing settings
  (`carapace_url`, the rule for files and skills, the layout of sessions, the title rule, what a
  turn's meta carries). A run
  diffs against that commit and puts the changed files' documents. A changed session file can lose
  facts, so the plugin also reads every changed or deleted file's version at the cursor
  (`git show <cursor>:<path>`) and deletes whatever that version held but the new one doesn't. This
  assumes a document comes from one path only, which holds since turns come from the archive and
  the summary from the Markdown: a session copied to a second file whose old copy is deleted in a
  later commit loses its documents until the next full sync.
- Full sync (one sync over the root, every document put, the sweep deletes what's gone) on the first
  run, after a force push, when the indexing settings changed (a new `carapace_url` changes every
  link, a new rule for files or a new layout of sessions must sweep what the old one let in, new turn
  meta must reach the turns of unchanged archives), and
  when an old version doesn't parse (a render format this plugin no longer reads).
- Config: `remote`, `branch`, `token` (write-only) like the git plugin, and `carapace_url`, the web
  UI that documents link to.
- `url` (relative to the configured carapace base URL): summaries
  `/memory/sessions?session={session_id}`, turns the chat at `/?session={session_id}`, facts link to
  their session's summary, digests
  `/memory/timeline?period={period_key}`, files `/knowledge?path={path}`.
- The git and carapace plugins share the repository handling in one module (`repo.rs`): a fresh
  full clone per run, per-file history, the regular-file, size and UTF-8 checks, and the diff since
  a commit. Archives skip the size check: they are mostly tool output, which no turn shows.

**Session archives** (`conversation.json`, written by `src/carapace/session/archive.py`) hold a
session's whole event history: `schema_version`, `session` (`session_id`, `title`, `created_at`,
...) and `history`, whose list index is an event's `seq`. Version 1 names the session's
`channel_type` (`cli`, `web`, `job`, ...), version 2 its `origin` (`user` or `job`) and `job_id`.
Version 3 renames jobs to automations (`origin` `user` or `automation`, `automation_id`), version 4
replaces `automation_id` with `owner`, what the session belongs to when committed. The plugin reads
all of them as the turn meta's `session_origin`, `user` or `automation`: a version 1 `job` channel
and a version 2 `job` origin as `automation`, any other channel as `user` (carapace's own
migration). It ignores `job_id`, `automation_id` and `owner`, which version 1 lacks and which
answer another question than who started the session. An archive is rewritten only when its
session is committed again, so all versions stay in a repository. The plugin finds
them by file name, like carapace does, since `path_prefix` is configurable. It renders one document
per turn, after [ferret-ingest-agents](https://github.com/jkuball/ferret-ingest-agents)' default
turn format:

- A turn is a conversational user message and everything up to the next turn. A later message
  joins it if it carries the open turn's `turn_id`, carapace's own rule (`session/transcript.py`):
  messages a turn starts with and messages handed to it while it runs. A message without a
  `turn_id`, written before turns had ids, always starts one. A user line starting with `/` is a
  slash command, left out, only if a `command` event follows it (carapace's own `memory/input.py`
  rule). Events before the first user message are dropped.
- `**<YYYY-MM-DD HH:MM UTC> · User**` and `**… · Agent (<model>)**` headers, one per message and
  per stretch of the agent's answer, `Automation (<name>)` instead of `User` for a message whose
  `trigger` names the automation run that sent it, a `---` rule between them (never at the top, where it would read as front matter), the text as written, attachments as
  `[attachment: <mime>, <name>]` lines.
- Tool calls as `- **<tool>** `<detail>``, the detail being `command`, `path`, `file_path`,
  `pattern`, `url` or `code`, else the arguments as JSON, on one line and cut at 300 characters.
  Below it `ok|failed · N lines, X KB` from the result paired by `tool_id` (failed: nonzero
  `exit_code`), or `no result`. Results without a `tool_id` pair with the oldest open call of the
  same tool, as carapace does for old events. No tool output: it repeats files that live elsewhere
  and would match every search for them.
- Thinking, approvals and carapace's security checks (`proxy_domain`, `credential_access` and
  `git_push` calls) are left out. Compaction only annotates events, so there is no summary to show.
- A turn's text is cut at 1,000,000 bytes, marked `…(truncated)`. A document goes to the server as
  one request under its 2 MB body limit, and a turn that fails its put would fail every run until
  carapace rewrote the archive.

## After v1

### IMAP

Indexes a mailbox over IMAP. MIME parsing with
[`mail-parser`](https://crates.io/crates/mail-parser).

| Config | Meaning |
|---|---|
| `server` | e.g. `imap.example.com`, with `:port` unless it's 993 |
| `tls` | default on. Off sends the password in plain text: only for a server next to the worker (the compose Dovecot, tests) |
| `username`, `password` | `password` is write-only, an app password where the provider has them |
| `exclude_folders` | by name, default Trash, Spam, Junk, Drafts, compared case-insensitively with the last segment of a folder's path (`INBOX.Trash` is `Trash`), decoded from IMAP's modified UTF-7 (`Entwürfe`, not `Entw&APw-rfe`). Folders the server marks `\Trash`, `\Junk` or `\Drafts` (RFC 6154) are always left out, whatever their name |
| `url_template` | deep link with `{message_id}` (percent-encoded, `@` kept), e.g. `mid:{message_id}` (RFC 2392). Without one, ferret's viewer is the origin |

**Identity**

- `external_id` = Message-ID without its angle brackets, so a mail in several folders is one
  document and a move to another folder is invisible to ferret. A mail without one gets a
  stand-in from the hash of its `Date`, `Subject` and sender (`no-message-id-…`), which survives
  moves as well.
- Source = the connection's root, e.g. `mail/personal`. Folders are not recorded (a folder filter
  would require tracking moves).
- `thread` = the first Message-ID in `References`, else `In-Reply-To`, else the mail's own id.
- `parent` = `In-Reply-To`, else the last Message-ID in `References`: the mail it answers.
- `content_type = email`, `title` = subject, `authors` = the senders' names (their addresses where
  a name is missing), `meta`: `to` and `cc` (`Name <address>`), `attachments` (file names).
  `created_at` = `modified_at` = the `Date` header, else when the mail arrived (`INTERNALDATE`).
- The text comes from the HTML body when there is one (its quote containers are more reliable
  than text markers), with a line break around every block element, else from the plain-text
  body.

**Sync and deletions**

- Every run is a sync over the account: per folder, `UID FETCH 1:* (UID INTERNALDATE ENVELOPE)`
  lists every mail's Message-ID (a few MB for 50k mails), `seen` goes out for all of them, the
  new ones are `PUT`, commit. Deleted mails, and mails moved into an excluded folder, disappear
  with the sweep.
- Per folder, `UIDVALIDITY` and the last UID are the cursor. A mail is new when its UID is above
  the cursor and its Message-ID is in no indexed UID of any folder: a mail moved or copied into
  another folder gets a new UID there, but isn't fetched again. A changed `UIDVALIDITY` (a folder
  recreated under the same name) makes all of that folder's mails new.
- New mails are fetched 50 at a time (`BODY.PEEK[]`, so they stay unread), in the order they were
  written (`Date` from the envelope, else when they arrived): the thread diff needs a thread's
  earlier mails indexed before its later ones, by the same date it compares.
- The state stores the cursors and the indexing settings (server, username, `url_template`, the
  quote rule). When those change, every mail is fetched again.
- The cursors are stored only with a successful run: a first sync that fails at 90% starts over.
  It fetches every mail again, the `PUT`s then come back unchanged, so it costs time, not data.
- No noise filter: unwanted mails get deleted at the origin.

**Stripping quoted text**, in this order:

1. **HTML quote containers** before the HTML-to-text conversion: `blockquote[type=cite]` (Apple
   Mail, Thunderbird), `.gmail_quote`, and Outlook's `#divRplyFwdMsg` reply header with everything
   after it (Outlook doesn't wrap the quoted mail).
2. **Text markers**, German and English: lines starting with `>`, attribution lines `On … wrote:`
   / `Am … schrieb …:` (also wrapped onto a second line), and everything from
   `-----Original Message-----` / `-----Ursprüngliche Nachricht-----` or a `From:`/`Von:` line
   followed by `Sent:`, `Date:`, `Gesendet:` or `Datum:` on.
3. **Thread diff**: the plugin loads the thread's earlier mails from ferret
   (`GET /api/documents?source=&thread=`, already stripped, earlier by `created_at`). From each
   new mail it removes every run of at least 3 consecutive lines that also appears in an earlier
   mail of the thread, after normalizing (`>` removed, whitespace collapsed, blank lines skipped).
   Diffing against the whole thread, not just the parent, also catches the parent's quote of the
   grandparent. Runs of 3 protect short lines like "Thanks!" that parent and reply happen to
   share. Top-posting and inline replies both work, only matching runs go. A thread's first mail
   skips this step. A run asks ferret once per thread and keeps the mails it puts itself.

Forwards (subject `Fwd:`, `Fw:`, `WG:`) skip steps 1 and 2: the forwarded mail is new to me. A
mail's text depends on which earlier mails of its thread ferret holds when it's put: an older mail
that turns up after its replies (moved in from elsewhere) doesn't retroactively strip them. A
refetch (a new `UIDVALIDITY`, new indexing settings) diffs a mail again against the thread as it
is then, so a reply first indexed whole can come back stripped. Accepted, it's a heuristic. Leftover duplicates are caught at search time by collapsing hits
per thread ([README](README.md#search)).

Tests run against the dev stack's Dovecot (`scripts/services/dovecot.sh`, also in the Nix checks)
with the fixture mails in `crates/ferret-plugins/fixtures/imap`, never against a real mailbox.

**Wishlist**: attachment text (PDFs, Office documents).

### AFFiNE

Indexes the docs of a workspace on a self-hosted AFFiNE (checked against 0.27.3). AFFiNE has no
Markdown export for private docs and no personal access tokens for its API, so the plugin signs in
as a user and turns each doc's Yjs state into Markdown itself.

| Config | Meaning |
|---|---|
| `url` | AFFiNE as the worker reaches it, e.g. the in-cluster service. Not behind a login proxy: a redirect fails the run |
| `public_url` | the address people open, which documents link to. `url` when left out |
| `workspace_id` | the id in the workspace's address, `/workspace/<id>/…` |
| `email`, `password` | the user the plugin signs in as, `password` write-only. Invite a ferret user with read access to the workspace rather than using your own account |

- One document per doc outside the trash, `external_id` = doc id, `content_type = markdown`,
  `title` from the page (the root doc's title when the page has none), `created_at` from the root
  doc, `modified_at` = the server's `updatedAt`, `url` = `{public_url}/workspace/{workspace}/{doc}`.
- Every run signs in (`POST /api/auth/sign-in`, session cookie) and is a sync:
  - The workspace's root doc (`GET /api/workspaces/{ws}/docs/{ws}`, Yjs) lists every doc
    (`meta.pages`) and whether it's in the trash. The trash lives only there.
  - `seen` for every doc outside the trash. Trashed and deleted docs disappear with the sweep.
  - GraphQL `recentlyUpdatedDocs`, newest first, finds the docs the server changed after the cursor.
    Those are fetched (`GET /api/workspaces/{ws}/docs/{doc}`) and `PUT`. It pages with
    `updatedAt < after`, so each page asks up to and including the last one's time, and repeats are
    dropped: ties at a page's end are never skipped. A full page of docs with one and the same time
    can't be paged past and fails the run.
  - A doc the root doc lists but the server has no content for yet (no client synced it) is
    skipped. A full fetch logs how many.
- Cursor = the newest `updatedAt`, minus 10 minutes on the next run: a save during the last
  listing, and AFFiNE's merge lag (`updatedAt` is the newest merged update's time, visible once the
  server merged it). The state also stores the settings (`url`, `public_url`, `workspace_id`),
  whose change fetches every doc again, and the trashed doc ids: leaving the trash doesn't change a
  doc on the server, so a doc that left it is fetched by itself (`workspace.doc(docId)` for its
  `updatedAt`).
- What only the root doc knows doesn't change a doc on the server, so it shows on the doc's next
  edit (or a full fetch): a linked doc's new title in the docs that link to it. For the same reason
  the documents carry no `meta`: AFFiNE's tags and a doc's mode (page or edgeless) live in the root
  doc too, and would go stale the same way.
- Yjs → Markdown (`affine/markdown.rs`, on `yrs`): paragraphs (text, headings, quotes), lists
  (bulleted, numbered, todo, toggle, nested), code, dividers, tables, databases (title, then a table
  of the rows with their cells, select options by name), equations, images by caption, attachments
  by name, bookmarks and embeds as links. Linked docs, inline references and synced docs become
  `[title](link)`. Inline bold, italic, strike, code and links keep their Markdown. Canvas-only
  elements of edgeless docs (shapes, connectors, frames) are left out, their notes read like a page.
  A block type the plugin doesn't know keeps its text, and the run log names it. A block among its
  own descendants (a corrupt doc, or two moves merged into a cycle) renders once.
- Not AFFiNE's own converter (`affine_doc_loader`): it's AGPL-3.0-only, and ferret is MIT.

## Roadmap

In rough order of value per effort:

1. **Files**: implemented as mounted-filesystem directory discovery and selected plaintext/code
   indexing. See the maintained [files guide](../plugins/files.md). Kubernetes supplies read-only
   mounts directly to workers; no Syncthing service or blanket Obsidian exclusion is required.
2. **Outlook** (work), as its own plugin: Microsoft Graph rather than [IMAP](#imap).
3. **Chats** (WhatsApp and Signal exports), see [Chats](#chats). Bridged chats come from a Matrix
   homeserver, see [matrix.md](matrix.md).
4. **Saved articles** (Karakeep or Wallabag). Only what I read or saved, no news firehose.

### Chats

A chat plugin cuts a conversation into documents, one per **segment**:

1. `external_id = {channel}:{first message id}`, `thread = {channel}`, `content_type = plain`.
2. One open segment per channel. A message within the pause (~1 h) of the previous one is appended,
   and the plugin re-sends the whole segment.
3. A segment closes after a pause or at a size cap (~8k characters, a few chunks). A closed segment
   never changes again, so late messages can't shift boundaries and produce duplicates (chats are
   append-only, no sync sweep would clean them up).
4. A segment under ~200 characters stays open across a pause, so a lone "ok" never becomes its own
   document.
5. The plugin state holds the cursor (last message id, open segment). Messages at or before the
   cursor are skipped, so overlapping exports are harmless.
6. The plugin renders the text: a header line (channel, participants, date), optionally the last
   message of the previous segment as context, then one line per message (`[22:14] Alice: ...`).

The parameters are guesses. They are plugin config, tunable once there are relevance judgments.
The viewer lists a chat's segments through `thread`, flat, as segments have no `parent`.

Exports as the only copy: keep the raw zips until the importer has proven itself on real data
([README](README.md#backups)).
