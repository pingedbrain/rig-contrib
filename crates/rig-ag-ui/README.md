# rig-ag-ui

[AG-UI protocol](https://docs.ag-ui.com) v1.0 for [Rig](https://github.com/0xPlaygrounds/rig)
agents. CopilotKit and any other AG-UI client can drive a Rig agent over HTTP and
server-sent events:

- **Serve** an agent: `AgUiServer::new(agent).into_router()` gives an Axum router. One
  `POST` is one run. The run streams text, backend tool calls and their results,
  reasoning (when enabled), and a final `RUN_FINISHED` or `RUN_ERROR`.
- **Frontend tools** work without server state: `AgUiServer::from_factory(build)` builds
  the agent for each run with the client's tools. A call to a frontend tool ends the run
  with that call pending, and the client's next run carries its answer. Backend calls
  made in the same model turn are answered in the same run.
- **Conversations** live with the client, as AG-UI defines them. Each run carries the
  whole history, so the server keeps none.

```rust
use rig_ag_ui::AgUiServer;
use rig_agent::AgentBuilder;
use rig_core::providers::openai::{self, OpenAI};

/// Serve one agent over AG-UI at http://localhost:3000.
async fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let model = OpenAI::from_env()?.completion(openai::GPT_5_4_MINI);
    let agent = AgentBuilder::new(model).name("helper").build();
    let app = AgUiServer::new(agent).into_router();
    let listener = tokio::net::TcpListener::bind("localhost:3000").await?;
    rig_ag_ui::axum::serve(listener, app).await?;
    Ok(())
}
```

`examples/ag_ui_serve.rs` runs this with a model from the environment, with a backend
tool and frontend tools. Targets Rig 0.47. Native only (no wasm).

## Frontend tools

Tools that run in the browser are the client's `tools`. The agent cannot take tools per
run, so the server builds the agent per run with a factory. The factory receives the
client's tools and must attach them, and it must not panic:

```rust,no_run
use rig_ag_ui::{AgUiServer, DynamicTool};
use rig_agent::{Agent, AgentBuilder};
use rig_core::DynModel;
use rig_core::operation::Completion;

/// Builds the agent for one run. `model` is cloned from the handle the server owns.
fn build(model: DynModel<Completion>, frontend: Vec<DynamicTool>) -> Agent {
    AgentBuilder::new(model)
        .name("helper")
        .dynamic_tools(frontend)
        .default_max_turns(4)
        .build()
}

fn serve(model: DynModel<Completion>) -> axum::Router {
    AgUiServer::from_factory(move |frontend| build(model.clone(), frontend)).into_router()
}
```

The factory receives each client tool as a `DynamicTool` with the client's name, description
and JSON schema. The body never runs. How a run with frontend tools behaves:

- **One call at a time.** While a run has frontend tools, the server sets Rig's
  `tool_concurrency` to 1. Calls run in the order the model made them.
- **A frontend call stops the run.** The server denies its dispatch, so the tool body never
  runs. Calls before it in the batch have run, and their outputs are streamed as results.
  Calls after it most likely did not run; each is answered with a result that says so (a call
  that ran with no output gets the same answer), and the model can
  call it again in a later run.
- **Only frontend calls are pending.** The run ends with `RUN_FINISHED`, success, and
  `outcome.pendingToolCallIds` lists the frontend calls the client must answer. The client
  runs the tool and starts a new run whose `messages` hold one `tool` message per call.
- **A stop by another hook is not pending.** A run that Rig cancels for another reason ends
  with the `cancelled` outcome and no pending calls.

Other rules:

- A client tool with the name of a backend tool the factory gives every agent is ignored,
  with a warning. The backend tool wins. A repeated name, or an empty one, is ignored too.
- The factory runs once when the server is built, with an empty `Vec`, to learn the backend
  tool names. Its agent is dropped after that. A tool the factory adds only when the `Vec` is
  non-empty is not in that set.
- `AgUiServer::new(agent)` ignores the client's `tools`, with a debug log.

## Ordering and errors

Every stream follows the AG-UI ordering rules: the run opens first and ends once,
every message, reasoning span and call is closed before the end, and no optional
field is `null`. The official TypeScript client checks this in CI.

Errors:

| Situation | Response |
|---|---|
| Bad JSON, a missing or wrong-typed field, a malformed content part | HTTP 400 or 422, no stream |
| `protocolVersion` other than `1.x`, or a bad version string | HTTP 400, no stream |
| A newer minor, such as `1.7` | served, with a warning |
| No bearer token when one is set, or a wrong one | HTTP 401 |
| `Host` not in `allowed_hosts` | HTTP 403 |
| Body over `max_request_bytes` | HTTP 413 |
| `max_concurrent_runs` reached | HTTP 503 with `Retry-After: 1` |
| Model reached `max_turns` | `RUN_ERROR` with code `max_turns` and a hint |
| Provider failure | `RUN_ERROR` with `rate_limited`, `provider_auth`, `provider_unavailable`, `provider_rejected` or `run_failed` |
| Stream ended with no answer | `RUN_ERROR` with code `no_answer` |
| `max_run_duration` passed, or a stop by another hook | `RUN_FINISHED` with the `cancelled` outcome, after closing open items |

The provider's own error text is never sent to the client. Each error code has a fixed
message.

A backend tool call that has started when a run ends with `RUN_ERROR` or a cancelled
`RUN_FINISHED` gets its `TOOL_CALL_START`, `TOOL_CALL_ARGS` and `TOOL_CALL_END`, but no
`TOOL_CALL_RESULT`. The AG-UI 1.0 docs do not require a result for a call, and the
`@ag-ui/client` verifier only rejects a run end while a call is still open (started, not
ended).

The cancelled outcome has the shape `{"type": "cancelled"}`. The protocol's schema defines
it as `RunFinishedCancelledOutcomeSchema` in `sdks/typescript/packages/core/src/generated/schemas.ts`
of [ag-ui-protocol/ag-ui](https://github.com/ag-ui-protocol/ag-ui). The interop job checks the
official client accepts it.

## Limits and security

| Concept | Setting (default) |
|---|---|
| Run time limit | `max_run_duration` (600 s) |
| Concurrent runs | `max_concurrent_runs` (32) |
| Request size | `max_request_bytes` (2 MiB), covering messages, frontend tools and context together |
| Bearer token | `bearer_token` (none); the `Bearer` scheme is matched without case |
| Host allowlist | `allowed_hosts` (off) |
| Reasoning events | `reasoning` (off) |

The body limit is the only limit on input size. The crate sets no separate limit for
messages, tools or context. A run whose client has gone away is noticed when the next
keep-alive comment (every 5 seconds) fails to write, and then its slot is released.

`reasoning(true)` streams the model's reasoning. Some providers return raw chain of
thought, so it is off by default.

Message content is not written to logs. Content-part kinds and tool names the client sends
are cut to 64 characters before they reach an error or a log. Prompts and replies go on the
trace only when the agent sets `AgentBuilder::record_content_telemetry(true)`, as in Rig.

## CORS

The crate adds no CORS headers. Clients on a server, such as CopilotKit's runtime, need
none. A browser that calls the agent from another origin needs a
`tower_http::cors::CorsLayer` on the returned router:

```rust,ignore
use rig_ag_ui::AgUiServer;
use tower_http::cors::CorsLayer;

let app = AgUiServer::new(agent)
    .into_router()
    .layer(CorsLayer::new().allow_origin("https://app.example.com".parse::<axum::http::HeaderValue>()?));
```

## Not in v1

- Token streaming of tool-call arguments. The call id is known only when Rig commits
  the call, so arguments arrive in one `TOOL_CALL_ARGS`.
- `RUN_FINISHED.usage`, shared state (`STATE_*`), interrupts and `resume`, and
  `MESSAGES_SNAPSHOT`.
- Encrypted reasoning, and the client side of the protocol.

## Telemetry

Feature `otel` continues the caller's W3C trace from the request headers. The run span is
`ag_ui.run`, with the thread id, run id and outcome (`success`, `pending_tools`,
`cancelled`, `error`, `disconnected`). The session is the AgentCore session header when
present, else the thread id.

## Interoperability

`interop/` drives the keyless `ag_ui_echo_server` example with the official
`@ag-ui/client` 1.0.5 (`HttpAgent`, pinned in `interop/package-lock.json`). Each stream
goes through the client's protocol verifier. The cases are a text run, a backend tool call,
a frontend tool round trip, a refused call without the token, and the `cancelled` outcome.

```sh
cargo build -p rig-ag-ui --examples
(cd crates/rig-ag-ui/interop && npm ci)
crates/rig-ag-ui/interop/run.sh
```
