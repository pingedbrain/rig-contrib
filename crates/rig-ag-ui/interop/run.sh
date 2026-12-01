#!/usr/bin/env bash
# Interoperability check: the official AG-UI TypeScript client (HttpAgent,
# @ag-ui/client pinned in package-lock.json) against rig-ag-ui's keyless echo
# server. The client's built-in verifier checks every stream.
#
#   cargo build -p rig-ag-ui --examples
#   (cd interop && npm ci)
#   interop/run.sh
#
# NODE=/path/to/node overrides the node binary.
set -euo pipefail
cd "$(dirname "$0")/.."

BIN=${CARGO_TARGET_DIR:-../../target}/debug/examples
NODE=${NODE:-node}
TOKEN=interop-token
PORT=3400
URL=http://127.0.0.1:$PORT

if [[ ! -d interop/node_modules/@ag-ui/client ]]; then
  echo "run npm ci in interop/ first" >&2
  exit 1
fi

trap 'kill $(jobs -p) 2>/dev/null || true' EXIT
AG_UI_TOKEN=$TOKEN PORT=$PORT "$BIN/ag_ui_echo_server" &

for _ in $(seq 120); do
  # Any HTTP answer means the server is up; a GET is not a run, so 405 is expected.
  if [[ $(curl -s -o /dev/null -w '%{http_code}' "$URL/") != 000 ]]; then
    break
  fi
  sleep 0.5
done

"$NODE" interop/client.mjs "$URL" "$TOKEN"
