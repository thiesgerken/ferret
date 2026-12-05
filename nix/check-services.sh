# This is sourced by stdenv; its optional hook variables require stdenv's shell options.
# The services are the dev stack's (scripts/services), on ports of their own.

check_state=$(mktemp -d)
export PGHOST=127.0.0.1
export PGPORT=55432
export PGUSER=ferret
export PGDATABASE=ferret
export DATABASE_URL="postgres://ferret@127.0.0.1:$PGPORT/ferret"
export FERRET_TEST_IMAP=127.0.0.1:53143
export FERRET_TEST_MATRIX=http://127.0.0.1:58008

stop_check_services() {
  for pid in ${postgres_pid:-} ${dovecot_pid:-} ${tuwunel_pid:-}; do
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  done
  rm -rf "$check_state"
}
# Preserve stdenv's EXIT handler while stopping services on either build outcome.
exitHooks+=(stop_check_services)
failureHooks+=(stop_check_services)

port_open() {
  (echo >"/dev/tcp/127.0.0.1/$1") 2>/dev/null
}
await() { # name, pid, probe command...
  for attempt in $(seq 1 300); do
    if "${@:3}" >/dev/null 2>&1; then
      return
    fi
    kill -0 "$2"
    sleep 0.1
  done
  echo "$1 did not become ready" >&2
  exit 1
}

# Keep the sandbox's private /dev/shm mount empty for the mounted-files regression.
# Its statement log would bury the test output.
bash "$checkServices/postgres.sh" "$check_state/postgres" "$PGPORT" \
  -c dynamic_shared_memory_type=mmap 2>"$check_state/postgres.log" &
postgres_pid=$!
bash "$checkServices/dovecot.sh" "$check_state/dovecot" 53143 &
dovecot_pid=$!
bash "$checkServices/tuwunel.sh" "$check_state/tuwunel" 58008 &
tuwunel_pid=$!
await PostgreSQL "$postgres_pid" pg_isready
await Dovecot "$dovecot_pid" port_open 53143
await tuwunel "$tuwunel_pid" port_open 58008
