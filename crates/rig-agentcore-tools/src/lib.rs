//! Rig tools that run code in AWS Bedrock AgentCore Code Interpreter.
//!
//! The model's Python, JavaScript or TypeScript runs in an AWS sandbox, so an
//! agent can compute or check its work without running untrusted code on the
//! host. [`CodeInterpreter`] owns the session. [`ExecuteCode`] and
//! [`ExecuteCommand`] are the Rig tools over it.
//!
//! ```no_run
//! use rig_agent::AgentBuilder;
//! use rig_agentcore_tools::{CodeInterpreter, ExecuteCode};
//!
//! # async fn run(model: rig_core::DynModel<rig_core::operation::Completion>) {
//! let interpreter = CodeInterpreter::from_env().await;
//! let agent = AgentBuilder::new(model)
//!     .tool(ExecuteCode::new(interpreter.clone()))
//!     .default_max_turns(4)
//!     .build();
//! // ... prompt the agent ...
//! let _ = interpreter.close().await;
//! # }
//! ```
//!
//! The session starts on the first call and is reused by later calls. See
//! [`CodeInterpreter`] for when it stops.

mod error;
mod interpreter;
mod output;
mod tool;

pub use error::Error;
pub use interpreter::{CodeInterpreter, DEFAULT_IDENTIFIER, Language};
pub use output::ExecutionOutput;
pub use tool::{ExecuteCode, ExecuteCodeArgs, ExecuteCommand, ExecuteCommandArgs};
