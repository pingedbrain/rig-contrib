#!/usr/bin/env bash
# Keyless example of rig-agentcore: the serve example answers /ping and /invocations.
set -euo pipefail
# shellcheck source=ci/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
lib_start

step "rig-agentcore serve (GET /ping, POST /invocations)"
PORT=3201 serve agentcore "$BIN/serve"
wait_for http://127.0.0.1:3201/ping
curl -fsS -m 10 http://127.0.0.1:3201/ping | grep -q '"Healthy"' || fail "ping is not Healthy"
curl -fsS -m 30 http://127.0.0.1:3201/invocations \
  -H 'content-type: application/json' -d '{"prompt":"Hi"}' | grep -q 'Scripted reply' \
  || fail "invocations reply"
stop
ok "serve answers /ping and /invocations"
