//! An agent that computes with Python in AWS Bedrock AgentCore Code Interpreter.
//!
//! The code runs in an AWS sandbox, not on this machine. The example needs a
//! model and AWS credentials. It exits without doing anything when `RIG_MODEL`
//! is unset.
//!
//! The model is read from the environment:
//!
//! - `RIG_MODEL=opencode-go/<model>` runs on OpenCode Go, with the key in
//!   `OPENCODE_GO_API_KEY`.
//! - `RIG_MODEL=<id>` runs on OpenRouter, with the key in `OPENROUTER_API_KEY`.
//!
//! AWS credentials come from the default chain. Use a profile and a region
//! where Code Interpreter is available (`us-east-1` works):
//!
//! ```sh
//! set -a; . /path/to/rig/.env; set +a
//! AWS_PROFILE=<profile> AWS_REGION=us-east-1 RIG_MODEL=opencode-go/glm-5.3 \
//!     cargo run -p rig-agentcore-tools --example code_interpreter
//! ```
//!
//! The session uses the system interpreter `aws.codeinterpreter.v1`, times out
//! after 300 seconds, and is stopped when the example ends.

use std::env;
use std::time::Duration;

use anyhow::{Context, Result};
use rig_agent::AgentBuilder;
use rig_agentcore_tools::{CodeInterpreter, ExecuteCode};
use rig_core::DynModel;
use rig_core::operation::Completion;
use rig_core::providers::{opencode, openrouter};

const QUESTION: &str = "What is the sum of all prime numbers below 100? \
                        Compute it with Python, then answer with the number.";

#[tokio::main]
async fn main() -> Result<()> {
    let Ok(id) = env::var("RIG_MODEL") else {
        println!("RIG_MODEL is not set; see the header of this example for how to run it.");
        return Ok(());
    };
    let model: DynModel<Completion> = if let Some(model) = id.strip_prefix("opencode-go/") {
        let key = env::var("OPENCODE_GO_API_KEY").context("OPENCODE_GO_API_KEY is not set")?;
        opencode::go_new(key).completion(model).into()
    } else {
        openrouter::from_env()?.chat(&id).into()
    };

    let interpreter = CodeInterpreter::from_env()
        .await
        .session_timeout(Duration::from_secs(300));
    let agent = AgentBuilder::new(model)
        .name("Calculator")
        .preamble(
            "You answer questions with numbers. Run code with execute_code when a \
             computation is needed, and answer with the result only.",
        )
        .tool(ExecuteCode::new(interpreter.clone()))
        // One turn for the code, one to read its result and reply.
        .default_max_turns(4)
        .build();

    let response = agent.prompt(QUESTION).await?;
    println!("{}", response.output());

    // Stop the session now rather than waiting for the timeout.
    interpreter.close().await?;
    Ok(())
}
