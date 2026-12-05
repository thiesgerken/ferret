# This is sourced by stdenv; its optional hook variables require stdenv's shell options.

check_state=$(mktemp -d)
export PGHOST="$check_state/socket"
export PGPORT=55432
export PGUSER=ferret
export PGDATABASE=ferret
export DATABASE_URL="postgres://ferret@127.0.0.1:$PGPORT/ferret"
export FERRET_TEST_IMAP=127.0.0.1:53143
export FERRET_TEST_MATRIX=http://127.0.0.1:58008
mkdir -p "$PGHOST" "$check_state/mail" "$check_state/run"

stop_check_services() {
  for pid in ${dovecot_pid:-} ${tuwunel_pid:-}; do
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  done
  pg_ctl -D "$check_state/postgres" -m immediate -w stop >/dev/null 2>&1 || true
  rm -rf "$check_state"
}
# Preserve stdenv's EXIT handler while stopping services on either build outcome.
exitHooks+=(stop_check_services)
failureHooks+=(stop_check_services)

initdb -D "$check_state/postgres" --no-locale --encoding=UTF8 --username=ferret --auth=trust
# Keep the sandbox's private /dev/shm mount empty for the mounted-files regression.
pg_ctl -D "$check_state/postgres" -l "$check_state/postgres.log" -w start \
  -o "-k $PGHOST -h 127.0.0.1 -p $PGPORT -c shared_preload_libraries=pg_search -c max_connections=200 -c dynamic_shared_memory_type=mmap"
# pg_search requires vector; template1 also supplies it to SQLx-created test databases.
psql --dbname=template1 --set ON_ERROR_STOP=1 --command='CREATE EXTENSION vector'
createdb ferret

cat > "$check_state/dovecot.conf" <<EOF
dovecot_config_version = 2.4.1
dovecot_storage_version = 2.4.1
base_dir = $check_state/run
state_dir = $check_state/run
log_path = /dev/stderr
protocols = imap
listen = 127.0.0.1
ssl = no
auth_allow_cleartext = yes
default_internal_user = $(id -un)
default_internal_group = $(id -gn)
default_login_user = $(id -un)
first_valid_uid = $(id -u)
mail_driver = maildir
mail_path = $check_state/mail/%{user}
passdb static {
  password = {PLAIN}pass
}
userdb static {
  fields {
    uid = $(id -u)
    gid = $(id -g)
    home = $check_state/mail/%{user}
  }
}
service anvil {
  chroot =
}
service imap-login {
  chroot =
  inet_listener imap {
    port = 53143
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
  mailbox Papierkorb {
    special_use = \\Trash
  }
}
EOF
dovecot -F -c "$check_state/dovecot.conf" &
dovecot_pid=$!
for attempt in $(seq 1 100); do
  if (echo >/dev/tcp/127.0.0.1/53143) 2>/dev/null; then
    break
  fi
  kill -0 "$dovecot_pid"
  if [[ $attempt == 100 ]]; then
    echo 'Dovecot did not become ready' >&2
    exit 1
  fi
  sleep 0.1
done

# The same homeserver settings as the development Compose's tuwunel, without federation or any
# outbound request. Direct I/O is off because the sandbox's build directory may be a tmpfs. The
# sandbox has no /etc/resolv.conf, which tuwunel refuses to start without unless it gets
# nameservers of its own; without federation it never asks them.
TUWUNEL_SERVER_NAME=example.org \
  TUWUNEL_DATABASE_PATH="$check_state/tuwunel" \
  TUWUNEL_ADDRESS=127.0.0.1 \
  TUWUNEL_PORT=58008 \
  TUWUNEL_ALLOW_REGISTRATION=true \
  TUWUNEL_REGISTRATION_TOKEN=ferret-test \
  TUWUNEL_ALLOW_FEDERATION=false \
  TUWUNEL_TRUSTED_SERVERS='[]' \
  TUWUNEL_DNS_SERVERS='["127.0.0.1"]' \
  TUWUNEL_CREATE_ADMIN_ROOM=false \
  TUWUNEL_NEW_USER_DISPLAYNAME_SUFFIX= \
  TUWUNEL_CLIENT_SYNC_TIMEOUT_MIN=0 \
  TUWUNEL_LOG_COLORS=false \
  TUWUNEL_ROCKSDB_DIRECT_IO=false \
  tuwunel &
tuwunel_pid=$!
for attempt in $(seq 1 300); do
  if (echo >/dev/tcp/127.0.0.1/58008) 2>/dev/null; then
    break
  fi
  kill -0 "$tuwunel_pid"
  if [[ $attempt == 300 ]]; then
    echo 'tuwunel did not become ready' >&2
    exit 1
  fi
  sleep 0.1
done
