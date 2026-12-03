#!/usr/bin/env bash
# Runs every keyless example once and fails if any step exits non-zero.
# No model is called: model keys and model ids are removed from the environment.
# Each crate's examples live in ci/examples/<crate>.sh; this runner builds the
# examples once, then runs those scripts in name order. Helpers are in ci/lib.sh.
# Usage: ci/examples.sh   (from anywhere; needs curl and timeout)
set -euo pipefail

cd "$(dirname "$0")/.."
source ci/lib.sh
scrub_env

step "build every example once"
timeout 900 cargo build --workspace --examples --all-features

for script in ci/examples/*.sh; do
  bash "$script"
done

step "all keyless examples passed"
