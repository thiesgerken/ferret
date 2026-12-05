# Connections

A connection configures one plugin for one origin and owns a source root. The server schedules runs; a separately running worker reads the origin and writes documents. HTTP ingesters do not need a connection.

## Create and configure

Sign in and open **Connections**, then create a connection. Choose a registered plugin, a human-readable name and icon, a source root, a cron schedule, and the plugin fields. The form comes from the worker's JSON Schema. If no worker has registered a plugin, the server cannot create a connection of that type.

Use a root such as `notes/work` or `mail/personal`: nonempty slash-separated segments, no leading/trailing/doubled slash or surrounding whitespace. Roots compare by whole segments: `notes` covers `notes/work`, not `notes-old`.

A user's connection roots cannot overlap. Creation also rejects documents already below the new root. Ordinary API keys cannot write inside a connection's root, or start a sweep above it. This prevents another writer's sweep from deleting plugin-owned documents. Users have separate namespaces.

Use the appropriate setup guide: [files](plugins/files.md), [git](plugins/git.md), [Gitea](plugins/gitea.md), [Home Assistant](plugins/homeassistant.md), [Paperless](plugins/paperless.md), [carapace](plugins/carapace.md), [IMAP](plugins/imap.md), [AFFiNE](plugins/affine.md), [Vikunja](plugins/vikunja.md), [Karakeep](plugins/karakeep.md), [Mealie](plugins/mealie.md), [Moneta](plugins/moneta.md), [Matrix](plugins/matrix.md). Examples there are plugin configuration objects, not entire connection requests. In the UI enter their fields individually. A source is not an origin credential or remote folder.

[WhatsApp archive](plugins/whatsapp.md) and [Signal chat archive](plugins/signal.md) connections use a separate read-only chat archive API. Their required `expected_store_id` configuration pins the authenticated archive identity before ingestion and survives disposable cursor resets. Explicitly editing that pin authorizes full reconciliation against a replacement archive and may remove previously indexed source content.

[Matrix](plugins/matrix.md) connections pin the account the same way: their required `expected_user_id` must match what the homeserver's `/whoami` returns for the access token, before a run starts and before every sweep, so a token of another account fails the run instead of sweeping the source.

## Schedule and run lifecycle

Schedules are five-field cron expressions evaluated in UTC, for example `0 * * * *` hourly or `*/15 * * * *` every fifteen minutes. Creation makes the first run due now. Changing the schedule computes the next slot from the current time. **Run now** makes an enabled connection due; a worker must still claim it.

When the creation form opens, the UI suggests an hourly schedule at the minute farthest from the nearest minute used by your other connections, including disabled ones. Distance wraps across the hour boundary. All matching minutes in lists, ranges and steps count, regardless of the schedule's hours or days. Ties choose the lowest minute; with no connections or every minute already occupied, the suggestion is `0 * * * *`. The **Hourly** preset restores that suggestion, but the cron field remains editable. Existing connections are not rescheduled, and the first run is still due immediately.

```mermaid
stateDiagram-v2
    [*] --> Due: create / schedule / Run now
    Due --> Running: worker claim
    Running --> Succeeded: finish with state and stats
    Running --> Failed: error or lease expiry
    Succeeded --> Due: next scheduled slot
    Failed --> Due: next scheduled slot or Run now
```

Only one live run of a connection is claimed at a time. Workers heartbeat their lease; an expired run fails and its run token stops authorizing writes. A successful finish saves the plugin cursor for the next run. A failed run may already have written documents: runs are not one transaction over the origin. After a failed or lost run, the next claim receives empty working state so the plugin fully reconciles potentially partial writes. The stored successful cursor remains unchanged until another run succeeds. Plugins commit a sweep only after a successful enumeration, preserving documents when enumeration fails.

## Activity and troubleshooting

**Connections** shows recent runs and allows **Run now**, edit, enable/disable and delete. **Activity** shows ingestion and plugin-run activity, logs, counts and errors, along with embedding progress. A completed run and completed embedding backfill are distinct milestones: keyword search can find newly indexed chunks before embeddings finish.

- Due with no run: check worker registration, shared worker secret and internal server reachability.
- Failed: read the run error and log before retrying. Check origin credentials, worker DNS/TLS, and the plugin's limitations.
- Succeeded but no hits: verify source/filter choices, exclusions and plugin selection rules; try keyword search while embeddings catch up.

## Credentials and changes

Secret fields are write-only. The server encrypts them separately from non-secret configuration and releases them to a worker only for a claimed run. Omitted secrets are preserved when changing only settings the plugin explicitly marks safe, such as indexing filters and browser links. The UI also omits blank secret inputs. Changing any protected setting requires re-entering every stored credential, even alongside safe changes: a hidden token must not follow a changed remote to an attacker-controlled origin. Unknown and unannotated fields are protected by default. Name, icon, schedule and enabled changes preserve credentials. Setting a credential to null removes it.

For IMAP, `url_template` and `exclude_folders` preserve the stored password; `server` (including port), `tls` and `username` require re-entry. Other plugins' guides list their safe settings. The worker must register its updated schema before the server recognizes new safe fields; no database migration or credential reset is needed.

The plugin and source root are not editable. To change ownership, create a different connection at a fresh root or deliberately delete the old connection and its indexed documents.

## Exclude, disable, delete

Excluding a connection-owned document or thread removes its indexed documents and remembers the exclusion on the connection, so later puts cannot restore them. Removing that exclusion resets the connection's cursor: its next run starts from scratch and can restore unchanged origin documents too. Wait for a running connection to finish before removing an exclusion. Documents written by API keys have no owning connection: the UI removes them but cannot remember an exclusion, so the ingester may write them again.

**Disable** prevents future claims but retains the connection, documents and history. It is not an immediate cancellation of a worker already processing a run. **Delete** requires typing the source root and deletes every indexed document below it, the connection and its runs. Deleting the connection ends its live token. Neither action changes the origin.

Implementation: [connections](../crates/ferret-server/src/connections.rs), [runs](../crates/ferret-server/src/runs.rs), [exclusions](../crates/ferret-server/src/exclusions.rs), [UI](../frontend/src/components/connections.tsx).
