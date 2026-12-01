//! The crates together, end to end.
//!
//! ```text
//! customer question
//!   -> front-desk agent (Rig)
//!        -> order-desk, a remote A2A agent (rig-a2a: RemoteAgent as a tool)
//!             -> lookup_order, a typed tool served over MCP (rig-mcp-server),
//!                called through rig-rmcp
//! ```
//!
//! Tracing goes through rig-otel. A small rig-evals experiment then runs the
//! front-desk agent on `evals/orders.jsonl` and writes JUnit and Markdown.
//!
//! The model comes from the environment, as in the other examples:
//!
//! - `RIG_MODEL=opencode-go/<model>` runs on OpenCode Go, with the key in
//!   `OPENCODE_GO_API_KEY`.
//! - `RIG_MODEL=<id>` runs on OpenRouter, with the key in `OPENROUTER_API_KEY`.
//!   `OPENROUTER_MODEL` is used when `RIG_MODEL` is unset.
//!
//! ```sh
//! set -a; . /path/to/rig/.env; set +a
//! RIG_MODEL=opencode-go/glm-5.3 cargo run -p full-stack-example
//! ```
//!
//! Telemetry: with `OTEL_EXPORTER_OTLP_ENDPOINT` set, spans go over OTLP/HTTP to
//! that collector. Without it, spans stay in memory and the run prints how many
//! of each kind it made.
//!
//! Paths are relative to the directory cargo runs in. The report goes to stdout
//! and to `target/full-stack/report.md`; JUnit goes to `target/full-stack/junit.xml`.
//! The exit code is 1 when an evaluator misses its threshold.

use std::collections::BTreeMap;
use std::env;

use anyhow::{Context as _, Result, bail};
use opentelemetry_sdk::metrics::InMemoryMetricExporter;
use opentelemetry_sdk::trace::InMemorySpanExporter;
use rig_a2a::{A2aServer, RemoteAgent};
use rig_agent::AgentBuilder;
use rig_core::DynModel;
use rig_core::operation::Completion;
use rig_core::providers::{opencode, openrouter};
use rig_core::tool::{DynamicTool, Tool, ToolContext, ToolExecutionError, args_schema};
use rig_evals::evaluators::TrajectoryMode;
use rig_evals::{Dataset, Experiment, JunitFile, LlmJudge, Markdown, evaluators};
use rig_mcp_server::McpServer;
use rig_otel::Telemetry;
use rmcp::ServiceExt;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::net::TcpListener;

const DATASET: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/evals/orders.jsonl");
const JUNIT: &str = "target/full-stack/junit.xml";
const REPORT: &str = "target/full-stack/report.md";
const JUDGE_RUBRIC: &str =
    "Is the answer polite, and does it give only the facts the order desk reported?";

const DESK_PREAMBLE: &str = "You are the order desk. Look up orders with the lookup_order tool. \
    Answer in one short sentence, using only what the tool reports. If the tool reports no \
    order, say that the order was not found.";
const FRONT_PREAMBLE: &str = "You are the front desk of a shop. You do not know any order's \
    status: ask the order desk tool, then answer the customer using only what it says.";

#[tokio::main]
async fn main() -> Result<()> {
    run().await
}

