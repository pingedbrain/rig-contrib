# Changelog

Versions follow Rig's: rig-a2a 0.47.x works with Rig 0.47.

## 0.47.14 (2026-12-03)

- Internal: run split into steps; no API or behaviour change.

## 0.47.13 (2026-12-03)

- Internal: the task span continues the caller's trace through rig-otel's shared helper. Nothing user-visible changes.

## 0.47.12 (2026-12-02)

- `RemoteAgentBuilder` `Debug` output shows `<redacted>` in place of the bearer token.
- The server accepts the `Bearer` scheme in any letter case, as RFC 9110 says. Calls that the server refused for a differently cased scheme now pass.
- The v0.3 `historyLength` is dropped when it does not fit in `i32`, instead of wrapping.

## 0.47.11 (2026-12-01)

- `A2aServer::allow_any_host()` makes the current behaviour explicit (every `Host` is answered, no warning) and keeps working after 0.48. A server with neither `allowed_hosts` nor `allow_any_host` logs one warning, the first time it gets a request for a non-loopback host, ahead of the 0.48 default that refuses other hosts. The docs of `RemoteError`, `FileContent` and `ReplyEvent` say they become `#[non_exhaustive]` in 0.48.

## 0.47.10 (2026-12-01)

- No changes; released with the other crates.

## 0.47.9 (2026-12-01)

- No changes; released with the other crates.

## 0.47.8 (2026-11-30)

- The `a2a_serve` example reads `RIG_MODEL` (or `OPENROUTER_MODEL`) like `remote_tool`, including `opencode-go/<model>`. OpenAI with `OPENAI_API_KEY` stays the fallback when neither is set.
- Internal: the activated-extensions filter for HTTP requests and for the executor is one helper. No change in behavior.
- Docs: the first `serve` example calls `rig_a2a::axum::serve`, so it needs no separate `axum` dependency. The extended agent card section says that a `required` extension must be activated to read it, with `-32008` otherwise.

## 0.47.7 (2026-11-29)

