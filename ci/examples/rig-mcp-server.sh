#!/usr/bin/env bash
# Keyless examples of rig-mcp-server: the echo server over Streamable HTTP, then over stdio.
set -euo pipefail
# shellcheck source=ci/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
lib_start

step "rig-mcp-server mcp_echo_server http (initialize over Streamable HTTP)"
env -u MCP_TOKEN PORT=3400 "$BIN/mcp_echo_server" http >"$WORK/mcp_http.log" 2>&1 &
SERVER_PID=$!
pids+=("$SERVER_PID")
init='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"ci","version":"0"}}}'
for _ in $(seq 1 30); do
  curl -fsS -m 2 -X POST http://127.0.0.1:3400/mcp \
    -H 'content-type: application/json' -H 'accept: application/json, text/event-stream' \
    -d "$init" >"$WORK/mcp_init.out" 2>/dev/null && break
  sleep 1
done
grep -q '"protocolVersion"' "$WORK/mcp_init.out" || fail "mcp_echo_server http initialize"
stop
ok "mcp_echo_server http initialize"

step "rig-mcp-server typed_tool (stdio)"
stdio_check typed_tool convert_temperature
ok "typed_tool stdio initialize and tools/list"

step "rig-mcp-server mcp_echo_server (stdio)"
stdio_check mcp_echo_server echo
ok "mcp_echo_server stdio initialize and tools/list"