async fn run() -> Result<()> {
    let memory = InMemorySpanExporter::default();
    let otlp = env::var_os("OTEL_EXPORTER_OTLP_ENDPOINT").is_some();
    let telemetry = if otlp {
        rig_otel::init()?
    } else {
        Telemetry::builder()
            .service_name("full-stack-example")
            .span_exporter(memory.clone())
            .metric_exporter(InMemoryMetricExporter::default())
            .init()?
    };
    let model = model_from_env()?;

    // 1. A typed tool, served over MCP on localhost.
    let mcp = TcpListener::bind("127.0.0.1:0").await?;
    let mcp_url = format!("http://{}/mcp", mcp.local_addr()?);
    let mcp_app = McpServer::new("order-tools")
        .tool(LookupOrder)
        .into_router()?;
    tokio::spawn(async move { rig_mcp_server::axum::serve(mcp, mcp_app).await });

    // The order desk calls that MCP server through rig-rmcp, Rig's MCP client, and
    // gets its tools as Rig tools.
    let client = ()
        .serve(StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(mcp_url),
        ))
        .await?;
    let connection = rig_rmcp::McpConnection::new(client);
    let mut desk = AgentBuilder::new(model.clone())
        .name("order-desk")
        .description("Knows the status of orders.")
        .preamble(DESK_PREAMBLE)
        .default_max_turns(4);
    for tool in connection.tools().await? {
        desk = desk.dynamic_tool(DynamicTool::try_from(tool)?);
    }

    // 2. The order desk, served over A2A on localhost.
    let a2a = TcpListener::bind("127.0.0.1:0").await?;
    let a2a_url = format!("http://{}", a2a.local_addr()?);
    let a2a_app = A2aServer::new(desk.build(), &a2a_url).into_router();
    tokio::spawn(async move { rig_a2a::axum::serve(a2a, a2a_app).await });

    // 3. The front desk calls the order desk as a remote tool.
    let remote = RemoteAgent::connect(&a2a_url).await?;
    println!("remote: {} at {a2a_url}", remote.card().name);
    let front = AgentBuilder::new(model.clone())
        .name("front-desk")
        .description("Answers customers about their orders.")
        .preamble(FRONT_PREAMBLE)
        .dynamic_tool(remote.into_tool()?)
        .default_max_turns(4)
        .build();

    let answer = front.prompt("Where is my order 7?").await?;
    println!("customer: {}", answer.output());

    // 4. The evaluation: the front desk on the dataset, through A2A and MCP.
    let judge = LlmJudge::new(AgentBuilder::new(model).build(), JUDGE_RUBRIC).threshold(0.7);
    let report = Experiment::new("front-desk")
        .dataset(Dataset::load(DATASET)?)
        .target(front)
        .evaluator(
            evaluators::trajectory(TrajectoryMode::InOrder).not_applicable_without_reference(),
        )
        .evaluator(evaluators::no_error())
        .evaluator(judge)
        // Two of the three cases must pass the judge. Live wording varies, so
        // requiring all three would fail on phrasing alone.
        .threshold("llm_judge", 0.66)
        .concurrency(1)
        .sink(JunitFile::new(JUNIT))
        .sink(Markdown::file(REPORT))
        .sink(Markdown::stdout())
        .run()
        .await?;
    eprintln!("JUnit written to {JUNIT}");

    telemetry.force_flush()?;
    if otlp {
        println!("spans sent to OTEL_EXPORTER_OTLP_ENDPOINT");
    } else {
        print_span_counts(&memory)?;
    }
    if !report.passed() {
        bail!("an evaluator missed its threshold; see {REPORT}");
    }
    Ok(())
}

/// The model named by `RIG_MODEL` (or `OPENROUTER_MODEL`).
fn model_from_env() -> Result<DynModel<Completion>> {
    let id = env::var("RIG_MODEL")
        .or_else(|_| env::var("OPENROUTER_MODEL"))
        .context("set RIG_MODEL (or OPENROUTER_MODEL); see the header of examples/full-stack")?;
    if let Some(model) = id.strip_prefix("opencode-go/") {
        if model.is_empty() {
            bail!("RIG_MODEL is opencode-go/ with no model name");
        }
        let key = env::var("OPENCODE_GO_API_KEY").context("OPENCODE_GO_API_KEY is not set")?;
        return Ok(opencode::go_new(key).completion(model).into());
    }
    Ok(openrouter::from_env()?.chat(&id).into())
}

/// Each span name with its count, for the in-memory run.
fn print_span_counts(memory: &InMemorySpanExporter) -> Result<()> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for span in memory.get_finished_spans()? {
        *counts.entry(span.name.to_string()).or_default() += 1;
    }
    for (name, count) in counts {
        println!("span {name}: {count}");
    }
    Ok(())
}

/// The orders the desk knows: a stand-in for a database.
fn find_order(id: u64) -> Option<(&'static str, &'static str)> {
    match id {
        7 => Some(("shipped", "arrives Friday")),
        9 => Some(("being packed", "no delivery date yet")),
        _ => None,
    }
}

#[derive(Deserialize, JsonSchema)]
struct LookupArgs {
    /// The order number.
    id: u64,
}

#[derive(Serialize)]
struct Order {
    id: u64,
    status: String,
    delivery: String,
}

/// Looks up an order by its number. A typed Rig tool: its arguments are a Rust
/// struct, and the MCP schema is generated from that struct.
struct LookupOrder;

impl Tool for LookupOrder {
    const NAME: &'static str = "lookup_order";
    type Args = LookupArgs;
    type Output = Order;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Look up an order by its number: its status and delivery.".into()
    }

    fn parameters(&self) -> Value {
        args_schema::<LookupArgs>()
    }

    async fn call(&self, _: &mut ToolContext, args: LookupArgs) -> Result<Order, Self::Error> {
        let (status, delivery) = find_order(args.id)
            .ok_or_else(|| ToolExecutionError::other(format!("no order {}", args.id)))?;
        Ok(Order {
            id: args.id,
            status: status.into(),
            delivery: delivery.into(),
        })
    }
}
