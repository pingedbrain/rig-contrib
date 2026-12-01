//! A deterministic AG-UI agent for interoperability tests: no model, no API
//! key. The model answers from a fixed script, one step per call, in this
//! order: "pong"; a call to the backend tool `weather` then "sunny"; a call to
//! the frontend tool `confirm` (the client answers it) then "deployed".
//!
//! ```sh
//! PORT=3400 AG_UI_TOKEN=secret cargo run -p rig-ag-ui --example ag_ui_echo_server
//! ```
//!
//! `PORT` defaults to 3400. With `AG_UI_TOKEN` set, runs need that bearer token.
//!
//! The script is shared by every run the server takes. Each model call takes
//! the next step, whichever run makes it, so concurrent runs interleave their
//! steps. Send runs one at a time when the order matters, as `interop/run.sh`
//! does.

use std::process::ExitCode;

use anyhow::Context as _;
use rig_ag_ui::{AgUiServer, DynamicTool};
use rig_agent::{Agent, AgentBuilder};
use rig_core::message::ToolName;
use rig_core::test_utils::{MockCompletionModel, MockStreamEvent};
use rig_core::tool::{ToolExecutionError, ToolOutput};
use rig_core::wasm_compat::WasmBoxedFuture;
use serde_json::{Value, json};

/// How many script cycles to serve before the mock model runs dry.
const CYCLES: usize = 1_000;

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn script() -> Vec<Vec<MockStreamEvent>> {
    let done = || MockStreamEvent::final_response_with_default_usage();
    let cycle = [
        vec![MockStreamEvent::text("pong"), done()],
        vec![
            MockStreamEvent::tool_call("weather-1", "weather", json!({"city": "Lima"})),
            done(),
        ],
        vec![MockStreamEvent::text("sunny"), done()],
        vec![
            MockStreamEvent::tool_call("confirm-1", "confirm", json!({"action": "deploy"})),
            done(),
        ],
        vec![MockStreamEvent::text("deployed"), done()],
    ];
    cycle
        .iter()
        .cycle()
        .take(CYCLES * cycle.len())
        .cloned()
        .collect()
}

fn weather(_arguments: Value) -> WasmBoxedFuture<'static, Result<ToolOutput, ToolExecutionError>> {
    Box::pin(async { Ok(ToolOutput::text("sunny, 24 C")) })
}

fn weather_tool() -> anyhow::Result<DynamicTool> {
    Ok(DynamicTool::new(
        ToolName::new("weather").context("a tool name")?,
        "The weather in a city.",
        json!({"type": "object", "properties": {"city": {"type": "string"}}}),
        weather,
    ))
}

async fn run() -> anyhow::Result<()> {
    let port: u16 = match std::env::var("PORT") {
        Ok(value) => value
            .parse()
            .with_context(|| format!("PORT must be a port number, got {value:?}"))?,
        Err(_) => 3400,
    };
    let model = MockCompletionModel::from_stream_turns(script());
    let build = move |frontend: Vec<DynamicTool>| -> Agent {
        // The tool name is a constant, so it always builds.
        let backend = weather_tool().ok();
        let mut builder = AgentBuilder::new(model.clone())
            .name("Echo")
            .description("Answers from a script, for tests.")
            .dynamic_tools(frontend)
            .default_max_turns(4);
        if let Some(backend) = backend {
            builder = builder.dynamic_tool(backend);
        }
        builder.build()
    };

    let mut server = AgUiServer::from_factory(build);
    if let Ok(token) = std::env::var("AG_UI_TOKEN") {
        server = server.bearer_token(token);
    }
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .with_context(|| format!("could not listen on 127.0.0.1:{port}"))?;
    eprintln!("echo agent ready at http://127.0.0.1:{port}/");
    rig_ag_ui::axum::serve(listener, server.into_router()).await?;
    Ok(())
}
