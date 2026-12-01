//! Serve a Rig agent over A2A at http://localhost:3000.
//!
//! The model is read from the environment, as in `remote_tool`:
//!
//! - `RIG_MODEL=opencode-go/<model>` runs on OpenCode Go, with the key in
//!   `OPENCODE_GO_API_KEY`.
//! - `RIG_MODEL=<id>` runs on OpenRouter, with the key in `OPENROUTER_API_KEY`.
//!   `OPENROUTER_MODEL` is used when `RIG_MODEL` is unset.
//! - Neither set: OpenAI, with the key in `OPENAI_API_KEY`.
//!
//! ```sh
//! set -a; . /path/to/rig/.env; set +a
//! RIG_MODEL=opencode-go/glm-5.3 cargo run -p rig-a2a --example a2a_serve
//! ```
//!
//! Any A2A 1.0 client can then read the card at
//! `http://localhost:3000/.well-known/agent-card.json` and send messages,
//! for example over JSON-RPC:
//!
//! ```sh
//! curl -s http://localhost:3000/jsonrpc -H 'content-type: application/json' \
//!   -H 'A2A-Version: 1.0' -d '{"jsonrpc":"2.0","id":1,"method":"SendMessage",
//!   "params":{"message":{"messageId":"m1","role":"ROLE_USER","parts":[{"text":"Hi!"}]}}}'
//! ```

use std::env;
use std::process::ExitCode;

use anyhow::{Context as _, Result};
use rig_a2a::A2aServer;
use rig_agent::AgentBuilder;
use rig_core::DynModel;
use rig_core::operation::Completion;
use rig_core::providers::openai::{self, OpenAI};
use rig_core::providers::{opencode, openrouter};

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

/// The model named by `RIG_MODEL` (or `OPENROUTER_MODEL`), as in `remote_tool`.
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

async fn run() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let model = model_from_env()?;
    let agent = AgentBuilder::new(model)
        .name("Rig helper")
        .description("Answers questions concisely.")
        .preamble("You are a concise, friendly assistant.")
        .build();

    let app = A2aServer::new(agent, URL).into_router();
    let listener = tokio::net::TcpListener::bind("localhost:3000")
        .await
        .with_context(|| "could not listen on localhost:3000")?;
    println!("Serving the agent card at {URL}/.well-known/agent-card.json");
    rig_a2a::axum::serve(listener, app).await?;
    Ok(())
}
