//! A Rig agent as an A2A agent executor.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use a2a::{
    A2AError, Artifact, Message, Part, Role, StreamResponse, Task, TaskArtifactUpdateEvent, TaskId,
    TaskState, TaskStatus, TaskStatusUpdateEvent, new_message_id,
};
use a2a_server::{AgentExecutor, ExecutorContext, ServiceParams};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures::StreamExt;
use futures::stream::{AbortHandle, Abortable, BoxStream};
use rig_agent::Agent;
use rig_agent::agent::MultiTurnStreamItem;
use rig_agent::completion::{PromptError, StructuredOutputError};
use rig_core::message::{AssistantContent, DocumentSourceKind, MimeType};
use rig_core::streaming::{Item, StreamEvent};
use rig_core::wasm_compat::{WasmBoxedFuture, WasmCompatSend, WasmCompatSync};
use rig_memory::AsyncStore;
use rig_memory::recent::{Recent, TokenBudget, view};

use crate::history::{
    DEFAULT_HISTORY_TOKENS, DEFAULT_MAX_CONTEXTS, HistoryStore, InMemory, Persistent,
    valid_context_id,
};
use crate::parts::user_message;

/// The id of the text artifact each task's reply streams into.
const RESPONSE_ARTIFACT: &str = "response";

/// The reason a run gives when it stops for taking too long.
const TIMED_OUT: &str = "The agent run took longer than allowed.";

/// How many tasks run at once by default; more are rejected as busy.
pub const DEFAULT_MAX_CONCURRENT_TASKS: usize = 32;
/// How long one run may take by default before it is stopped.
pub const DEFAULT_MAX_RUN_DURATION: Duration = Duration::from_secs(600);

type Running = Arc<Mutex<HashMap<TaskId, AbortHandle>>>;

tokio::task_local! {
    /// The extensions the current run's request activated, set around each
    /// poll of the run so tools and hooks running inside it can read them.
    static ACTIVATED: Arc<[String]>;
}

/// The declared A2A extensions the request of the current agent run
/// activated, sorted and without repeats.
///
/// Call it from a tool or a hook while an A2A run answers a request. The list
/// holds only the URIs the server declares with
/// [`A2aServer::extension`](crate::A2aServer::extension); an activated URI the
/// server does not declare is left out. It is empty when the request activated
/// none, and outside an A2A run.
///
/// The list is task-local. It is visible only on the task that polls the
/// run. A tool that moves its work to `tokio::spawn`, `spawn_blocking` or
/// another thread sees an empty list there. Read the list before spawning.
///
/// ```
/// let activated: Vec<String> = rig_a2a::activated_extensions();
/// assert!(activated.is_empty());
/// ```
#[must_use]
pub fn activated_extensions() -> Vec<String> {
    ACTIVATED
        .try_with(|activated| activated.to_vec())
        .unwrap_or_default()
}

/// The declared extensions a request activated, from its service params (the
/// headers the SDK passes on, keyed in lowercase).
fn activated_from(params: &ServiceParams, declared: &[String]) -> Arc<[String]> {
    crate::server::activated_in(
        params
            .get(crate::server::EXTENSIONS_HEADER.as_str())
            .into_iter()
            .flatten()
            .map(String::as_str),
        declared,
    )
    .into()
}

/// A typed run, erased: the agent, the prompt and the history in; the answer
/// as JSON and the run's transcript out, or what to tell the caller. `Send`
/// and `Sync` because the A2A server shares the executor across tasks.
type TypedAnswer = Arc<
    dyn Fn(
            Agent,
            rig_core::message::Message,
            Vec<rig_core::message::Message>,
        ) -> WasmBoxedFuture<
            'static,
            Result<(serde_json::Value, Vec<rig_core::message::Message>), String>,
        > + Send
        + Sync,
>;

