#!/usr/bin/env bash
# Keyless example of rig-evals: the evals run writes a JUnit report.
set -euo pipefail
# shellcheck source=ci/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
lib_start

step "rig-evals evals"
expect_marker evals "JUnit written to" timeout 300 "$BIN/evals"
ok "evals"
