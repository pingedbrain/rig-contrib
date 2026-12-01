//! Serve a Rig agent over AG-UI at http://localhost:3000.
//!
//! The model is read from the environment, as in `a2a_serve`:
//!
//! - `RIG_MODEL=opencode-go/<model>` runs on OpenCode Go, with the key in
//!   `OPENCODE_GO_API_KEY`.
//! - `RIG_MODEL=<id>` runs on OpenRouter, with the key in `OPENROUTER_API_KEY`.
//!   `OPENROUTER_MODEL` is used when `RIG_MODEL` is unset.
//! - Neither set: OpenAI, with the key in `OPENAI_API_KEY`.
//!
//! The agent has one backend tool, `clock`, and accepts frontend tools from
//! the client. The server denies a frontend call, so the run ends with the
//! call pending and the client answers it in its next run.
//!
//! ```sh
//! set -a; . /path/to/rig/.env; set +a
//! RIG_MODEL=opencode-go/glm-5.3 cargo run -p rig-ag-ui --example ag_ui_serve
//! ```
//!
//! Send one run with `curl -N` (the events stream as they come):
//!
//! ```sh
//! curl -N http://localhost:3000/ -H 'content-type: application/json' \
//!   -H 'accept: text/event-stream' -d '{"threadId":"t1","runId":"r1",
//!   "messages":[{"role":"user","content":"What time is it?"}]}'
//! ```
//!
//! CopilotKit's runtime calls this endpoint from its server, so it needs no
//! CORS setup. A browser that calls it directly needs a `CorsLayer`.

use std::env;
use std::process::ExitCode;

use anyhow::{Context as _, Result};
use rig_ag_ui::{AgUiServer, DynamicTool};
use rig_agent::{Agent, AgentBuilder};
use rig_core::DynModel;
use rig_core::message::ToolName;
use rig_core::operation::Completion;
use rig_core::providers::openai::{self, OpenAI};
use rig_core::providers::{opencode, openrouter};
use rig_core::tool::{ToolExecutionError, ToolOutput};
use rig_core::wasm_compat::WasmBoxedFuture;
use serde_json::{Value, json};

const URL: &str = "http://localhost:3000";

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

/// The model named by `RIG_MODEL` (or `OPENROUTER_MODEL`), as in `a2a_serve`.
/// OpenAI when neither is set.
fn model_from_env() -> Result<DynModel<Completion>> {
    let Ok(id) = env::var("RIG_MODEL").or_else(|_| env::var("OPENROUTER_MODEL")) else {
        return Ok(OpenAI::from_env()?.completion(openai::GPT_5_4_MINI).into());
    };
    if let Some(model) = id.strip_prefix("opencode-go/") {
        let key = env::var("OPENCODE_GO_API_KEY").context("OPENCODE_GO_API_KEY is not set")?;
        return Ok(opencode::go_new(key).completion(model).into());
    }
    Ok(openrouter::from_env()?.chat(&id).into())
}

/// The backend tool: the time in UTC, from the system clock.
fn clock() -> Result<DynamicTool> {
    Ok(DynamicTool::new(
        ToolName::new("clock").context("a tool name")?,
        "The current time in UTC, as seconds since the Unix epoch.",
        json!({"type": "object", "properties": {}}),
        |_arguments: Value| -> WasmBoxedFuture<'static, Result<ToolOutput, ToolExecutionError>> {
            Box::pin(async {
                let seconds = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |elapsed| elapsed.as_secs());
                Ok(ToolOutput::text(seconds.to_string()))
            })
        },
    ))
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let model = model_from_env()?;
    let build = move |frontend: Vec<DynamicTool>| -> Agent {
        // The clock tool name is a constant, so it always builds.
        let backend = clock().ok();
        let mut builder = AgentBuilder::new(model.clone())
            .name("Rig helper")
            .description("Answers questions concisely.")
            .preamble("You are a concise, friendly assistant.")
            .dynamic_tools(frontend)
            .default_max_turns(4);
        if let Some(backend) = backend {
            builder = builder.dynamic_tool(backend);
        }
        builder.build()
    };

    let app = AgUiServer::from_factory(build).into_router();
    let listener = tokio::net::TcpListener::bind("localhost:3000")
        .await
        .with_context(|| "could not listen on localhost:3000")?;
    println!("Serving AG-UI runs at {URL}/");
    rig_ag_ui::axum::serve(listener, app).await?;
    Ok(())
}