/// A Rig [`Agent`] as an A2A [`AgentExecutor`].
///
/// Each execution prompts the agent with the incoming message and the history
/// of its `contextId`, streams the reply's text into one artifact, and ends the
/// task completed, failed, or rejected when a part has no Rig content kind or
/// the `contextId` is not 1 to 128 ASCII letters, digits, `-` or `_`. A
/// completed run's messages join the context's history; see
/// [`history_store`](Self::history_store) and
/// [`history_window`](Self::history_window) for where it lives and how much
/// of it the model sees. Cancelling a task drops its run.
///
/// Every task spends model tokens, so an executor bounds them: at most
/// [`max_concurrent_tasks`](Self::max_concurrent_tasks) run at once (more are
/// rejected as busy, before any model call) and each stops after
/// [`max_run_duration`](Self::max_run_duration).
#[derive(Clone)]
pub struct A2aExecutor {
    agent: Agent,
    history: Arc<dyn HistoryStore>,
    window: Arc<dyn Recent>,
    running: Running,
    slots: Arc<tokio::sync::Semaphore>,
    max_run: Duration,
    typed: Option<TypedAnswer>,
    /// The extensions the server declares; set by `A2aServer`.
    declared: Arc<[String]>,
}

impl A2aExecutor {
    /// An executor that answers every task with `agent`, keeping
    /// conversations in memory.
    pub fn new(agent: Agent) -> Self {
        Self {
            agent,
            history: Arc::new(InMemory::new(DEFAULT_MAX_CONTEXTS)),
            window: Arc::new(TokenBudget::new(DEFAULT_HISTORY_TOKENS)),
            running: Arc::default(),
            slots: Arc::new(tokio::sync::Semaphore::new(DEFAULT_MAX_CONCURRENT_TASKS)),
            max_run: DEFAULT_MAX_RUN_DURATION,
            typed: None,
            declared: Arc::from(Vec::new()),
        }
    }

    /// The executor with `declared` as the extensions a run may see as
    /// activated.
    pub(crate) fn declaring(mut self, declared: Arc<[String]>) -> Self {
        self.declared = declared;
        self
    }

    /// Answer every task with a `T`, as one JSON data part: the agent runs
    /// as [`Agent::prompt_typed`] does (with the conversation's history, and
    /// two retries when the model's JSON does not parse as `T`). Use it to
    /// serve an extractor or any agent whose callers want data, not prose.
    #[must_use]
    pub fn typed<T>(mut self) -> Self
    where
        T: schemars::JsonSchema
            + serde::de::DeserializeOwned
            + serde::Serialize
            + WasmCompatSend
            + WasmCompatSync
            + 'static,
    {
        self.typed = Some(Arc::new(|agent, prompt, history| {
            Box::pin(async move {
                let response = agent
                    .prompt_typed::<T>(prompt)
                    .history(history)
                    .retries(2)
                    .await
                    .map_err(|error| {
                        let reason = match &error {
                            StructuredOutputError::Prompt(prompt) => status_message(prompt),
                            _ => "not a structured answer",
                        };
                        tracing::warn!(
                            kind = "run_failed",
                            reason = reason,
                            "A2A typed task failed"
                        );
                        match &error {
                            StructuredOutputError::Prompt(prompt) => {
                                failure_message(prompt).into_owned()
                            }
                            _ => "The agent could not produce a structured answer.".to_owned(),
                        }
                    })?;
                let value =
                    serde_json::to_value(&response.output).map_err(|error| error.to_string())?;
                Ok((value, response.messages))
            })
        }));
        self
    }

    /// Run at most `max` tasks at once (at least one); a task beyond that is
    /// rejected as busy before it reaches the model. Defaults to
    /// [`DEFAULT_MAX_CONCURRENT_TASKS`].
    #[must_use]
    pub fn max_concurrent_tasks(mut self, max: usize) -> Self {
        self.slots = Arc::new(tokio::sync::Semaphore::new(max.max(1)));
        self
    }