- Added `rig_a2a::activated_extensions()`, which a tool or hook reads during an agent run to get the declared extension URIs its request activated (v1.0 `A2A-Extensions` or v0.3 `X-A2A-Extensions`, streaming or not). The list is sorted and holds only URIs declared with `A2aServer::extension`. It is empty when none was activated, and outside a run. A tool that runs its work on a spawned task sees an empty list there, so it reads the list first. Nothing changes for code that does not call it.
- `A2aServer::extension` and `RemoteAgentBuilder::extension` ignore a URI that is already added. The card lists it once, and the client sends it once. The first declaration is kept.
- Note for 0.47.6: since that release, a request refused by the bearer guard (401) or the `allowed_hosts` check (403) does not echo activated extensions in the `A2A-Extensions` response header (#80). Its changelog did not say so.

## 0.47.6 (2026-11-28)

- Added `A2aServer::extension(extension)`, which declares an A2A extension in the card's `capabilities.extensions`. The SDK refuses a request that does not activate a `required` extension, and the server echoes the activated extensions it declares in the `A2A-Extensions` response header. Unset, the card omits `extensions`.
- Added `A2aServer::extended_card(card)`, the authenticated extended agent card. It is served only to callers with the bearer token, over `GetExtendedAgentCard` and `/rest/extendedAgentCard`, and the public card then advertises `capabilities.extendedAgentCard`. Without a `bearer_token` it stays off, with an error logged. Unset, nothing changes.
- The v0.3 surface honors the v0.3 `X-A2A-Extensions` header: a `required` extension admits a v0.3 call that sends it, the v0.3 card lists `capabilities.extensions`, and activated extensions are echoed in `X-A2A-Extensions`. v0.3 calls that do not send the header are still refused by a `required` extension.
- Added `RemoteAgentBuilder::extension(uri)`, repeatable. `RemoteAgent` now sends the activation header on every call (`A2A-Extensions` for v1.0 agents, `X-A2A-Extensions` for v0.3), so it can reach an agent that marks an extension `required`. Without it, a call is refused as before.
- The `A2A-Extensions` response header is no longer set on a 401 from the bearer guard. It is set only on responses the handler produced, as the docs say.
- A v0.3 `RemoteAgent::stream` call refused with a JSON-RPC error (for example a missing `required` extension) returns that error. Before, it ended with "the stream ended before the agent answered".
- Docs: the README says that `GetExtendedAgentCard` needs every `required` extension activated, like other calls. It is not exempt.
- Push notification configs are refused when the `id` is over 256 bytes or the `token` is over 4096 bytes. Before, a client could store any length. The caps are in the README's push section.

## 0.47.5 (2026-11-28)

- Added `A2aServer::allowed_hosts`, an opt-in check on the `Host` header. A request, card included, whose host is not listed gets HTTP 403 before any agent work, which guards a local server without a bearer token against DNS rebinding. Unset, nothing changes.
- Docs: the README and the rustdoc of `RemoteAgent::connect` and `RemoteAgent::stream` name the client caps: agent card 1 MiB, v0.3 `message/send` reply 16 MiB, and one v0.3 SSE event 16 MiB before its blank line. The image limit is 5 MiB (was "5 MB").

## 0.47.4 (2026-11-27)

- Client limits on what a remote agent sends. The agent card is read up to 1 MiB and refused beyond that; a v0.3 `message/send` reply is capped at 16 MiB. A v0.3 event stream is split into events in one pass, and an event longer than 16 MiB ends the stream with an error instead of growing the buffer. A v0.3 error code outside the `i32` range becomes -32603 instead of wrapping.
- Logs no longer print the Rig error text. A failed run, a failed conversation load or save, and a failed typed run log a short `kind` and a fixed reason, never the error text, because the text can carry provider output or prompt content. No public API or behavior changed.
- Added push notifications, off by default. `A2aServer::push_notifications(true)` turns them on and the card declares `pushNotifications: true`; `push_config_store(store)` also turns them on; `push_allowed_hosts(hosts)` only limits them. Webhook URLs must be `https` and, if an allowlist is set, on it; the SDK refuses private, loopback and link-local targets, including through DNS and redirects. `allow_unguarded_push_urls()` (local tests only) drops the https and address checks. Push needs a `bearer_token`, or it stays off with an error logged. Caps: 10 configs per task, 10,000 saved per server since start; configs of tasks purged by `terminal_task_limit` are dropped when the total is reached. With push off, a config set is refused with `PushNotificationNotSupported`, as before.
- Added a test that a second client resubscribes to a running task (`tasks/resubscribe`); it passes with no code change.
- rig-a2a now depends on `async-trait` directly (it was optional under `otel`).
- Docs: doc alias `max_sessions` on `A2aServer::max_contexts` and `A2aExecutor::max_contexts`. The root README has a table of the settings across the crates. No names or behavior changed.
- Examples `a2a_serve` and `a2a_echo_server` print one line on failure (`error: could not listen on
  localhost:3000: ...`, or the `PORT` value that is not a number) instead of Rust's `Debug` output.
- Docs: the front page and README show calling a remote agent directly (`RemoteAgent::send`) and as a tool, and where content recording is set.
- Agents that hit their turn limit now say how to raise it: the failed task names `AgentBuilder::default_max_turns(n)`. Error variants and statuses are unchanged.
- Example `serve` is renamed `a2a_serve`: it clashed with the `serve` example of rig-agentcore. Run it with `cargo run --example a2a_serve`.
- Example `remote_tool` runs without a key: with neither `RIG_MODEL` nor `OPENROUTER_MODEL` set, both agents use scripted models and the run checks that the remote agent was called.
- README snippets are compile-checked as doctests; the `DirStore` example uses `DirStore::open`.
- Added `A2aServer::terminal_task_limit(n)`: the default in-memory task store keeps at most `n`
  finished tasks and purges the oldest first. A purged task answers `GetTask` with
  `TaskNotFound`; running tasks are never purged. A purged task can return if a late update
  reaches it. The default stays unlimited, so existing
  servers behave as before.

## 0.47.3 (2026-11-27)

- Example `remote_tool`: a local Rig agent calls an in-process A2A agent as a tool. Models:
  OpenRouter, or OpenCode Go with `RIG_MODEL=opencode-go/<model>`.
- README: the call example sets `default_max_turns`. Rig's default of one turn failed the
  first remote tool call.

## 0.47.2 (2026-11-26)

- docs.rs documents every feature, each item marked with the feature it needs.
- Same version as the other crates again.

## 0.47.1 (2026-11-26)

- Update the official A2A Rust SDK to a2a-server-lf 0.6 and a2a-client-lf 0.3 (a2a-pb
  0.4). The re-exported `a2a_server` and `a2a_client` are those versions. The SDK's
  previous protobuf crate wrote into its own sources while building, which failed on
  docs.rs, so 0.47.0 has no documentation there.

## 0.47.0 (2026-11-26)

First release.

- Serve a Rig agent over A2A v1.0 (JSON-RPC, HTTP+JSON, SSE streaming, task get, list
  and cancel) and v0.3 (JSON-RPC under `/v03`, for Strands Agents 1.x and other v0.3
  peers), on the official A2A Rust SDK. Server adapted from 0xPlaygrounds/rig#2820.
- `A2aServer::typed::<T>()`: answer with JSON data and declare its schema in the card.
- A failed task says why in terms the caller can act on (rate limited, credentials
  rejected, provider unavailable, out of turns), without the provider's error text.
  The model's images become file parts.
- Conversations in memory or in any rig-memory store, windowed by token budget.
- Limits: concurrent tasks, run duration, request size; bearer token auth.
- `RemoteAgent`: call any A2A agent, v1.0 or v0.3, streaming with an idle timeout;
  replies keep text, data and files; as a Rig tool, the model gets a JSON summary
  plus any image.
- `a2a.task` tracing spans parenting Rig's own spans; `a2a.call` spans around calls.
- Feature `otel`: calls carry W3C trace context and the remote task continues the
  trace, with `session.id` from AgentCore's session header or the A2A context.
- Keyless interop suite against Strands Agents 1.66 (both streaming modes) and the
  official A2A Python SDK 1.x, in CI.
