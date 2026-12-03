#!/usr/bin/env bash
# Helpers for ci/examples.sh and the per-crate scripts in ci/examples/.
# This file is sourced, not run. A per-crate script sources it and calls lib_start.
# Functions read and set globals (WORK, BIN, SERVER_PID, pids), so keep one script per process.

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
TARGET=${CARGO_TARGET_DIR:-target}

# Nothing may go live: drop model keys and model selectors from the environment.
scrub_env() {
  local line name
  while IFS= read -r line; do
    name=${line%%=*}
    case $name in
      *_API_KEY | *_KEY | RIG_MODEL | OPENROUTER_MODEL | MCP_TOKEN | A2A_TOKEN | AG_UI_TOKEN) unset "$name" ;;
    esac
  done < <(env)
}

# Per-script setup: run from the repo root, a scratch directory, and a trap that
# stops the servers the script started.
lib_start() {
  cd "$ROOT" || exit 1
  BIN="$TARGET/debug/examples"
  WORK=$(mktemp -d)
  pids=()
  trap lib_cleanup EXIT
}

lib_cleanup() {
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
  rm -rf "$WORK"
}

step() { printf '\n== %s\n' "$1"; }
ok() { printf 'ok: %s\n' "$1"; }
fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }

# Start a server in the background and remember its PID for cleanup.
serve() {
  local name=$1
  shift
  "$@" >"$WORK/$name.log" 2>&1 &
  pids+=("$!")
  SERVER_PID=$!
}

# Poll a URL until it answers, for at most 30 seconds.
wait_for() {
  local url=$1 _
  for _ in $(seq 1 30); do
    if curl -fsS -m 2 "$url" >/dev/null 2>&1; then return 0; fi
    sleep 1
  done
  cat "$WORK"/*.log >&2 || true
  fail "no answer from $url"
}

stop() {
  kill "$SERVER_PID" 2>/dev/null || true
  wait "$SERVER_PID" 2>/dev/null || true
}

# Run one command, keep stdout and stderr, and require a marker line the example
# prints when it does its work. On failure, print the captured output.
expect_marker() {
  local name=$1 marker=$2 out="$WORK/$1.out"
  shift 2
  if ! "$@" >"$out" 2>&1; then
    cat "$out" >&2
    fail "$name exited non-zero"
  fi
  if ! grep -qF -- "$marker" "$out"; then
    cat "$out" >&2
    fail "$name output lacks marker: $marker"
  fi
}

# Stdio servers: send initialize, the initialized notification and tools/list, then
# close stdin. The server must answer both requests and exit 0.
stdio_check() {
  local name=$1 expect=$2
  printf '%s\n' \
    '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"ci","version":"0"}}}' \
    '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
    '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' |
    timeout 30 "$BIN/$name" >"$WORK/$name.stdio" || fail "$name stdio exit"
  grep -q '"protocolVersion"' "$WORK/$name.stdio" || fail "$name initialize reply"
  grep -q "\"name\":\"$expect\"" "$WORK/$name.stdio" || fail "$name tools/list reply lacks $expect"
}