    /// Stop a run that takes longer than `max`, failing its task. Defaults to
    /// [`DEFAULT_MAX_RUN_DURATION`].
    #[must_use]
    pub fn max_run_duration(mut self, max: Duration) -> Self {
        self.max_run = max;
        self
    }

    /// Keep conversations in memory, at most `max` of them (at least one);
    /// the oldest one started is forgotten first. This is the default, with
    /// [`DEFAULT_MAX_CONTEXTS`]; it replaces a [`history_store`](Self::history_store).
    #[must_use]
    #[doc(alias = "max_sessions")]
    pub fn max_contexts(mut self, max: usize) -> Self {
        self.history = Arc::new(InMemory::new(max));
        self
    }

    /// Keep conversations in `store`, one session log per `contextId`, so
    /// they survive restarts and several servers can share them: any
    /// [`rig_memory`] store, such as `rig_memory::DirStore` (feature `fs`)
    /// or the `rig-sqlite` and `rig-postgres` stores. Two servers saving one
    /// conversation at once do not lose either turn.
    #[must_use]
    pub fn history_store<S>(mut self, store: S) -> Self
    where
        S: AsyncStore + WasmCompatSend + WasmCompatSync + 'static,
    {
        self.history = Arc::new(Persistent(store));
        self
    }

    /// Which newest messages of a conversation each request sends the
    /// model, such as `rig_memory::recent::TokenBudget::new(8_000)` or
    /// `LastMessages(20)`. Defaults to [`DEFAULT_HISTORY_TOKENS`] tokens. A
    /// tool result is never sent without its call.
    #[must_use]
    pub fn history_window(mut self, window: impl Recent + 'static) -> Self {
        self.window = Arc::new(window);
        self
    }
}

impl AgentExecutor for A2aExecutor {
    fn execute(
        &self,
        ctx: ExecutorContext,
    ) -> BoxStream<'static, Result<StreamResponse, A2AError>> {
        let (handle, registration) = AbortHandle::new_pair();
        lock(&self.running).insert(ctx.task_id.clone(), handle);
        let registered = Registered {
            running: Arc::clone(&self.running),
            task_id: ctx.task_id.clone(),
        };
        let run = run(self.clone(), ctx, registered);
        Abortable::new(run, registration).boxed()
    }

    fn cancel(&self, ctx: ExecutorContext) -> BoxStream<'static, Result<StreamResponse, A2AError>> {
        if let Some(handle) = lock(&self.running).remove(&ctx.task_id) {
            handle.abort();
        }
        let ids = Ids {
            task: ctx.task_id,
            context: ctx.context_id,
        };
        futures::stream::iter([Ok(ids.status(TaskState::Canceled, None))]).boxed()
    }
}

/// Unregisters a task's abort handle when its run is dropped.
struct Registered {
    running: Running,
    task_id: TaskId,
}

impl Drop for Registered {
    fn drop(&mut self) {
        lock(&self.running).remove(&self.task_id);
    }
}

