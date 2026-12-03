#!/usr/bin/env bash
# Keyless example of rig-multiagent: a swarm graph with two branches joined in a report.
set -euo pipefail
# shellcheck source=ci/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
lib_start

step "rig-multiagent swarm_graph"
expect_marker swarm_graph "join check: the report got both branches" timeout 120 "$BIN/swarm_graph"
ok "swarm_graph"
