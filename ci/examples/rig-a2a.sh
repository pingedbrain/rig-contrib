#!/usr/bin/env bash
# Keyless examples of rig-a2a: an in-process A2A server with scripted models, and the echo server.
set -euo pipefail
# shellcheck source=ci/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
lib_start

step "rig-a2a remote_tool (in-process A2A server, scripted models)"
expect_marker remote_tool "According to the Harbor Library desk" timeout 120 "$BIN/remote_tool"
ok "remote_tool"

step "rig-a2a a2a_echo_server + call"
PORT=3300 serve a2a_echo "$BIN/a2a_echo_server"
wait_for http://127.0.0.1:3300/.well-known/agent-card.json
expect_marker call "pong" timeout 60 "$BIN/call" http://127.0.0.1:3300 "Hi" --expect pong
stop
ok "a2a_echo_server answers pong"