fn run(
    executor: A2aExecutor,
    ctx: ExecutorContext,
    registered: Registered,
) -> impl futures::Stream<Item = Result<StreamResponse, A2AError>> + Send + 'static {
    async_stream::stream! {
        let _registered = registered;
        let activated = activated_from(&ctx.service_params, &executor.declared);
        let ids = Ids {
            task: ctx.task_id,
            context: ctx.context_id,
        };
        // The task's span: the agent's own spans (model calls, tools) nest
        // under it, and it records how the task ended.
        let span = tracing::info_span!(
            "a2a.task",
            otel.kind = "server",
            a2a.task_id = %ids.task,
            a2a.context_id = %ids.context,
            a2a.state = tracing::field::Empty,
        );
        #[cfg(feature = "otel")]
        crate::otel::continue_trace(&span, &ctx.service_params, &ids.context);
        // Held until the run ends, however it ends (an abort drops it too).
        // It must stay a named binding: `_` would drop the permit at once and
        // free the concurrency slot.
        let Admitted { prompt, history, slot: _slot } =
            match admit(&executor, &ids, &span, ctx.message, ctx.stored_task) {
                Ok(admitted) => admitted,
                Err(event) => {
                    yield Ok(event);
                    return;
                }
            };
        yield Ok(StreamResponse::Task(ids.task(TaskState::Working, None, history)));

        let prior = match load_prior(&executor, &ids, &span).await {
            Ok(prior) => prior,
            Err(event) => {
                yield Ok(event);
                return;
            }
        };
        let deadline = tokio::time::Instant::now() + executor.max_run;
        if let Some(typed) = &executor.typed {
            let answer = ACTIVATED.scope(
                Arc::clone(&activated),
                tracing::Instrument::instrument(typed(executor.agent.clone(), prompt, prior), span.clone()),
            );
            match tokio::time::timeout_at(deadline, answer).await {
                Err(_) => {
                    yield Ok(failed(&ids, &span, "failed_timeout", TIMED_OUT));
                }
                Ok(Err(reason)) => {
                    yield Ok(failed(&ids, &span, "failed", reason));
                }
                Ok(Ok((value, messages))) => {
                    save_turn(&executor, &ids.context, &span, messages).await;
                    let mut data = Part::text("");
                    data.content = a2a::PartContent::Data(value);
                    data.media_type = Some("application/json".to_owned());
                    yield Ok(completed(&ids, &span, vec![data]));
                    yield Ok(ids.status(TaskState::Completed, None));
                }
            }
            return;
        }

        let mut stream = span.in_scope(|| executor.agent.prompt(prompt).history(prior).stream());
        let mut streamed = false;
        loop {
            // Each poll runs inside the scope, so a tool the model calls sees
            // the activation. The run itself does not spawn tasks for tools.
            let next = ACTIVATED.scope(Arc::clone(&activated), stream.next());
            let item = match tokio::time::timeout_at(deadline, next).await {
                Ok(Some(item)) => item,
                Ok(None) => break,
                Err(_) => {
                    tracing::warn!(parent: &span, max = ?executor.max_run, "A2A run took too long");
                    yield Ok(failed(&ids, &span, "failed_timeout", TIMED_OUT));
                    return;
                }
            };
            match item {
                Ok(MultiTurnStreamItem::StreamAssistantItem(Item::Event(StreamEvent::Text {
                    text,
                    ..
                }))) => {
                    yield Ok(ids.chunk(text, streamed, false));
                    streamed = true;
                }
                Ok(MultiTurnStreamItem::FinalResponse(response)) => {
                    save_turn(&executor, &ids.context, &span, response.messages.clone()).await;
                    // The final answer replaces the streamed text, which can
                    // include retried turns and text written before tool calls.
                    yield Ok(completed(&ids, &span, answer_parts(&response.output(), &response.content)));
                    yield Ok(ids.status(TaskState::Completed, None));
                    return;
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(parent: &span, kind = "run_failed", reason = status_message(&error), "A2A task failed");
                    yield Ok(failed(&ids, &span, "failed", failure_message(&error).into_owned()));
                    return;
                }
            }
        }
        yield Ok(failed(&ids, &span, "failed", "The agent run ended without an answer."));
    }
}

/// A request that may call the model: its prompt, the history it was
/// accepted with, and the concurrency slot, held until the run ends.
struct Admitted {
    prompt: rig_core::message::Message,
    history: Vec<Message>,
    slot: tokio::sync::OwnedSemaphorePermit,
}

