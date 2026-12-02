//! The code interpreter session: started lazily, reused, stopped on close or drop.

use std::sync::Arc;
use std::time::Duration;

use aws_config::SdkConfig;
use aws_sdk_bedrockagentcore::Client;
use aws_sdk_bedrockagentcore::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_bedrockagentcore::types::{
    CodeInterpreterResult, CodeInterpreterStreamOutput, ProgrammingLanguage, ToolArguments,
    ToolName,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing::Instrument;

use crate::error::{BoxError, Error, text_error};
use crate::output::{ExecutionOutput, from_results};

/// The system interpreter that AgentCore provides in every account and region.
pub const DEFAULT_IDENTIFIER: &str = "aws.codeinterpreter.v1";

/// The longest session timeout AWS accepts, in seconds (8 hours).
pub const MAX_SESSION_TIMEOUT_SECONDS: u64 = 28_800;
const MAX_SESSION_SECONDS: u64 = MAX_SESSION_TIMEOUT_SECONDS;
/// The longest AWS call timeout the builder accepts.
const MAX_AWS_CALL_TIMEOUT: Duration = Duration::from_secs(300);
/// The longest execution timeout the builder accepts: one AWS session.
const MAX_EXECUTION_TIMEOUT: Duration = Duration::from_secs(MAX_SESSION_SECONDS);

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
    aws_call_timeout: Duration,
    execution_timeout: Duration,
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

impl std::fmt::Debug for CodeInterpreter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The session id is left out on purpose.
        f.debug_struct("CodeInterpreter")
            .field("identifier", &self.identifier)
            .field("session_timeout", &self.session_timeout)
            .field("max_output_chars", &self.max_output_chars)
            .field("name", &self.name)
            .field("record_content", &self.record_content)
            .finish_non_exhaustive()
    }
}

