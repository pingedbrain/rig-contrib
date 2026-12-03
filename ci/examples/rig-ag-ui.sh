#!/usr/bin/env bash
# Keyless example of rig-ag-ui: the echo server, one scripted run over SSE.
set -euo pipefail
# shellcheck source=ci/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
lib_start

step "rig-ag-ui ag_ui_echo_server (one scripted run)"
PORT=3401 serve ag_ui_echo "$BIN/ag_ui_echo_server"
for _ in $(seq 1 30); do
  grep -q "echo agent ready" "$WORK/ag_ui_echo.log" 2>/dev/null && break
  sleep 1
done
expect_marker ag_ui_echo_run "pong" curl -fsS -N -m 30 http://127.0.0.1:3401/ \
  -H 'content-type: application/json' -H 'accept: text/event-stream' \
  -d '{"threadId":"t1","runId":"r1","messages":[{"role":"user","content":"ping"}]}'
stop
ok "ag_ui_echo_server answers pong"
