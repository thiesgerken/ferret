# Matrix

Status: approved design. This is rationale and scope, not the operator contract; the maintained
plugin guide follows with the implementation. Why the homeserver is the origin rather than a chat
archive of ferret's is [ADR 0010](../adr/0010-bridged-chats-come-from-the-matrix-homeserver.md).

## Purpose and boundaries

One Matrix account becomes searchable like WhatsApp and Signal today: chat segments in Markdown,
one thread per room. Most of its rooms are portals of bridges (mautrix-whatsapp, mautrix-signal,
later others), the rest are native Matrix rooms. The plugin reads the client-server API as that
account and never sends, joins, leaves or marks anything as read.

The homeserver is the origin. Bridges are its business: ferret neither deploys nor configures
them, and how much history a bridge backfills is its own setting. What ferret relies on is the
supported setup below.

## Supported setup

- An access token for the account that should be searchable, with full access to it (the
  client-server API has no read-only token). Typically the personal account, issued as a
  long-lived token, for example a MAS compatibility token.
- The rooms to index are joined by that account and **unencrypted**. Bridges therefore run with
  their own end-to-end encryption off. Encrypted rooms are skipped and counted in the run log; a
  room that turns on encryption later loses its segments at the next run.
- **Double puppeting** is optional. Without it, the account's own messages sent from the phone
  arrive from the bridge's ghost of the account and show up under its messenger name; with it,
  they arrive as the account itself and render as `Me`.
- Workers reach the homeserver directly, inside the cluster rather than through the public
  ingress.

## Connection configuration

- `homeserver_url`: the client-server API root.
- `access_token`: required, encrypted by ferret, write-only.
- `expected_user_id`: the account's full user ID. `/whoami` must return it before a run starts
  and before every sweep, so a token for another account fails the run instead of sweeping the
  source. The counterpart of the chat archives' `expected_store_id`.
- `allow_chats` / `block_chats`: exact room IDs. Empty `allow_chats` includes every indexable
  room, `block_chats` wins, an ID the account has not joined fails the run. Bridge management
  rooms (the DM with a bridge bot) are not recognized automatically; block them here.

## Rooms

Indexable are joined rooms without `m.room.encryption` that are not spaces. Invites are ignored.
A room the account leaves, or is removed from (for example when a bridge cleans up the portal of
a deleted chat), loses its segments: the homeserver no longer offers it to the account, so ferret
does not keep it either.

Each room's network comes from its bridge state event (`m.bridge`, protocol ID); a room without
one is native. Segments go to `<source root>/<network>`, such as `chat/matrix/whatsapp`,
`chat/matrix/signal` and `chat/matrix/native`, so restricting a search to one network stays a
source filter. The network is also in the metadata.

- **Title:** the room name, else the display name of the other member of a direct chat, else the
  room ID.
- **Kind:** `direct` with one other member besides the account and the bridge bot (`m.bridge`'s
  `bridgebot`), otherwise `group`.
- **Thread:** the room ID.
- **URL:** the matrix.to permalink of the segment's first event, so a hit opens the room at that
  message in the user's Matrix client.

## Content

Segmentation, Markdown rendering, escaping and authors are the shared chat module's, as for
WhatsApp and Signal.

- Indexed: `m.text`, `m.emote` and `m.notice` bodies, and images, files, audio and video as one
  attachment line each (type, file name, MIME type, size, caption). Binary media is never
  fetched.
- Edits (`m.replace`): the latest content with an "(edited)" marker, at the original's place.
- Redactions remove the message. That includes disappearing messages a bridge redacts when they
  expire, unlike the Signal chat archive, which keeps them.
- Replies render as ordinary messages; a reply fallback (the quoted `> <@user> …` prefix) is
  stripped. Messages in Matrix threads appear inline, in timeline order.
- Skipped: reactions, receipts, membership changes, calls, polls, locations, stickers.
- Senders: `Me` for the account, otherwise the member's current display name in the room, else
  their user ID. Current names, as for Signal: a rename re-renders the room.

