# full-stack example

One program that uses the companion crates together. A front-desk agent answers a
customer. It asks an order-desk agent, which runs in the same process and is reached over
A2A. The order desk looks orders up with a typed tool, served over MCP. Every call is
traced, and a small evaluation scores the front desk and writes JUnit and Markdown reports.

```text
customer question
  -> front-desk agent (Rig)
       -> order-desk, a remote A2A agent (rig-a2a)
            -> lookup_order, a typed tool served over MCP (rig-mcp-server), called with rig-rmcp
```

## Run it

It needs a model. The example reads the model from the environment, as the other examples do:

- `RIG_MODEL=opencode-go/<model>` runs on OpenCode Go, with the key in `OPENCODE_GO_API_KEY`.
- `RIG_MODEL=<id>` runs on OpenRouter, with the key in `OPENROUTER_API_KEY`.
  `OPENROUTER_MODEL` is used when `RIG_MODEL` is unset.

```sh
set -a; . /path/to/rig/.env; set +a
RIG_MODEL=opencode-go/glm-5.3 cargo run -p full-stack-example
```

The run prints the customer's answer, the span counts (or "spans sent" with OTLP set), and
the Markdown report. It writes
`target/full-stack/junit.xml` and `target/full-stack/report.md`, relative to the directory
cargo runs in. It exits with 1 when an evaluator misses its threshold.

To send spans to a collector, set `OTEL_EXPORTER_OTLP_ENDPOINT` (for example
`http://127.0.0.1:4318`). Without it, spans stay in memory and the run prints their counts.

The example builds in CI (`cargo build --workspace --examples --all-features`, `cargo clippy`), but it does
not run there: it needs a live model.

## The crates

**rig-mcp-server** serves the typed tool. `LookupOrder` is an ordinary Rig tool whose
arguments are a Rust struct that derives `JsonSchema`, so the schema an MCP client sees is
generated from that struct. `McpServer::new(..).tool(..)` serves it over Streamable HTTP on
localhost. The order desk reaches it through `rig-rmcp`, Rig's own MCP client, which turns
the server's tools into Rig tools. The crate is built with its `otel` feature, so a call
continues the caller's trace.

**rig-a2a** puts the order desk on the network. `A2aServer::new(agent, url).into_router()`
serves the agent over A2A, and the front desk calls it with `RemoteAgent::connect(url)`.
`into_tool()` makes the remote agent a tool of the front desk, named after its card. The
`otel` feature makes the remote call and the task it starts one trace.

**rig-otel** sets up tracing. `rig_otel::init()` exports over OTLP from the standard `OTEL_*`
variables. Without an endpoint, the example uses `Telemetry::builder()` with an in-memory
span exporter and prints the span counts at the end. The agent and tool spans come from Rig
itself, so the example adds no instrumentation of its own.

**rig-evals** scores the front desk. An `Experiment` runs the agent on `evals/orders.jsonl`,
with three evaluators: the tool trajectory (it must call the order desk), `no_error`, and an
`LlmJudge` that grades the answer against a rubric. The reports go to JUnit (`JunitFile`) and
Markdown (`Markdown::file` and `Markdown::stdout`). `Report::passed()` sets the exit code.
For a workflow that publishes these reports in CI, see the GitHub Actions section of the
[rig-evals README](../../crates/rig-evals/README.md#github-actions).

**rig-agentcore** is not used here, because it needs AWS. The same agent deploys with it:
see the [rig-agentcore README](../../crates/rig-agentcore/README.md).

**rig-multiagent** is not used. The two agents here are a single call from one to the other,
which is simpler with A2A than with a graph or a swarm.
