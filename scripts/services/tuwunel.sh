#!/usr/bin/env bash
# A throwaway Matrix homeserver for the Matrix plugin's tests and for trying the plugin by hand:
# no federation and no outbound requests. Accounts register with the registration token
# `ferret-test`. Without a tuwunel binary (nixpkgs marks it broken on macOS) it runs the same
# settings in a container named after the dev stack's instance; rooms then live only in the
# container.
set -euo pipefail
data=$1
port=$2

# The first account would otherwise join an admin room, and display names would get a suffix,
# both visible to the plugin's tests. A `/sync` without news would otherwise wait at least 5 s,
# whatever timeout it asks for. Direct I/O is off because the Nix sandbox's build directory may
# be a tmpfs. The sandbox has no /etc/resolv.conf, which tuwunel refuses to start without unless
# it gets nameservers of its own; without federation it never asks them.
settings=(
  TUWUNEL_SERVER_NAME=example.org
  TUWUNEL_ALLOW_REGISTRATION=true
  TUWUNEL_REGISTRATION_TOKEN=ferret-test
  TUWUNEL_ALLOW_FEDERATION=false
  'TUWUNEL_TRUSTED_SERVERS=[]'
  'TUWUNEL_DNS_SERVERS=["127.0.0.1"]'
  TUWUNEL_CREATE_ADMIN_ROOM=false
  TUWUNEL_NEW_USER_DISPLAYNAME_SUFFIX=
  TUWUNEL_CLIENT_SYNC_TIMEOUT_MIN=0
  TUWUNEL_LOG_COLORS=false
  TUWUNEL_ROCKSDB_DIRECT_IO=false
)

if command -v tuwunel >/dev/null; then
  exec env "${settings[@]}" TUWUNEL_DATABASE_PATH="$data" TUWUNEL_ADDRESS=127.0.0.1 \
    TUWUNEL_PORT="$port" tuwunel
fi
container="${FERRET_DEV_INSTANCE:?run the dev stack inside the dev shell (nix develop)}-tuwunel"
docker rm -f "$container" >/dev/null 2>&1 || true
exec docker run --rm --name "$container" -p "127.0.0.1:$port:8008" \
  "${settings[@]/#/--env=}" --env=TUWUNEL_DATABASE_PATH=/tmp/tuwunel \
  --env=TUWUNEL_ADDRESS=0.0.0.0 --env=TUWUNEL_PORT=8008 \
  ghcr.io/matrix-construct/tuwunel:v2.1.0@sha256:d63ce59869f341c09ee89e3a4e355147b18488f9293cc78bc9ab14ff2036f2b5
