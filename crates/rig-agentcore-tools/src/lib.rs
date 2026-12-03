//! Rig tools that run code in AWS Bedrock AgentCore, and drive its cloud browser.
//!
//! The model's Python, JavaScript or TypeScript runs in an AWS sandbox, so an
//! agent can compute or check its work without running untrusted code on the
//! host. [`CodeInterpreter`] owns the session. [`ExecuteCode`] and
//! [`ExecuteCommand`] are the Rig tools over it.
//!
//! [`Browser`] runs web pages in an AWS browser session, and the browser tools
//! ([`BrowserNavigate`], [`BrowserSnapshot`], [`BrowserClick`], [`BrowserType`]
//! and [`BrowserBack`]) let a model read and act on them.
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
//! [`CodeInterpreter`] and [`Browser`] for when it stops.

mod browser;
mod browser_tool;
mod cdp;
mod error;
mod interpreter;
mod json;
mod output;
mod session;
mod snapshot;
mod tool;
mod url_policy;

pub use browser::{Browser, DEFAULT_BROWSER, PageState};
pub use browser_tool::{
    BrowserBack, BrowserBackArgs, BrowserClick, BrowserClickArgs, BrowserNavigate,
    BrowserNavigateArgs, BrowserSnapshot, BrowserSnapshotArgs, BrowserType, BrowserTypeArgs,
};
pub use error::{BrowserError, Error};
pub use interpreter::{CodeInterpreter, DEFAULT_IDENTIFIER, Language};
pub use output::ExecutionOutput;
pub use tool::{ExecuteCode, ExecuteCodeArgs, ExecuteCommand, ExecuteCommandArgs};
