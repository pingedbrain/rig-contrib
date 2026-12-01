//! Rig tools over a [`CodeInterpreter`]: `execute_code` and `execute_command`.

use rig_core::tool::{Tool, ToolContext, ToolErrorKind, ToolExecutionError, args_schema};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::error::Error;
use crate::interpreter::{CodeInterpreter, Language};
use crate::output::ExecutionOutput;

/// What the model sees when a call fails. Rig replaces the text of an
/// ordinary error with "the tool failed", so the message goes in the model
/// feedback instead. AWS details never reach it.
fn feedback(error: Error) -> ToolExecutionError {
    let message = match error {
        Error::SessionEnded => {
            "The sandbox session ended and its state is gone; call the tool again to start a new session."
                .to_owned()
        }
        other => other.to_string(),
    };
    ToolExecutionError::new(ToolErrorKind::Other, message.clone()).with_model_feedback(message)
}

/// Arguments of [`ExecuteCode`].
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ExecuteCodeArgs {
    /// The language of the code: `python`, `javascript` or `typescript`.
    pub language: Language,
    /// The code to run. Its output comes back as `stdout` and `stderr`.
    pub code: String,
}

/// Runs Python, JavaScript or TypeScript in the AgentCore sandbox.
///
/// The model's code never runs on the host. Variables and files persist
/// between calls on the same [`CodeInterpreter`] until its session ends.
#[derive(Clone)]
pub struct ExecuteCode {
    interpreter: CodeInterpreter,
}

impl ExecuteCode {
    /// A tool that runs code in `interpreter`'s session.
    pub fn new(interpreter: CodeInterpreter) -> Self {
        Self { interpreter }
    }
}

impl Tool for ExecuteCode {
    const NAME: &'static str = "execute_code";
    type Args = ExecuteCodeArgs;
    type Output = ExecutionOutput;
    type Error = Error;

    fn description(&self) -> String {
        "Run Python, JavaScript or TypeScript code in an isolated AWS sandbox. Variables and \
         files persist between calls. Returns stdout, stderr, exit_code, is_error and truncated."
            .into()
    }

    fn parameters(&self) -> Value {
        args_schema::<ExecuteCodeArgs>()
    }

    fn map_error(&self, error: Self::Error) -> ToolExecutionError {
        feedback(error)
    }

    async fn call(
        &self,
        _: &mut ToolContext,
        args: Self::Args,
    ) -> Result<Self::Output, Self::Error> {
        self.interpreter.execute(args.language, &args.code).await
    }
}

/// Arguments of [`ExecuteCommand`].
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ExecuteCommandArgs {
    /// The shell command to run in the sandbox.
    pub command: String,
}

/// Runs a shell command in the AgentCore sandbox, in the same session as [`ExecuteCode`].
#[derive(Clone)]
pub struct ExecuteCommand {
    interpreter: CodeInterpreter,
}

impl ExecuteCommand {
    /// A tool that runs commands in `interpreter`'s session.
    pub fn new(interpreter: CodeInterpreter) -> Self {
        Self { interpreter }
    }
}

impl Tool for ExecuteCommand {
    const NAME: &'static str = "execute_command";
    type Args = ExecuteCommandArgs;
    type Output = ExecutionOutput;
    type Error = Error;

    fn description(&self) -> String {
        "Run a shell command in the same isolated AWS sandbox as execute_code. Returns stdout, \
         stderr, exit_code, is_error and truncated."
            .into()
    }

    fn parameters(&self) -> Value {
        args_schema::<ExecuteCommandArgs>()
    }

    fn map_error(&self, error: Self::Error) -> ToolExecutionError {
        feedback(error)
    }

    async fn call(
        &self,
        _: &mut ToolContext,
        args: Self::Args,
    ) -> Result<Self::Output, Self::Error> {
        self.interpreter.execute_command(&args.command).await
    }
}

impl std::fmt::Debug for ExecuteCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecuteCode")
            .field("interpreter", &self.interpreter)
            .finish()
    }
}

impl std::fmt::Debug for ExecuteCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecuteCommand")
            .field("interpreter", &self.interpreter)
            .finish()
    }
}
