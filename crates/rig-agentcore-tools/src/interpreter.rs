//! The code interpreter session: started lazily, reused, stopped on close or drop.

use std::sync::Arc;
use std::time::Duration;

use aws_config::SdkConfig;
use aws_sdk_bedrockagentcore::Client;
use aws_sdk_bedrockagentcore::types::{
    CodeInterpreterResult, CodeInterpreterStreamOutput, ProgrammingLanguage, ToolArguments,
    ToolName,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing::Instrument;

use crate::error::{BoxError, Error};
use crate::output::{ExecutionOutput, from_results};

/// The system interpreter that AgentCore provides in every account and region.
pub const DEFAULT_IDENTIFIER: &str = "aws.codeinterpreter.v1";

/// The language of a `executeCode` run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Language {
    /// Python 3.
    Python,
    /// JavaScript.
    #[serde(rename = "javascript")]
    JavaScript,
    /// TypeScript.
    #[serde(rename = "typescript")]
    TypeScript,
}

impl From<Language> for ProgrammingLanguage {
    fn from(language: Language) -> Self {
        match language {
            Language::Python => ProgrammingLanguage::Python,
            Language::JavaScript => ProgrammingLanguage::Javascript,
            Language::TypeScript => ProgrammingLanguage::Typescript,
        }
    }
}

/// A code interpreter that runs code in AWS Bedrock AgentCore.
///
/// Clones share one session. The session starts on the first call, and later
/// calls reuse it, so variables and files persist for the life of the session.
/// Call [`close`](Self::close) to stop it. Dropping the last clone stops it in
/// the background when a Tokio runtime is running. The session timeout is the
/// backstop when that cannot happen.
#[derive(Clone)]
pub struct CodeInterpreter {
    identifier: String,
    session_timeout: Duration,
    max_output_chars: usize,
    name: Option<String>,
    record_content: bool,
    session: Arc<Session>,
}

/// The shared session slot. Its `Drop` stops the session.
struct Session {
    client: Client,
    active: Mutex<Option<Active>>,
}

#[derive(Clone)]
struct Active {
    identifier: String,
    session_id: String,
}

impl Drop for Session {
    fn drop(&mut self) {
        let Some(active) = self.active.get_mut().take() else {
            return;
        };
        // Best effort: without a runtime, the session timeout ends it.
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let client = self.client.clone();
        handle.spawn(async move {
            let stopped = client
                .stop_code_interpreter_session()
                .code_interpreter_identifier(active.identifier)
                .session_id(active.session_id)
                .send()
                .await;
            if stopped.is_err() {
                tracing::debug!("best-effort stop of a code interpreter session failed");
            }
        });
    }
}

impl CodeInterpreter {
    /// A code interpreter that uses the AWS configuration `config`.
    ///
    /// The defaults: the system interpreter, a 900-second session timeout,
    /// 20,000 characters of output per stream, and no content in the spans.
    pub fn new(config: &SdkConfig) -> Self {
        Self {
            identifier: DEFAULT_IDENTIFIER.into(),
            session_timeout: Duration::from_secs(900),
            max_output_chars: 20_000,
            name: None,
            record_content: false,
            session: Arc::new(Session {
                client: Client::new(config),
                active: Mutex::new(None),
            }),
        }
    }

    /// A code interpreter that loads AWS configuration from the environment.
    pub async fn from_env() -> Self {
        Self::new(&aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await)
    }

    /// Sets the interpreter identifier. Defaults to `aws.codeinterpreter.v1`.
    #[must_use]
    pub fn identifier(mut self, identifier: impl Into<String>) -> Self {
        self.identifier = identifier.into();
        self
    }

    /// Sets how long AWS keeps a session without use. Defaults to 900 seconds.
    #[must_use]
    pub fn session_timeout(mut self, timeout: Duration) -> Self {
        self.session_timeout = timeout;
        self
    }

    /// Sets the most characters kept from each of stdout and stderr. Defaults to 20,000.
    #[must_use]
    pub fn max_output_chars(mut self, max: usize) -> Self {
        self.max_output_chars = max;
        self
    }

    /// Sets the session name shown in AWS. Defaults to none.
    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Puts the code, its output and errors on the spans. Off by default.
    #[must_use]
    pub fn record_content(mut self, on: bool) -> Self {
        self.record_content = on;
        self
    }

    /// The id of the running session, or `None` before the first call and after
    /// the session has ended. Waits for a call in progress to finish.
    pub async fn session_id(&self) -> Option<String> {
        self.session
            .active
            .lock()
            .await
            .as_ref()
            .map(|active| active.session_id.clone())
    }