## Change detection and reconciliation

`/sync` with a `since` token is the change journal, but only as a detector: a filter with a
timeline limit of 1 and lazy-loaded members keeps each response small, and the plugin takes from
it which rooms changed (timeline events, state changes, joins, leaves). The token is the cursor's
checkpoint. Room contents are never assembled from sync timelines, so a `limited` timeline (a gap
the sync did not fill) needs no special handling.

The shared chat reconciliation carries over: a full run when there is no usable cursor or the
connection's settings changed, a drain to a fixed boundary captured after traversal, a thread
sync per affected room, and an identity recheck before each sweep. Its checkpoint becomes an
opaque string, because sync tokens are not integers. A `since` token the homeserver rejects
forces a full reconciliation, like an expired journal does for the chat archives.

An affected room takes one of two paths:

- **Append:** segments are cut greedily from the start, so appending never moves an earlier
  boundary: everything before the room's last segment stays as it is. The cursor keeps, per
  room, the event that opens its last segment and the last event the previous read saw. The
  plugin reads forward from the opener (`/context`, then `/messages` forward, all event types),
  and that read decides: when everything after the last event seen is a new message or an event
  type segments skip, it puts the last segment and any new ones. Nothing can disappear, so this
  path needs no sweep. A message in a busy chat costs a few requests, whatever the chat's age
  and however many messages arrived since the last run.
- **Rebuild:** everything else (an edit, a redaction, a member or room state change in what the
  forward read finds, a room without a remembered opener, a first or full run) reads the whole
  room through `/messages`, re-renders every segment inside a thread sync and sweeps what no
  longer exists. Unchanged segments come back
  `unchanged` without re-chunking or re-embedding, but a years-long chat still means reading all
  of it. Chats with disappearing messages redact often and so mostly take this path.

## Status

The run log counts rooms in total, skipped encrypted rooms, rebuilt rooms and appended rooms.
ferret does not report bridge health: the client-server API has no standard way to read it, and
a successful run says nothing about whether a bridge still receives. That is the cluster's
monitoring.

## Open points

- Whether every bridge in use redacts expired disappearing messages, and how a bridge's history
  cap affects what a first run finds. Both are the bridge's behavior; the plugin guide states what
  ferret does with what arrives.
- Expiry of the access token type in use. A token that expires fails the run until replaced.

## Rejected alternatives

- **Assembling rooms from sync timelines** instead of re-reading them: needs gap handling for
  every `limited` timeline and per-event state, where the append path gets the common case cheap
  with neither.
- **Deciding the path from the sync timeline:** with a timeline limit of 1, a room with more
  than one new event comes back `limited`, so a busy chat would almost never append. A larger
  limit only moves the threshold and grows every sync response; the forward read sees every
  event anyway.
- **Rebuilding every affected room in full:** correct and simpler, but a new message in a chat
  that has run for years would re-read and re-send all of it on every run.
- **An appservice or bot account for ferret:** every bridge would have to invite it into every
  portal, including each new chat's, for a gain (a token without the personal account's reach)
  that a personal search index does not need.
- **Reading the homeserver's or the bridges' databases:** internal schemas, and the bridges keep
  only staging data.

## Sources

- [Client-server API: `/sync`, `/messages`, `/context`, `/whoami`, filters, redactions, relations](https://spec.matrix.org/latest/client-server-api/)
- [Matrix URIs and matrix.to permalinks](https://spec.matrix.org/latest/appendices/#matrixto-navigation)
- [MSC2346: bridge info state event (`m.bridge`)](https://github.com/matrix-org/matrix-spec-proposals/pull/2346)
- [mautrix bridges: backfill](https://docs.mau.fi/bridges/general/backfill.html)
- [mautrix release notes, February 2025: Signal backfill from the link-time history transfer](https://mau.fi/blog/2025-02-mautrix-release/)