/// Checks a request before any model call. Returns what the run needs, or
/// the one event that ends the task.
fn admit(
    executor: &A2aExecutor,
    ids: &Ids,
    span: &tracing::Span,
    message: Option<Message>,
    stored: Option<Task>,
) -> Result<Admitted, StreamResponse> {
    let Some(message) = message else {
        return Err(failed(ids, span, "failed", "No message to answer."));
    };
    let mut history = stored.and_then(|task| task.history).unwrap_or_default();
    if history.last().map(|last| &last.message_id) != Some(&message.message_id) {
        history.push(message.clone());
    }
    if !valid_context_id(&ids.context) {
        let reason = "contextId must be 1 to 128 ASCII letters, digits, `-` or `_`.";
        return Err(rejected(ids, span, "rejected", reason, history));
    }
    let prompt = match user_message(&message) {
        Ok(prompt) => prompt,
        Err(unsupported) => {
            return Err(rejected(
                ids,
                span,
                "rejected",
                unsupported.to_string(),
                history,
            ));
        }
    };
    let Ok(slot) = Arc::clone(&executor.slots).try_acquire_owned() else {
        let reason = "The agent is busy; try again shortly.";
        return Err(rejected(ids, span, "rejected_busy", reason, history));
    };
    Ok(Admitted {
        prompt,
        history,
        slot,
    })
}

/// The conversation so far, as the model sees it. A store that cannot be
/// read ends the task.
async fn load_prior(
    executor: &A2aExecutor,
    ids: &Ids,
    span: &tracing::Span,
) -> Result<Vec<rig_core::message::Message>, StreamResponse> {
    match executor.history.load(&ids.context).await {
        Ok(messages) => Ok(view(&messages, executor.window.as_ref())
            .iter()
            .map(|message| (**message).clone())
            .collect::<Vec<_>>()),
        Err(_) => {
            tracing::warn!(parent: span, kind = "store_error", "could not load the conversation");
            Err(failed(
                ids,
                span,
                "failed",
                "The conversation could not be loaded.",
            ))
        }
    }
}

/// Saves a finished run's messages to the conversation. The answer stands
/// even if they cannot be saved; the next turn then starts without this one.
async fn save_turn(
    executor: &A2aExecutor,
    context: &str,
    span: &tracing::Span,
    messages: Vec<rig_core::message::Message>,
) {
    if executor.history.append(context, messages).await.is_err() {
        tracing::warn!(parent: span, kind = "store_error", "could not save the conversation");
    }
}

/// The artifact that carries a task's reply. Records the completed state;
/// the caller yields the completed status after it.
fn completed(ids: &Ids, span: &tracing::Span, parts: Vec<Part>) -> StreamResponse {
    span.record("a2a.state", "completed");
    ids.artifact(parts, false, true)
}

/// The event that ends a task as failed, with `text` for the caller.
fn failed(
    ids: &Ids,
    span: &tracing::Span,
    state: &'static str,
    text: impl Into<String>,
) -> StreamResponse {
    span.record("a2a.state", state);
    ids.status(TaskState::Failed, Some(ids.agent_message(text)))
}

/// The event that ends a task as rejected, with its `history` and `text`.
fn rejected(
    ids: &Ids,
    span: &tracing::Span,
    state: &'static str,
    text: impl Into<String>,
    history: Vec<Message>,
) -> StreamResponse {
    span.record("a2a.state", state);
    StreamResponse::Task(ids.task(TaskState::Rejected, Some(ids.agent_message(text)), history))
}

/// The task and context one execution reports on.
struct Ids {
    task: TaskId,
    context: String,
}

impl Ids {
    fn agent_message(&self, text: impl Into<String>) -> Message {
        Message {
            message_id: new_message_id(),
            context_id: Some(self.context.clone()),
            task_id: Some(self.task.clone()),
            role: Role::Agent,
            parts: vec![Part::text(text)],
            metadata: None,
            extensions: None,
            reference_task_ids: None,
        }
    }

    fn task(&self, state: TaskState, message: Option<Message>, history: Vec<Message>) -> Task {
        Task {
            id: self.task.clone(),
            context_id: self.context.clone(),
            status: status(state, message),
            artifacts: None,
            history: Some(history),
            metadata: None,
        }
    }

    fn status(&self, state: TaskState, message: Option<Message>) -> StreamResponse {
        StreamResponse::StatusUpdate(TaskStatusUpdateEvent {
            task_id: self.task.clone(),
            context_id: self.context.clone(),
            status: status(state, message),
            metadata: None,
        })
    }