impl CodeInterpreter {
    /// A code interpreter that uses the AWS configuration `config`.
    ///
    /// The defaults: the system interpreter, a 900-second session timeout,
    /// 20,000 characters of output per stream, a 30-second AWS call timeout,
    /// a 300-second execution timeout, and no content in the spans.
    pub fn new(config: &SdkConfig) -> Self {
        Self {
            identifier: DEFAULT_IDENTIFIER.into(),
            session_timeout: Duration::from_secs(900),
            max_output_chars: 20_000,
            name: None,
            record_content: false,
            aws_call_timeout: Duration::from_secs(30),
            execution_timeout: Duration::from_secs(300),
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
    ///
    /// AWS takes whole seconds from 1 to 28,800 (8 hours). A value with a
    /// fraction is rounded up. A value outside that range is rejected with
    /// [`Error::Timeout`] when the session starts, before any AWS call.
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

    /// Sets how long one AWS call may take to start or stop a session. Defaults
    /// to 30 seconds, and at most 300. Zero, or more than 300, fails the call
    /// with [`Error::InvalidInput`] before any AWS call.
    ///
    /// A start that times out may still have taken effect on AWS. The session
    /// is then not recorded, and it ends at its own session timeout.
    #[must_use]
    pub fn aws_call_timeout(mut self, timeout: Duration) -> Self {
        self.aws_call_timeout = timeout;
        self
    }

    /// Sets how long one run may take, from sending it to its last result.
    /// Defaults to 300 seconds, and at most one session (28,800 seconds). Zero,
    /// or more than that, fails the call with [`Error::InvalidInput`] before any
    /// AWS call. A run that takes longer fails with [`Error::ExecutionTimeout`].
    ///
    /// The session keeps running after a timeout, so its files and variables
    /// stay. Calls on one interpreter run one at a time. A call in progress
    /// holds the session lock, so [`close`](Self::close) waits for it: at most
    /// `execution_timeout`, or `aws_call_timeout` plus `execution_timeout` when
    /// that call also starts the session.
    #[must_use]
    pub fn execution_timeout(mut self, timeout: Duration) -> Self {
        self.execution_timeout = timeout;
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
    ///
    /// If AWS refuses the stop, or does not answer within the AWS call timeout,
    /// the session is kept, so a later `close` or the drop of the last clone can
    /// try again. A session AWS reports as already gone counts as stopped. A
    /// call in progress delays `close`: see [`execution_timeout`](Self::execution_timeout).
    pub async fn close(&self) -> Result<(), Error> {
        let mut slot = self.session.active.lock().await;
        let Some(active) = slot.take() else {
            return Ok(());
        };
        let call = self
            .session
            .client
            .stop_code_interpreter_session()
            .code_interpreter_identifier(&active.identifier)
            .session_id(&active.session_id)
            .send();
        let stopped = match tokio::time::timeout(self.aws_call_timeout, call).await {
            Ok(stopped) => stopped,
            Err(_) => {
                *slot = Some(active);
                return Err(Error::Stop(text_error("stopping the session timed out")));
            }
        };
        match stopped {
            Ok(_) => Ok(()),
            Err(error) if is_session_gone(&error) => Ok(()),
            Err(error) => {
                *slot = Some(active);
                Err(Error::Stop(boxed(error)))
            }
        }
    }

    async fn run(
        &self,
        name: ToolName,
        arguments: ToolArguments,
    ) -> Result<ExecutionOutput, Error> {
        self.validate()?;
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

    /// Refuses timeouts outside their range before any AWS call.
    fn validate(&self) -> Result<(), Error> {
        if self.aws_call_timeout.is_zero() || self.aws_call_timeout > MAX_AWS_CALL_TIMEOUT {
            return Err(Error::InvalidInput(format!(
                "aws_call_timeout must be from 1 second to {} seconds",
                MAX_AWS_CALL_TIMEOUT.as_secs()
            )));
        }
        if self.execution_timeout.is_zero() || self.execution_timeout > MAX_EXECUTION_TIMEOUT {
            return Err(Error::InvalidInput(format!(
                "execution_timeout must be from 1 second to {} seconds",
                MAX_EXECUTION_TIMEOUT.as_secs()
            )));
        }
        Ok(())
    }

    async fn start(&self) -> Result<Active, Error> {
        let timeout = session_seconds(self.session_timeout)?;
        let mut request = self
            .session
            .client
            .start_code_interpreter_session()
            .code_interpreter_identifier(&self.identifier)
            .session_timeout_seconds(timeout);
        if let Some(name) = &self.name {
            request = request.name(name);
        }
        let started = match tokio::time::timeout(self.aws_call_timeout, request.send()).await {
            Ok(started) => started.map_err(|error| Error::Start(boxed(error)))?,
            Err(_) => {
                return Err(Error::Start(text_error("starting the session timed out")));
            }
        };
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
        let collected = tokio::time::timeout(self.execution_timeout, async {
            let call = self
                .session
                .client
                .invoke_code_interpreter()
                .code_interpreter_identifier(&active.identifier)
                .session_id(&active.session_id)
                .name(name)
                .arguments(arguments)
                .send();
            let mut answer = call.await.map_err(|error| {
                if is_session_gone(&error) {
                    Error::SessionEnded
                } else {
                    Error::Invoke(boxed(error))
                }
            })?;
            let mut results = Vec::new();
            loop {
                let event = answer.stream.recv().await.map_err(|error| {
                    if is_session_gone(&error) {
                        Error::SessionEnded
                    } else {
                        Error::Stream(boxed(error))
                    }
                })?;
                match event {
                    None => break,
                    Some(CodeInterpreterStreamOutput::Result(result)) => results.push(result),
                    Some(other) => tracing::debug!(
                        unknown = other.is_unknown(),
                        "skipped a code interpreter stream event this crate does not map"
                    ),
                }
            }
            Ok::<_, Error>(results)
        })
        .await;
        let results = match collected {
            Ok(results) => results?,
            Err(_) => return Err(Error::ExecutionTimeout(self.execution_timeout)),
        };
        if results.is_empty() {
            return Err(Error::NoResult);
        }
        Ok(results)
    }
}

/// The session timeout in whole seconds, as AWS takes it. Fractions round up.
fn session_seconds(timeout: Duration) -> Result<i32, Error> {
    let seconds = timeout
        .as_secs()
        .saturating_add(u64::from(timeout.subsec_nanos() > 0));
    if !(1..=MAX_SESSION_SECONDS).contains(&seconds) {
        return Err(Error::Timeout(seconds));
    }
    i32::try_from(seconds).map_err(|_| Error::Timeout(seconds))
}

/// Whether AWS says the session is gone. Three answers mean that: a missing
/// resource; a validation error saying the session "is not active", which is
/// what AWS returns for a session that timed out (seen on 2026-12-01 in
/// us-east-1); and a conflict saying the session is "already terminated", which
/// AWS returns when a stop arrives after the session ended (seen on 2026-12-01).
pub(crate) fn is_session_gone<E, R>(error: &SdkError<E, R>) -> bool
where
    E: ProvideErrorMetadata,
{
    let Some(service) = error.as_service_error() else {
        return false;
    };
    match service.code() {
        Some("ResourceNotFoundException") => true,
        Some("ValidationException") => service
            .message()
            .is_some_and(|message| message.contains("is not active")),
        Some("ConflictException") => service
            .message()
            .is_some_and(|message| message.contains("already terminated")),
        _ => false,
    }
}

fn boxed<E>(error: E) -> BoxError
where
    E: std::error::Error + Send + Sync + 'static,
{
    Box::new(error)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use aws_config::retry::RetryConfig;
    use aws_config::{BehaviorVersion, Region, SdkConfig};
    use aws_credential_types::Credentials;
    use aws_credential_types::provider::SharedCredentialsProvider;
    use aws_smithy_http_client::test_util::{ReplayEvent, StaticReplayClient};
    use aws_smithy_types::body::SdkBody;

    use super::{Active, CodeInterpreter, Error, Language, session_seconds};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// A config whose HTTP calls are answered by `replies`, in order, with no retries.
    fn replaying(replies: Vec<(u16, Option<&str>, &str)>) -> CodeInterpreter {
        let events = replies
            .into_iter()
            .map(|(status, error_type, body)| {
                let mut response = http::Response::builder().status(status);
                if let Some(error_type) = error_type {
                    response = response.header("x-amzn-errortype", error_type);
                }
                let response = response.body(SdkBody::from(body)).expect("response");
                let request = http::Request::builder()
                    .uri("https://bedrock-agentcore.us-east-1.amazonaws.com/")
                    .body(SdkBody::empty())
                    .expect("request");
                ReplayEvent::new(request, response)
            })
            .collect();
        let config = SdkConfig::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new("us-east-1"))
            .credentials_provider(SharedCredentialsProvider::new(Credentials::new(
                "test", "test", None, None, "test",
            )))
            .http_client(StaticReplayClient::new(events))
            .retry_config(RetryConfig::disabled())
            .build();
        CodeInterpreter::new(&config)
    }

    async fn set_session(interpreter: &CodeInterpreter, session_id: &str) {
        *interpreter.session.active.lock().await = Some(Active {
            identifier: super::DEFAULT_IDENTIFIER.into(),
            session_id: session_id.into(),
        });
    }

    #[test]
    fn timeouts_round_up_and_stay_in_range() {
        assert_eq!(session_seconds(Duration::from_secs(900)).unwrap(), 900);
        assert_eq!(session_seconds(Duration::from_millis(1)).unwrap(), 1);
        assert_eq!(session_seconds(Duration::from_millis(1200)).unwrap(), 2);
        assert_eq!(
            session_seconds(Duration::from_secs(28_800)).unwrap(),
            28_800
        );
        assert!(matches!(
            session_seconds(Duration::ZERO),
            Err(Error::Timeout(0))
        ));
        assert!(matches!(
            session_seconds(Duration::from_secs(28_801)),
            Err(Error::Timeout(28_801))
        ));
    }

    #[tokio::test]
    async fn close_without_a_session_makes_no_call() {
        // No replies: any call would fail the test.
        let interpreter = replaying(vec![]);
        interpreter.close().await.expect("first close");
        interpreter.close().await.expect("second close");
        assert!(interpreter.session_id().await.is_none());
    }

    #[tokio::test]
    async fn a_refused_stop_keeps_the_session_for_a_retry() {
        let interpreter = replaying(vec![(500, None, "{}")]);
        set_session(&interpreter, "sess-1").await;
        assert!(interpreter.close().await.is_err());
        assert_eq!(interpreter.session_id().await.as_deref(), Some("sess-1"));
    }

    #[tokio::test]
    async fn a_session_aws_reports_gone_counts_as_stopped() {
        let interpreter = replaying(vec![(
            400,
            Some("ResourceNotFoundException"),
            r#"{"message":"gone"}"#,
        )]);
        set_session(&interpreter, "sess-2").await;
        interpreter.close().await.expect("not found is stopped");
        assert!(interpreter.session_id().await.is_none());
    }

    #[tokio::test]
    async fn a_stop_of_an_already_terminated_session_counts_as_stopped() {
        let interpreter = replaying(vec![(
            409,
            Some("ConflictException"),
            r#"{"message":"Session already terminated"}"#,
        )]);
        set_session(&interpreter, "sess-5").await;
        interpreter
            .close()
            .await
            .expect("already terminated is stopped");
        assert!(interpreter.session_id().await.is_none());
    }

    #[tokio::test]
    async fn an_ended_session_clears_the_slot_so_the_next_call_starts_one() {
        // The invoke fails as not found; the slot must then be empty.
        let interpreter = replaying(vec![(
            400,
            Some("ResourceNotFoundException"),
            r#"{"message":"gone"}"#,
        )]);
        set_session(&interpreter, "sess-3").await;
        let error = interpreter
            .execute(Language::Python, "print(1)")
            .await
            .expect_err("the session ended");
        assert!(matches!(error, Error::SessionEnded), "got {error:?}");
        assert!(interpreter.session_id().await.is_none());
    }

    #[tokio::test]
    async fn a_session_reported_not_active_clears_the_slot() {
        let interpreter = replaying(vec![(
            400,
            Some("ValidationException"),
            r#"{"message":"Code interpreter session abc is not active","reason":null}"#,
        )]);
        set_session(&interpreter, "sess-4").await;
        let error = interpreter
            .execute(Language::Python, "print(1)")
            .await
            .expect_err("the session is not active");
        assert!(matches!(error, Error::SessionEnded), "got {error:?}");
        assert!(interpreter.session_id().await.is_none());
    }

    #[tokio::test]
    async fn debug_omits_the_session_id() {
        let interpreter = replaying(vec![]);
        set_session(&interpreter, "sess-debug-42").await;
        let text = format!("{interpreter:?}");
        assert!(text.contains("CodeInterpreter"));
        assert!(
            !text.contains("sess-debug-42"),
            "debug shows the id: {text}"
        );
    }

    /// An answer that starts and then never finishes: the execution timeout ends the
    /// call, and the session stays in the slot for the next call.
    #[tokio::test]
    async fn a_run_that_never_finishes_hits_the_execution_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = [0u8; 8192];
                let _ = stream.read(&mut request).await;
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-type: application/vnd.amazon.eventstream\r\ntransfer-encoding: chunked\r\n\r\n",
                    )
                    .await;
                held.push(stream);
            }
        });
        let config = SdkConfig::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new("us-east-1"))
            .endpoint_url(format!("http://127.0.0.1:{port}"))
            .credentials_provider(SharedCredentialsProvider::new(Credentials::new(
                "test", "test", None, None, "test",
            )))
            .retry_config(RetryConfig::disabled())
            .build();
        let interpreter = CodeInterpreter::new(&config)
            .aws_call_timeout(Duration::from_secs(5))
            .execution_timeout(Duration::from_millis(300));
        set_session(&interpreter, "sess-21").await;
        let error = interpreter
            .execute_command("sleep 100")
            .await
            .expect_err("the run should time out");
        assert!(matches!(error, Error::ExecutionTimeout(_)), "{error:?}");
        assert_eq!(interpreter.session_id().await.as_deref(), Some("sess-21"));
    }

    /// Out-of-range timeouts fail before any AWS call: the replay has no answers.
    #[tokio::test]
    async fn timeouts_are_checked_before_any_aws_call() {
        let zero = replaying(vec![]).aws_call_timeout(Duration::ZERO);
        assert!(matches!(
            zero.execute_command("ls").await,
            Err(Error::InvalidInput(_))
        ));
        let endless = replaying(vec![]).execution_timeout(Duration::MAX);
        assert!(matches!(
            endless.execute_command("ls").await,
            Err(Error::InvalidInput(_))
        ));
    }
}
