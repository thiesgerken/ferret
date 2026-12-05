# Bridged chats come from the Matrix homeserver

A `matrix` plugin indexes the rooms of one Matrix account over the client-server API, and the
homeserver is their origin: ferret keeps no chat archive of its own for them. With mautrix bridges
the homeserver already holds what [ADR 0009](0009-ferret-owns-the-signal-chat-archive.md) had to
build for Signal: a durable store of every message, filled by an always-on linked device, with
edits and deletions as events. The bridges also bring what the own chat archives lack: Signal
history from the transfer at link time instead of a Desktop export, group chats, further networks
(Telegram and others) by deploying a bridge rather than writing a plugin, and the backups the
homeserver's database already has. Matrix even gives segments a real deep link. The price is that
the content leaves ferret's control: rooms with end-to-end encryption are not indexed, so the
bridges must run without it; whatever a bridge or the homeserver removes, such as an expired
disappearing message, leaves ferret too; and how much history arrives is the bridge's
configuration, not ferret's. The `signal` and `whatsapp` plugins and their chat archives stay for
now, and ADR 0009 with them. See [the design](../conception/matrix.md).
