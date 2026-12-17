# Changelog

Versions follow Rig's: rig-agentcore 0.47.x works with Rig 0.47.

## Unreleased

- Tests: a `/ws` run with `event_buffer` set stops at once when its client disconnects while the run waits on a full queue. No behaviour change.

## 0.47.14 (2026-12-03)

- Internal: split lib.rs into modules; no API or behaviour change.

## 0.47.13 (2026-12-03)

- Internal: the run span continues the caller's trace through rig-otel's shared helper, and the session header name comes from rig-otel. Nothing user-visible changes.
- Added: `AgentCoreApp::event_buffer(n)` opts a `/ws` run into a bounded event queue (`DEFAULT_EVENT_BUFFER`, 256 events). A client that reads slowly then makes the run wait, so memory stays bounded. Off by default, so 0.47.x behaves as before; the bounded queue is planned to become the default in 0.48 (#98).
- Added: `AgentCoreApp::send_timeout(d)` (`DEFAULT_SEND_TIMEOUT`, 60 s) stops a `/ws` run with a bounded queue whose client has not read an event for that long. It has no effect without `event_buffer`.
- Docs: an `/invocations` stream's events still queue in memory without a limit, so a stream that stops reading holds its events until the run ends or `max_run_duration` stops it. Its run is not paced by the client.

## 0.47.12 (2026-12-02)

- Fixed: a `/ws` run no longer loses streamed text deltas when the client sends a ping during the run.
- Docs: an `/invocations` stream that disconnects does not cancel its run, while `/ws` does. Changing it is tracked for 0.48 (#98).
- Docs: `record_content` on the app overrides the agent's setting, unlike `rig-ag-ui`. `record_content_from_agent()` lets the agent's setting apply when the app is unset.
- Docs: `max_request_bytes` also bounds a `/ws` message.
- Docs: the default for an unset app (whether it follows the agent's content setting) is open for 0.48 (#98).

## 0.47.11 (2026-12-01)

- Added: `AgentCoreApp::record_content_from_agent()`. When the app's `record_content` is unset, the agent's own `record_content_telemetry` applies to its spans. Off by default, so 0.47.x behaves as before. `record_content(true)` or `record_content(false)` still overrides. It becomes the default in 0.48; `record_content(false)` keeps the current behaviour then (see #98).

## 0.47.10 (2026-12-01)

- No changes; released with the other crates.

## 0.47.9 (2026-12-01)

- No changes; released with the other crates.

## 0.47.8 (2026-11-30)

- No changes; released with the other crates.

## 0.47.7 (2026-11-29)

- No changes; released with the other crates.

## 0.47.6 (2026-11-28)

- Example `serve`: `RIG_MODEL=opencode-go/<model>` (key in `OPENCODE_GO_API_KEY`) or `RIG_MODEL=<id>` (OpenRouter) picks a live model, as in the other examples; `OPENROUTER_MODEL` still works when `RIG_MODEL` is unset. Unset, it stays scripted.
- `/ws`: a WebSocket endpoint on the contract's path, beside `/invocations` and `/ping`. Each JSON text message takes the `/invocations` body; replies are frames with the same events, plus `session_id` and `message_type`. Text deltas are gathered per 10 ms, and frames stay under AgentCore's 64 KB limit; one run is in flight per connection.
- A `/ws` run stops when its client disconnects, and its turn is not saved. `/invocations` is unchanged.

## 0.47.5 (2026-11-28)

- Examples: `serve` exports traces over OTLP when `OTEL_EXPORTER_OTLP_ENDPOINT` is set, so its spans can be seen locally. Unset, it sets up no telemetry, as before. The example takes rig-otel's `otlp` feature as a dev-dependency; the library is unchanged.
- Docs: the step-6 observability steps in the README serve the app as `AgentCoreApp::new(agent).record_content(true)`, since the app's setting overrides the agent's. The body limit is 2 MiB (was "2 MB").

- Docs: `AgentCoreApp::record_content` always overrides the agent's `record_content_telemetry`, so the agent's setting is ignored when served through the app. To record prompt and answer content, call `.record_content(true)` on the app. This is planned to change in 0.48 (PR #42), so that an unset app setting keeps the agent's.

## 0.47.4 (2026-11-27)

- Fix: a failed summary or agent run no longer logs the provider's error text unless `record_content` is set. The log names the failure kind (`run_failed`, `empty_reply`, `store_error`) instead. The same applies to the conversation load and save warnings.
- Each summary attempt runs in an `agentcore.summarize` span under the invocation span, with the messages summarized and kept, the outcome (`summarized`, `skipped_changed`, `skipped_nothing_older` or `failed`) and the summarizer's token usage. Success logs an info event; failure keeps its warning. The prompt and summary are recorded only with `record_content`.
- `serve()` logs a `warn` when `PORT` is set but is not a port number, and serves on 8080 as
  before, so the app stays reachable. The warning names the value.
- Docs: content recording is documented the same way as in the other crates, and `AgentCoreApp::record_content` overrides the agent's own setting.
- README: "Verified on AWS" is rewritten to stand alone. It lists the verified deployment and gives the public steps (ARM64 image, ECR, execution role, runtime, invocation, Transaction Search) with the AWS CLI. The image is built from `deploy/Dockerfile`, which the crate does not publish.
- `AgentCoreApp::spawn_task(future)` runs background work on Tokio, and `AgentCoreApp::track_task()`
  returns a `BusyGuard` for work the app runs itself. While either is open, `/ping` answers
  `HealthyBusy`, so AgentCore Runtime keeps the session running. The status returns to `Healthy`
  when the work ends, including when its task is aborted.
- `/ping` adds `time_of_last_update` (Unix seconds), which moves only when the status changes, as
  AgentCore's HTTP contract asks. An idle app still answers `Healthy` with the same `status` field.
- README snippets are compile-checked as doctests, so the examples cannot rot.
- `AgentCoreApp::summarize_history(summarizer, keep_recent, trigger_messages)`: opt-in. Past
  `trigger_messages`, a session's older messages become one summary, its first message: a user
  message in rig-memory's compaction frame, made by `summarizer` (an agent without tools). The
  newest `keep_recent` stay verbatim, and a tool call is never split from its result. The
  summary is always sent first, even when `history_window` is narrower. `trigger_messages` is
  raised to `keep_recent + 1` when not larger. A failed summary (error, empty reply, or a store
  change under it) is logged and the history is kept; concurrent invocations may both summarize.
  Without a store, a session whose summaries keep failing keeps at least its newest
  `2 * trigger_messages` messages, or what the window keeps if that is more. Built on
  rig-memory's compaction helpers, as rig-memory has no summarizing window. In a session
  this option summarizes, a first message that opens with the frame text is taken as the summary.
- `AgentCoreApp::max_concurrent_tasks(n)`: opt-in cap on invocations running at once. Past
  it, an invocation gets 429 Too Many Requests before the agent runs. No cap by default.
- `AgentCoreApp::max_run_duration(d)`: opt-in limit on one invocation, summarizing included.
  Past it, the run is stopped and answers 504 Gateway Timeout (or an `{"error"}` event when
  streaming), and its turn is not added to the session. No limit by default.
- `AgentCoreApp::max_request_bytes(n)`, with `DEFAULT_MAX_REQUEST_BYTES` (2 MB): an
  `/invocations` body over the limit gets 413 Payload Too Large with the JSON error, where it
  got 400 before. The default keeps the limit already in place.

## 0.47.3 (2026-11-27)

- **Behavior change:** each session keeps only the newest messages that fit
  `history_window` (32,000 tokens by default). Older turns beyond that are no longer
  kept or sent to the model; before, a session grew and sent all of its history.
- `AgentCoreApp::history_window`, as in rig-a2a and rig-mcp-server.
- `AgentCoreApp::history_store`, as in rig-a2a and rig-mcp-server: keeps sessions in any
  rig-memory store (`DirStore` on disk, `rig-sqlite`, `rig-postgres`), so they survive a
  restart. The store keeps each session's whole conversation; `history_window` limits only
  what is sent. A session id that is not 1 to 128 ASCII letters, digits, `-` or `_` is
  hashed into its log name, so any AgentCore session id works. A save that loses a race
  retries up to 10 times; if it still fails, the answer is returned, the failure is logged,
  and that turn is not persisted.
- `rig_agentcore::rig_memory` re-exports rig-memory, so the API follows rig-memory 0.47.x.
- `examples/serve.rs`: serves the contract locally on `PORT` (default 8080), on a scripted
  model or on OpenRouter when `OPENROUTER_MODEL` and `OPENROUTER_API_KEY` are set.

## 0.47.2 (2026-11-26)

- docs.rs documents every feature, each item marked with the feature it needs.
- Links between the crates' READMEs point to crates.io, so they work there.

## 0.47.0 (2026-11-26)

First release.

- `AgentCoreApp`: AgentCore Runtime's HTTP contract for a Rig agent, `/invocations` in
  JSON or server-sent events and `/ping`; a conversation per runtime session; spans that
  continue the caller's trace and carry `session.id`; optional content recording for
  AgentCore Evaluations.
