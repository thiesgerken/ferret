#!/usr/bin/env bash
# PostgreSQL with pg_search and pgvector for the dev stack and the Nix checks. Initializes the
# cluster on the first start, then runs it in the foreground on 127.0.0.1 only, without a unix
# socket (a worktree's socket path can exceed macOS's 103-character limit). Extra arguments go to
# postgres.
set -euo pipefail
data=$1
port=$2
shift 2

if [[ ! -f $data/PG_VERSION ]]; then
  initdb -D "$data" --no-locale --encoding=UTF8 --username=ferret --auth=trust >/dev/null
  # pg_search requires vector; template1 also supplies it to SQLx-created test databases.
  postgres --single -D "$data" template1 <<<'CREATE EXTENSION vector' >/dev/null
  postgres --single -D "$data" postgres <<<'CREATE DATABASE ferret' >/dev/null
fi
# The tests' `#[sqlx::test]` databases run in parallel, each with its own pools.
exec postgres -D "$data" -h 127.0.0.1 -p "$port" -k '' \
  -c shared_preload_libraries=pg_search -c max_connections=200 "$@"