    /// Runs `code` in the session. Starts the session if needed.
    pub async fn execute(&self, language: Language, code: &str) -> Result<ExecutionOutput, Error> {
        let span = tracing::info_span!(
            "agentcore.code_interpreter",
            operation = "executeCode",
            code.language = ?language,
            code.length = code.len(),
            output.truncated = tracing::field::Empty,
            is_error = tracing::field::Empty,
            code.content = tracing::field::Empty,
            output.stdout = tracing::field::Empty,
            output.stderr = tracing::field::Empty,
        );
        if self.record_content {
            span.record("code.content", code);
        }
        let arguments = ToolArguments::builder()
            .code(code)
            .language(language.into())
            .build();
        self.run(ToolName::ExecuteCode, arguments)
            .instrument(span)
            .await
    }

    /// Runs a shell `command` in the session. Starts the session if needed.
    pub async fn execute_command(&self, command: &str) -> Result<ExecutionOutput, Error> {
        let span = tracing::info_span!(
            "agentcore.code_interpreter",
            operation = "executeCommand",
            command.length = command.len(),
            output.truncated = tracing::field::Empty,
            is_error = tracing::field::Empty,
            command.content = tracing::field::Empty,
            output.stdout = tracing::field::Empty,
            output.stderr = tracing::field::Empty,
        );
        if self.record_content {
            span.record("command.content", command);
        }
        let arguments = ToolArguments::builder().command(command).build();
        self.run(ToolName::ExecuteCommand, arguments)
            .instrument(span)
            .await
    }

    /// Stops the session. Does nothing when no session is running.
    pub async fn close(&self) -> Result<(), Error> {
        let Some(active) = self.session.active.lock().await.take() else {
            return Ok(());
        };
        self.session
            .client
            .stop_code_interpreter_session()
            .code_interpreter_identifier(active.identifier)
            .session_id(active.session_id)
            .send()
            .await
            .map_err(|error| Error::Stop(boxed(error)))?;
        Ok(())
    }

    async fn run(
        &self,
        name: ToolName,
        arguments: ToolArguments,
    ) -> Result<ExecutionOutput, Error> {
        let mut slot = self.session.active.lock().await;
        let active = match slot.clone() {
            Some(active) => active,
            None => {
                let active = self.start().await?;
                *slot = Some(active.clone());
                active
            }
        };
        let results = match self.invoke(&active, name, arguments).await {
            Ok(results) => results,
            Err(error) => {
                if matches!(error, Error::SessionEnded) {
                    *slot = None;
                }
                return Err(error);
            }
        };
        let output = from_results(&results, self.max_output_chars);
        let span = tracing::Span::current();
        span.record("output.truncated", output.truncated);
        span.record("is_error", output.is_error);
        if self.record_content {
            span.record("output.stdout", output.stdout.as_str());
            span.record("output.stderr", output.stderr.as_str());
        }
        Ok(output)
    }

    async fn start(&self) -> Result<Active, Error> {
        let timeout = i32::try_from(self.session_timeout.as_secs())
            .map_err(|_| Error::Timeout(self.session_timeout.as_secs()))?;
        let mut request = self
            .session
            .client
            .start_code_interpreter_session()
            .code_interpreter_identifier(&self.identifier)
            .session_timeout_seconds(timeout);
        if let Some(name) = &self.name {
            request = request.name(name);
        }
        let started = request
            .send()
            .await
            .map_err(|error| Error::Start(boxed(error)))?;
        Ok(Active {
            identifier: self.identifier.clone(),
            session_id: started.session_id().to_owned(),
        })
    }

    /// Sends one request and collects every result of its answer.
    async fn invoke(
        &self,
        active: &Active,
        name: ToolName,
        arguments: ToolArguments,
    ) -> Result<Vec<CodeInterpreterResult>, Error> {
        let mut answer = self
            .session
            .client
            .invoke_code_interpreter()
            .code_interpreter_identifier(&active.identifier)
            .session_id(&active.session_id)
            .name(name)
            .arguments(arguments)
            .send()
            .await
            .map_err(|error| {
                if error
                    .as_service_error()
                    .is_some_and(|e| e.is_resource_not_found_exception())
                {
                    Error::SessionEnded
                } else {
                    Error::Invoke(boxed(error))
                }
            })?;
        let mut results = Vec::new();
        loop {
            let event = answer.stream.recv().await.map_err(|error| {
                if error
                    .as_service_error()
                    .is_some_and(|e| e.is_resource_not_found_exception())
                {
                    Error::SessionEnded
                } else {
                    Error::Stream(boxed(error))
                }
            })?;
            match event {
                None => break,
                Some(CodeInterpreterStreamOutput::Result(result)) => results.push(result),
                Some(_) => {}
            }
        }
        if results.is_empty() {
            return Err(Error::NoResult);
        }
        Ok(results)
    }
}

fn boxed<E>(error: E) -> BoxError
where
    E: std::error::Error + Send + Sync + 'static,
{
    Box::new(error)
}
