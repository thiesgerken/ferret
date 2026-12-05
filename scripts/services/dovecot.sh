#!/usr/bin/env bash
# A throwaway IMAP server for the IMAP plugin's tests and for trying the plugin by hand: plain
# IMAP on 127.0.0.1 without TLS, any user name, password `pass`, mail kept in the data directory.
# Runs as the current user.
set -euo pipefail
data=$(mkdir -p "$1" && cd "$1" && pwd)
port=$2
# Dovecot's unix sockets, on a short path: below a worktree they exceed macOS's 103-character
# limit for socket paths. The port tells stacks apart.
run=${TMPDIR:-/tmp}/ferret-dovecot-$port
mkdir -p "$data/mail" "$data/state" "$run"
# macOS refuses any finite data limit, and Dovecot's "unlimited" exceeds macOS's RLIM_INFINITY
# (2^63 - 1), so default_vsz_limit is exactly that.

cat > "$data/dovecot.conf" <<EOF
dovecot_config_version = 2.4.1
dovecot_storage_version = 2.4.1
base_dir = $run
state_dir = $data/state
log_path = /dev/stderr
protocols = imap
listen = 127.0.0.1
ssl = no
auth_allow_cleartext = yes
default_internal_user = $(id -un)
default_internal_group = $(id -gn)
default_login_user = $(id -un)
first_valid_uid = $(id -u)
default_vsz_limit = 9223372036854775807B
mail_driver = maildir
mail_path = $data/mail/%{user}
passdb static {
  password = {PLAIN}pass
}
userdb static {
  fields {
    uid = $(id -u)
    gid = $(id -g)
    home = $data/mail/%{user}
  }
}
service anvil {
  chroot =
}
service imap-login {
  chroot =
  inet_listener imap {
    port = $port
  }
  inet_listener imaps {
    port = 0
  }
}
namespace inbox {
  inbox = yes
  separator = /
  # IMAP fixtures APPEND to standard folders without creating them first.
  mailbox Drafts {
    auto = subscribe
    special_use = \\Drafts
  }
  mailbox Junk {
    auto = subscribe
    special_use = \\Junk
  }
  mailbox Sent {
    auto = subscribe
    special_use = \\Sent
  }
  mailbox Trash {
    auto = subscribe
    special_use = \\Trash
  }
  # A trash folder under another name, which the plugin must skip by its special use.
  mailbox Papierkorb {
    special_use = \\Trash
  }
}
EOF
exec dovecot -F -c "$data/dovecot.conf"