    /// A piece of text of the response artifact; see [`Self::artifact`].
    fn chunk(&self, text: String, append: bool, last_chunk: bool) -> StreamResponse {
        self.artifact(vec![Part::text(text)], append, last_chunk)
    }

    /// Parts of the response artifact: appended to the parts before them, or
    /// replacing them when `append` is false.
    fn artifact(&self, parts: Vec<Part>, append: bool, last_chunk: bool) -> StreamResponse {
        StreamResponse::ArtifactUpdate(TaskArtifactUpdateEvent {
            task_id: self.task.clone(),
            context_id: self.context.clone(),
            artifact: Artifact {
                artifact_id: RESPONSE_ARTIFACT.to_owned(),
                name: Some(RESPONSE_ARTIFACT.to_owned()),
                description: None,
                parts,
                metadata: None,
                extensions: None,
            },
            append: Some(append),
            last_chunk: Some(last_chunk),
            metadata: None,
        })
    }
}

/// The final answer's parts: its text, then any image the model produced.
fn answer_parts(text: &str, content: &[AssistantContent]) -> Vec<Part> {
    let mut parts = vec![Part::text(text)];
    for item in content {
        let AssistantContent::Image(image) = item else {
            continue;
        };
        let content = match &image.data {
            DocumentSourceKind::Url(url) => a2a::PartContent::Url(url.clone()),
            DocumentSourceKind::Raw(bytes) => a2a::PartContent::Raw(bytes.clone()),
            DocumentSourceKind::Base64(data) => match BASE64.decode(data) {
                Ok(bytes) => a2a::PartContent::Raw(bytes),
                Err(_) => continue,
            },
            // A provider-side file id or nothing: no bytes to send.
            _ => continue,
        };
        let mut part = Part::text("");
        part.content = content;
        part.media_type = image
            .media_type
            .as_ref()
            .map(|kind| kind.to_mime_type().to_owned());
        parts.push(part);
    }
    parts
}

fn status(state: TaskState, message: Option<Message>) -> TaskStatus {
    TaskStatus {
        state,
        message,
        timestamp: Some(chrono::Utc::now()),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the caller is told when a run fails: enough to decide whether to
/// retry, without the provider's own error text (which can name internals).
///
/// A failure arrives as the provider's error from an awaited run, or as its
/// report from a streamed one; both carry the status and whether to retry.
fn failure_message(failure: &PromptError) -> Cow<'static, str> {
    if let PromptError::MaxTurns { max_turns, .. } = failure {
        return Cow::Owned(if *max_turns <= 1 {
            "The agent reached its turn limit (1); agents with tools usually need AgentBuilder::default_max_turns(n) with n >= 2.".to_owned()
        } else {
            format!(
                "The agent reached its turn limit ({max_turns}); raise AgentBuilder::default_max_turns above {max_turns} if the task needs more steps."
            )
        });
    }
    Cow::Borrowed(status_message(failure))
}

fn status_message(failure: &PromptError) -> &'static str {
    let (status, retryable) = match failure {
        PromptError::Provider(provider) => (
            failure
                .provider_response_status()
                .map(|status| status.as_u16()),
            provider.is_retryable(),
        ),
        PromptError::Report(report) => (
            report.http_status.or(report
                .provider_response_status()
                .map(|status| status.as_u16())),
            report.retryable,
        ),
        _ => (None, false),
    };
    match status {
        Some(429) => "The model provider is rate limiting this agent; try again in a moment.",
        Some(401 | 403) => "The model provider rejected this agent's credentials.",
        Some(500..=599) => "The model provider is unavailable right now; try again shortly.",
        Some(_) => "The model provider rejected the request.",
        None if retryable => "The model provider could not be reached; try again shortly.",
        None => "The agent run failed.",
    }
}

#[cfg(test)]
mod tests;
