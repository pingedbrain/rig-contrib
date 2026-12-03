# Architecture

## The crates

Nine crates live in `crates/`. Most depend on Rig 0.47 (rig-core, and rig-agent or rig-memory where needed). rig-otel uses Rig only in its tests.

Runtime edges between workspace crates. Dev-dependencies are left out.

| Crate | Depends on in the workspace |
|---|---|
| rig-a2a, rig-mcp-server, rig-ag-ui | rig-otel, behind the `otel` feature |
| rig-agentcore | rig-otel, always |
| rig-evals | rig-multiagent, behind the `multiagent` feature |
| rig-otel, rig-multiagent, rig-web, rig-agentcore-tools | nothing |

- Serving crates (rig-a2a, rig-mcp-server, rig-ag-ui, rig-agentcore) put a Rig `Agent` behind a protocol.
- rig-multiagent runs swarms and graphs of agents. rig-evals scores agents.
- Tool crates (rig-web, rig-agentcore-tools) give agents tools.
- rig-otel holds the telemetry setup that the serving crates use.

Each crate follows Rig's lints and conventions. There is no shared runtime crate yet (see Planned).

## Layers in a serving crate

1. Wire types: the protocol's JSON shapes. Prefer the official SDK's types (`a2a-lf` in rig-a2a, `rmcp` in rig-mcp-server). Write your own (rig-ag-ui `wire.rs`) only when there is no SDK.
2. Transport: the axum router, with the Host, bearer, body-size and concurrency checks. `into_router()` returns a router you can nest (rig-a2a, rig-ag-ui, rig-mcp-server).
3. Rig glue: turns a request into a Rig prompt with history, streams the answer, and maps failures to protocol errors.

Keep the layers in separate modules, so a protocol change touches layer 1 and the mapping in layer 3.

## Conventions

| Topic | Rule |
|---|---|
| Builders | `Type::new(agent)` plus `#[must_use]` setters, then `into_router()` or a run method. |
| Limits | Each default is a `pub const DEFAULT_*`; the README's settings table lists them. Use the protocol's name for a limit, with `#[doc(alias)]` to the shared name (`max_sessions`, `max_concurrent_tasks`). |
| Security | The bearer token is optional (`bearer_token`). Request bodies are capped: `RequestBodyLimitLayer` in rig-a2a and rig-ag-ui, `max_request_bytes` in rig-mcp-server. The bearer check in rig-ag-ui compares the token in constant time, with a case-insensitive scheme. Host checks: rig-mcp-server accepts `localhost` by default. rig-a2a and rig-ag-ui check `Host` only when `allowed_hosts` is set. |
| Errors in Rust | Public error enums are `#[non_exhaustive]`, named `<Domain>Error`, and built with thiserror. Foreign errors are kept as `source`. Some older enums do not follow this yet. |
| Tool errors | Map each error to a `ToolErrorKind` (rig-web `src/error.rs`). Keep AWS and HTTP details in `source`, not in the text the model sees. |
| Telemetry | With the `otel` feature, a request continues the caller's W3C trace (rig-a2a `src/otel.rs`). `rig_otel::set_session` sets `session.id`. rig-agentcore records content only when `record_content` is true (default false). |
| Secrets | A type that holds a token or a key writes its own `Debug`, which prints `<redacted>` (see rig-web `src/search.rs`). |
| SSRF | URL checks use one list of blocked ranges: `blocked_range` in rig-web `src/guard.rs`. |
| Re-exports | Re-export `axum` or `rig_memory` when their types are in your public API, as rig-a2a does. |
| Lints | Rig's Clippy lints live in the workspace `Cargo.toml`. Each crate sets `[lints] workspace = true`. |

## Where things are

- `Cargo.toml`: workspace version, Clippy lints. Each crate declares its own dependencies.
- `ci/examples.sh`: the runner. It builds the examples, then runs each `ci/examples/<crate>.sh`; `ci/lib.sh` holds the shared helpers and the environment scrubbing.
- `crates/rig-a2a/interop/`, `crates/rig-mcp-server/interop/`, `crates/rig-ag-ui/interop/`: checks against the official SDKs.
- `deny.toml`: advisories and licenses. The MPL-2.0 exceptions are pinned to exact versions.
- `.github/workflows/ci.yml`: the jobs listed in CONTRIBUTING.md.
- #98: breaking changes planned for 0.48, and their 0.47.x steps.

## Planned

None of this exists yet. Do not rely on it.

- `rig-contrib-testkit`: an unpublished dev-dependency with shared guard tests and mock-model helpers.
- `[workspace.dependencies]`: shared dependency versions. Today each crate declares its own.
- A loopback Host default for every HTTP server. Today only rig-mcp-server has one. rig-ag-ui's default is in #98, section "Also planned for 0.48", and rig-a2a is in the same list.
- Shared AgentCore session header and trace continuation. The same code is in rig-a2a (`src/otel.rs`), rig-ag-ui (`src/otel.rs`), rig-mcp-server (`src/otel.rs`) and rig-agentcore (`SESSION_HEADER`). It should move into rig-otel.
- The constant-time, case-insensitive bearer check in rig-a2a and rig-mcp-server (Wave 1: PR #106 and the rig-mcp-server PR). Today rig-a2a compares the exact string `Bearer <token>`.
- An automated release: a release script and a tag-triggered publish. Today the maintainer runs the steps by hand.
- Labels for rig-ag-ui, rig-web and rig-agentcore-tools, and the `breaking` label and `0.48` milestone.
- Breaking changes for 0.48: see #98.
