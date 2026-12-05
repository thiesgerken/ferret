# Matrix

The `matrix` built-in plugin indexes the joined rooms of one Matrix account over the client-server API, with the homeserver as their origin. Most of these rooms are usually portals of bridges such as mautrix-whatsapp or mautrix-signal, which makes chats from other messengers searchable without a chat archive of ferret's own. The plugin only reads: it never sends, joins, leaves or marks anything as read. Why the homeserver is the origin is explained in [ADR 0010](../adr/0010-bridged-chats-come-from-the-matrix-homeserver.md).

## Supported setup

- **An access token with full access to the account** you want searchable. The client-server API has no read-only token. Typically this is your personal account with a long-lived token, for example a MAS compatibility token. A token that expires fails runs until you replace it.
- **The rooms to index are joined and unencrypted.** Bridges therefore have to run with their own end-to-end encryption turned off. Encrypted rooms are skipped and counted in Activity. A room that turns on encryption loses its segments at the next run.
- **Double puppeting is optional.** Without it, your own messages sent from the phone reach Matrix through the bridge's ghost of your account and show up under its messenger name. That ghost also joins a direct chat's portal once you write from the phone, so the chat counts as `group`, and without a room name it is titled with its room ID. With double puppeting, your messages arrive as your account and render as `Me`, and direct chats stay `direct`.
- **Workers reach the homeserver directly**, inside the cluster rather than through the public ingress. Redirects are not followed.

ferret neither deploys nor configures bridges. How much history a bridge backfills into a portal is set in that bridge, not in ferret.

## Connection configuration

Create a connection with plugin `matrix`, a source root such as `chat/matrix`, and a normal schedule:

```json
{
  "homeserver_url": "http://homeserver.example.internal:8008",
  "access_token": "<access token of the account>",
  "expected_user_id": "@me:example.org",
  "allow_chats": [],
  "block_chats": []
}
```

`homeserver_url` is the client-server API root, without `/_matrix`. `access_token` is required, encrypted by ferret and write-only. Changing `homeserver_url` requires entering the token again; the other fields keep it.

`expected_user_id` is the account's full user ID. The homeserver's `/whoami` must return it before a run starts and again before every sweep, so a token for another account fails the run instead of sweeping the source.

`allow_chats` and `block_chats` hold **exact room IDs** (`!…`), as your Matrix client shows them in the room settings. Empty `allow_chats` includes every indexable room, and `block_chats` wins. A room ID the account has not joined fails the run rather than silently letting a room through. Bridge management rooms (the direct chat with a bridge bot) are not recognized automatically, so block them here.

## Rooms and documents

Indexed are the account's joined rooms that are neither encrypted nor spaces. Invites are ignored. A room the account leaves, or is removed from (for example when a bridge cleans up the portal of a deleted chat), loses its segments at the next run.

Rooms become segments like the other chat plugins' (see [WhatsApp](whatsapp.md#documents-and-privacy-boundaries)): Markdown with a bold sender line and UTC time per message, split at pauses of at least 24 hours or about 8,000 characters, one thread per room.

- **Source:** `<source root>/<network>`, where the network is the protocol ID from the room's `m.bridge` state (such as `chat/matrix/whatsapp` or `chat/matrix/signal`), and `<source root>/native` for rooms without a bridge, including rooms whose `m.bridge` was cleared. An `m.bridge` without a protocol ID usable as a source name fails the run. Restricting a search to one network is a source filter.
- **Title:** the room name, else the display name of the other member of a direct chat, else the room ID.
- **Kind:** `direct` when the room has exactly one joined member besides the account and the bridge bot, otherwise `group`.
- **Thread:** the room ID.
- **URL:** the matrix.to permalink of the segment's first message, so a hit opens the room at that message in your Matrix client.
- **Senders:** `Me` for the account, otherwise the member's current display name in the room, else their user ID.
- **Indexed:** text, emote and notice messages, and images, files, audio and video as one attachment line each (type, file name, MIME type, size), followed by the caption. Voice messages show as `voice note`. Binary media is never fetched.
- **Edits** show the latest content with an "(edited)" marker, at the original message's place. Only edits by the original's sender count, as in Matrix clients. A redacted edit no longer counts, so the message shows the edit before it again.
- **Replies** render as ordinary messages: the quoted fallback some clients put in front of a reply (`> <@user> …`) is dropped. Messages in Matrix threads appear inline, in timeline order.
- **Skipped:** reactions, read receipts, membership and other room state changes, calls, polls, locations and stickers.
- **Redacted messages disappear** from their segment at the next run. That includes disappearing messages a bridge redacts when they expire. This deliberately differs from the [Signal chat archive](signal.md#documents), which keeps disappearing messages: whatever leaves the homeserver leaves ferret too.
- **Metadata:** the room ID and kind, the network, the first message's event ID and the last message's date.

## Reconciliation and status

The first run is a full reconciliation: it reads every indexable room in full, puts the segments (unchanged ones come back `unchanged`, without re-embedding) and sweeps what no longer exists.

Later runs ask the homeserver's `/sync` which rooms changed since the previous successful run, and update only those. A room counts as changed when anything happened in it: a new or edited message, a redaction, a rename, a member's new display name, encryption turned on. Rooms the account left count too, and lose their segments. A run without changes costs one `/sync` request and the identity check. Changes that arrive while a run updates rooms are picked up by the same run or the next one.

A changed room is read from the start of its last segment. If everything since the previous run is new messages or things segments skip (such as reactions), the run only puts the last segment and any new ones: a new message in a chat that has run for years costs a few requests. Anything else, such as an edit, a redaction, a rename or a member's new display name, rebuilds the room: the whole room is read again and segments that no longer exist are removed. Chats with disappearing messages, whose bridges redact them when they expire, are mostly rebuilt.

A full reconciliation runs again after a failed run, when the connection's configuration changes, and when the homeserver rejects the saved sync token. Whether a homeserver rejects an unknown or outdated token is up to the homeserver: Synapse does, while tuwunel treats an unknown token as a sync from the start, so every room counts as changed.

Activity logs the rooms in total, the encrypted rooms skipped, the rooms rebuilt and the rooms appended to.

A successful run says nothing about whether a bridge still receives messages: the client-server API has no standard way to read bridge health. Watch the bridges with the cluster's own monitoring.
