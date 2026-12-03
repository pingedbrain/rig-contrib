#!/usr/bin/env bash
# Keyless example of rig-otel: the console example, which prints its marker line.
set -euo pipefail
# shellcheck source=ci/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
lib_start

step "rig-otel console"
expect_marker console "callee: Hello back from the other service." timeout 120 "$BIN/console"
ok "console"
