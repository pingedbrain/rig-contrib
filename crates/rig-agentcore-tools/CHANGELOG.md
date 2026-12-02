# Changelog

## Unreleased

- Fix: a `Browser::start` dropped while it connects now stops the session AWS started, so the session no longer bills until its timeout.
- Fix: the browser URL policy refuses the same address ranges as `rig-web`, including NAT64, 6to4, Teredo, documentation, benchmarking and `240.0.0.0/4`.
- Fix: a CDP reply that never came is a protocol error, not `StaleRef`. Only a missing node maps to `StaleRef`.
- Fix: a code interpreter call no longer waits forever. Starts, stops and sends are bounded by a new `aws_call_timeout` (30 seconds), and a run is bounded by a new `execution_timeout` (300 seconds), which fails with the new `Error::ExecutionTimeout`.

## 0.47.11 (2026-12-01)

- Add `Browser` and five browser tools (`browser_navigate`, `browser_snapshot`, `browser_click`, `browser_type`, `browser_back`) over AgentCore's cloud browser and Chrome DevTools Protocol, with a URL policy and accessibility snapshots with refs. A stop that AWS reports as already terminated now counts as stopped for Code Interpreter too.

Versions follow Rig's: rig-agentcore-tools 0.47.x works with Rig 0.47.

## 0.47.10 (2026-12-01)

- First release.
