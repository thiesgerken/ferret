#!/usr/bin/env bash
# PostgreSQL with pg_search and pgvector for the dev stack and the Nix checks, user `ferret`
# without password, database `ferret`, on 127.0.0.1 only. Runs in the foreground; extra arguments
# go to postgres.
set -euo pipefail
data=$1
port=$2
shift 2
# The tests' `#[sqlx::test]` databases run in parallel, each with its own pools.
settings=(-c max_connections=200 "$@")

# ponytail: nix has no pg_search for macOS, so there ParadeDB's image runs it, with the cluster in
# a volume named after the dev stack's instance. Should the container get in the way, a
# fixed-output derivation of ParadeDB's macOS package (its library links only system libraries)
# would make it native.
if [[ $(uname) == Darwin ]]; then
  container="${FERRET_DEV_INSTANCE:?run the dev stack inside the dev shell (nix develop)}-postgres"
  docker rm -f "$container" >/dev/null 2>&1 || true
  exec docker run --rm --name "$container" -p "127.0.0.1:$port:5432" \
    --volume "$container:/var/lib/postgresql" \
    --env=POSTGRES_USER=ferret --env=POSTGRES_DB=ferret --env=POSTGRES_HOST_AUTH_METHOD=trust \
    paradedb/paradedb:v0.26.6-pg18@sha256:4df3bcf9f19b32821446967f7874d1a40bee8b9550184cc0d70e93f51ee8af36 \
    postgres "${settings[@]}"
fi

if [[ ! -f $data/PG_VERSION ]]; then
  initdb -D "$data" --no-locale --encoding=UTF8 --username=ferret --auth=trust >/dev/null
  # pg_search requires vector; template1 also supplies it to SQLx-created test databases.
  postgres --single -D "$data" template1 <<<'CREATE EXTENSION vector' >/dev/null
  postgres --single -D "$data" postgres <<<'CREATE DATABASE ferret' >/dev/null
fi
# No unix socket: a worktree's socket path can exceed the 103-character limit some systems have.
exec postgres -D "$data" -h 127.0.0.1 -p "$port" -k '' \
  -c shared_preload_libraries=pg_search "${settings[@]}"
