//! The run driver, and the pure [`Mapper`] from Rig's stream items to AG-UI
//! events. The mapper has no I/O: it takes items and returns events, so the
//! ordering rules are checked where they are decided.

use std::collections::{BTreeMap, HashSet};
use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::response::sse::Event as SseEvent;
use futures::{Stream, StreamExt};
use rig_agent::agent::{
    AgentHook, DispatchAction, DispatchEvent, HookContext, MultiTurnStreamItem,
};
use rig_agent::completion::PromptError;
use rig_core::effect::EffectKind;
use rig_core::error::{ErrorKind, ErrorReport};
use rig_core::message::ToolName;
use rig_core::message::ToolResultContent;
use rig_core::streaming::{Item, Part, PartKind, StreamEvent};
use rig_core::tool::{DynamicTool, ToolExecutionError, ToolOutput};
use rig_core::wasm_compat::WasmBoxedFuture;
use tokio::sync::OwnedSemaphorePermit;
use tokio::time::Instant;

use crate::PROTOCOL_VERSION;
use crate::input::{FrontendTool, Plan};
use crate::server::Source;
use crate::wire::{Event, Outcome};

/// What the run driver needs from the server, shared by every run.
pub(crate) struct Shared {
    pub(crate) source: Source,
    pub(crate) max_run: Duration,
    pub(crate) reasoning: bool,
}

/// Reported for a backend call with no output when the run stopped for
/// a frontend tool. Worded with care: a call that ran and produced no output
/// also gets it.
const NOT_RUN: &str = "No result was reported: the run stopped for a frontend tool first, so this call most likely did not run.";

/// A call the run started and has not answered yet.
#[derive(Debug)]
struct Call {
    id: String,
    name: String,
}

/// Turns Rig's stream items into AG-UI events, and keeps the bookkeeping the
/// ordering rules need: which messages, reasoning spans and calls are open,
/// and which calls wait for an answer.
#[derive(Debug)]
pub(crate) struct Mapper {
    thread_id: String,
    run_id: String,
    reasoning: bool,
    minted: u64,
    /// The names of the frontend tools of this run. Only their calls can be
    /// left for the client to answer.
    frontend: HashSet<String>,
    /// The text message of the current model turn, the parent of its calls.
    turn_message: Option<String>,
    /// Whether text was streamed since the last tool result.
    text_since_result: bool,
    texts: BTreeMap<Part, String>,
    reasonings: BTreeMap<Part, String>,
    /// Calls started and not yet answered, in start order.
    started: Vec<Call>,
    /// Output of backend calls as Rig reports it while the batch runs, by
    /// call id and item index. A batch that stops keeps these answers.
    outputs: BTreeMap<String, Vec<(usize, String)>>,
}

impl Mapper {
    /// A mapper for one run. `reasoning` turns reasoning parts into events;
    /// `frontend` names the tools the client runs.
    pub(crate) fn new(
        thread_id: &str,
        run_id: &str,
        reasoning: bool,
        frontend: HashSet<String>,
    ) -> Self {
        Self {
            thread_id: thread_id.to_owned(),
            run_id: run_id.to_owned(),
            reasoning,
            minted: 0,
            frontend,
            turn_message: None,
            text_since_result: false,
            texts: BTreeMap::new(),
            reasonings: BTreeMap::new(),
            started: Vec::new(),
            outputs: BTreeMap::new(),
        }
    }

    /// The first event of every run.
    pub(crate) fn started(&self) -> Event {
        Event::RunStarted {
            thread_id: self.thread_id.clone(),
            run_id: self.run_id.clone(),
            protocol_version: PROTOCOL_VERSION,
        }
    }

    fn mint(&mut self) -> String {
        self.minted += 1;
        format!("{}-{}", self.run_id, self.minted)
    }

    /// Events for one Rig stream item.
    pub(crate) fn on(&mut self, item: &MultiTurnStreamItem) -> Vec<Event> {
        let mut out = Vec::new();
        match item {
            MultiTurnStreamItem::StreamAssistantItem(Item::Event(event)) => {
                self.on_provider(event, &mut out);
            }
            MultiTurnStreamItem::ToolCall { tool_call } => {
                let id = tool_call.id.to_string();
                let name = tool_call.function.name.to_string();
                let args = serde_json::to_string(&tool_call.function.arguments)
                    .unwrap_or_else(|_| "{}".to_owned());
                out.push(Event::ToolCallStart {
                    tool_call_id: id.clone(),
                    tool_call_name: name.clone(),
                    parent_message_id: self.turn_message.clone(),
                });
                out.push(Event::ToolCallArgs {
                    tool_call_id: id.clone(),
                    delta: args,
                });
                out.push(Event::ToolCallEnd {
                    tool_call_id: id.clone(),
                });
                self.started.push(Call { id, name });
            }
            MultiTurnStreamItem::ToolResultItem {
                tool_result,
                index,
                count: _,
            } => {
                // Held, not sent: a batch that stops reports these answers
                // through `frontend_stop`. A finished batch sends its
                // committed `ToolResult` instead.
                let text = render(&tool_result.content);
                self.outputs
                    .entry(tool_result.call.to_string())
                    .or_default()
                    .push((*index, text));
            }
            MultiTurnStreamItem::ToolResult { tool_result } => {
                let id = tool_result.call.to_string();
                let content = render(&tool_result.content);
                self.started.retain(|call| call.id != id);
                self.outputs.remove(&id);
                let message_id = self.mint();
                out.push(Event::ToolCallResult {
                    message_id,
                    tool_call_id: id,
                    content,
                    role: "tool",
                });
                self.text_since_result = false;
                // The batch is answered: the next turn starts without a parent
                // until its own text arrives.
                self.turn_message = None;
            }
            // A turn's calls follow its completion, so the parent is kept until
            // the batch is answered (see `ToolResult` above).
            MultiTurnStreamItem::CompletionCall(_) => {}
            MultiTurnStreamItem::ModelTurnRetried { turn } => {
                tracing::warn!(turn, "a model turn was rejected by a hook and retried");
            }
            MultiTurnStreamItem::FinalResponse(response) => {
                let text = response.output();
                if !self.text_since_result && !text.is_empty() {
                    // Structured output arrives here, not as streamed text.
                    let id = self.mint();
                    out.push(Event::TextMessageStart {
                        message_id: id.clone(),
                        role: "assistant",
                    });
                    out.push(Event::TextMessageContent {
                        message_id: id.clone(),
                        delta: text,
                    });
                    out.push(Event::TextMessageEnd { message_id: id });
                }
            }
            // Execution progress is not part of the AG-UI 1.0 mapping in v1.
            _ => {}
        }
        out
    }

    fn on_provider(&mut self, event: &StreamEvent, out: &mut Vec<Event>) {
        match event {
            StreamEvent::Start { part, kind, .. } => match kind {
                PartKind::Text => {
                    let id = self.mint();
                    self.texts.insert(*part, id.clone());
                    self.turn_message = Some(id.clone());
                    out.push(Event::TextMessageStart {
                        message_id: id,
                        role: "assistant",
                    });
                }
                PartKind::Reasoning if self.reasoning => {
                    let id = self.mint();
                    self.reasonings.insert(*part, id.clone());
                    out.push(Event::ReasoningStart {
                        message_id: id.clone(),
                    });
                    out.push(Event::ReasoningMessageStart {
                        message_id: id,
                        role: "reasoning",
                    });
                }
                PartKind::Image => {
                    tracing::warn!(
                        "an image in the model reply is not sent over AG-UI 1.0; dropped"
                    );
                }
                _ => {}
            },
            StreamEvent::Text { part, text } => {
                if let (false, Some(id)) = (text.is_empty(), self.texts.get(part)) {
                    self.text_since_result = true;
                    out.push(Event::TextMessageContent {
                        message_id: id.clone(),
                        delta: text.clone(),
                    });
                }
            }
            StreamEvent::Reasoning { part, text } => {
                if let (false, Some(id)) = (text.is_empty(), self.reasonings.get(part)) {
                    out.push(Event::ReasoningMessageContent {
                        message_id: id.clone(),
                        delta: text.clone(),
                    });
                }
            }
            // A call's id is known only at its commit, so calls are emitted
            // from the committed item instead.
            StreamEvent::Arguments { .. } => {}
            StreamEvent::End { part, .. } => {
                if let Some(id) = self.texts.remove(part) {
                    out.push(Event::TextMessageEnd { message_id: id });
                }
                if let Some(id) = self.reasonings.remove(part) {
                    out.push(Event::ReasoningMessageEnd {
                        message_id: id.clone(),
                    });
                    out.push(Event::ReasoningEnd { message_id: id });
                }
            }
        }
    }

    /// The run stopped for a frontend tool. Every backend call still waiting
    /// gets a result: the output it settled with, or `NOT_RUN` when it never
    /// ran. Returns those results, and the frontend calls the client must
    /// answer, in start order. Nothing else is left open for the client.
    pub(crate) fn frontend_stop(&mut self) -> (Vec<Event>, Vec<String>) {
        let mut out = Vec::new();
        let mut pending = Vec::new();
        for call in std::mem::take(&mut self.started) {
            if self.frontend.contains(&call.name) {
                pending.push(call.id);
                continue;
            }
            let mut items = self.outputs.remove(&call.id).unwrap_or_default();
            items.sort_by_key(|(index, _)| *index);
            let content = if items.is_empty() {
                NOT_RUN.to_owned()
            } else {
                items
                    .into_iter()
                    .map(|(_, text)| text)
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let message_id = self.mint();
            out.push(Event::ToolCallResult {
                message_id,
                tool_call_id: call.id,
                content,
                role: "tool",
            });
        }
        (out, pending)
    }

    /// Closes what is open, then ends the run with `outcome`.
    pub(crate) fn finish(&mut self, outcome: Outcome) -> Vec<Event> {
        let mut out = self.close_open();
        out.push(Event::RunFinished {
            thread_id: self.thread_id.clone(),
            run_id: self.run_id.clone(),
            outcome,
        });
        out
    }

    /// Closes what is open, then ends the run with an error.
    pub(crate) fn fail(&mut self, code: &'static str, message: String) -> Vec<Event> {
        let mut out = self.close_open();
        out.push(Event::RunError { message, code });
        out
    }

    fn close_open(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        for (_, id) in std::mem::take(&mut self.texts) {
            out.push(Event::TextMessageEnd { message_id: id });
        }
        for (_, id) in std::mem::take(&mut self.reasonings) {
            out.push(Event::ReasoningMessageEnd {
                message_id: id.clone(),
            });
            out.push(Event::ReasoningEnd { message_id: id });
        }
        out
    }
}

/// The text of a tool's output. Images are dropped: AG-UI 1.0 tool results are text.
fn render(content: &[ToolResultContent]) -> String {
    content
        .iter()
        .filter_map(|item| match item {
            ToolResultContent::Text(text) => Some(text.text.clone()),
            ToolResultContent::Json { value } => Some(value.to_string()),
            ToolResultContent::Image(_) => {
                tracing::warn!("an image tool result is not sent over AG-UI 1.0; dropped");
                None
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Denies the dispatch of a frontend tool. Rig then stops the run before the
/// tool's body, without a result. The flag tells the driver why.
struct FrontendHook {
    names: Arc<HashSet<String>>,
    stopped: Arc<AtomicBool>,
}

impl AgentHook for FrontendHook {
    async fn on_dispatch(&self, _ctx: &HookContext, event: DispatchEvent<'_>) -> DispatchAction {
        if let EffectKind::ToolCall { name, .. } = event.kind
            && self.names.contains(name)
        {
            self.stopped.store(true, Ordering::SeqCst);
            return DispatchAction::Deny(ErrorReport::new(
                ErrorKind::Cancelled,
                "a frontend tool waits for the client",
            ));
        }
        DispatchAction::Proceed
    }
}

/// The body of a frontend tool proxy. It never runs: the hook denies the
/// call first. It is an error, so a missing hook cannot pass a fake answer.
fn frontend_body(
    _arguments: serde_json::Value,
) -> WasmBoxedFuture<'static, Result<ToolOutput, ToolExecutionError>> {
    Box::pin(async {
        Err(ToolExecutionError::refused(
            "a frontend tool runs in the client, not in the agent",
        ))
    })
}

/// A Rig tool that stands for a frontend tool of this run.
fn proxy(tool: &FrontendTool) -> Option<DynamicTool> {
    let name = ToolName::new(tool.name.clone()).ok()?;
    Some(DynamicTool::new(
        name,
        tool.description.clone(),
        tool.parameters.clone(),
        frontend_body,
    ))
}

/// The client's tools that can run in this run: a name a backend tool
/// already has is ignored, as is a repeated name and a name Rig cannot use.
/// Each drop is logged.
fn accepted(
    tools: Vec<FrontendTool>,
    backend: &HashSet<String>,
    run_id: &str,
) -> Vec<FrontendTool> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for tool in tools {
        if backend.contains(&tool.name) {
            tracing::warn!(run = run_id, tool = %crate::input::clip(&tool.name), "a frontend tool has a backend tool's name; ignored");
        } else if seen.contains(&tool.name) {
            tracing::warn!(run = run_id, tool = %crate::input::clip(&tool.name), "a frontend tool name is listed twice; the second is ignored");
        } else if ToolName::new(tool.name.clone()).is_err() {
            tracing::warn!(run = run_id, tool = %crate::input::clip(&tool.name), "a frontend tool has an empty name; ignored");
        } else {
            seen.insert(tool.name.clone());
            out.push(tool);
        }
    }
    out
}

/// Ends a run's span as `disconnected` when the stream is dropped before a
/// run ending was recorded.
struct OutcomeGuard {
    span: tracing::Span,
    recorded: bool,
}

impl OutcomeGuard {
    fn record(&mut self, outcome: &'static str) {
        self.span.record("ag_ui.outcome", outcome);
        self.recorded = true;
    }
}

impl Drop for OutcomeGuard {
    fn drop(&mut self) {
        if !self.recorded {
            self.span.record("ag_ui.outcome", "disconnected");
        }
    }
}

/// The message and code for a failed run. The provider's own text is never
/// sent: its status decides the message.
pub(crate) fn failure(error: &PromptError) -> (&'static str, String) {
    if let PromptError::MaxTurns { max_turns, .. } = error {
        return (
            "max_turns",
            if *max_turns <= 1 {
                "The agent reached its turn limit (1); agents with tools usually need AgentBuilder::default_max_turns(n) with n >= 2.".to_owned()
            } else {
                format!(
                    "The agent reached its turn limit ({max_turns}); raise AgentBuilder::default_max_turns above {max_turns} if the task needs more steps."
                )
            },
        );
    }
    let (status, retryable) = match error {
        PromptError::Provider(provider) => (
            error.provider_response_status().map(|s| s.as_u16()),
            provider.is_retryable(),
        ),
        PromptError::Report(report) => (
            report
                .http_status
                .or(error.provider_response_status().map(|s| s.as_u16())),
            report.retryable,
        ),
        _ => (None, false),
    };
    let (code, message) = match status {
        Some(429) => (
            "rate_limited",
            "The model provider is rate limiting this agent; try again in a moment.",
        ),
        Some(401 | 403) => (
            "provider_auth",
            "The model provider rejected this agent's credentials.",
        ),
        Some(500..=599) => (
            "provider_unavailable",
            "The model provider is unavailable right now; try again shortly.",
        ),
        Some(_) => (
            "provider_rejected",
            "The model provider rejected the request.",
        ),
        None if retryable => (
            "provider_unavailable",
            "The model provider could not be reached; try again shortly.",
        ),
        None => ("run_failed", "The agent run failed."),
    };
    (code, message.to_owned())
}

/// The event stream of one run. It holds the concurrency slot until it is
/// dropped, so a run that ends or is abandoned frees its slot.
pub(crate) fn run(
    shared: Arc<Shared>,
    plan: Plan,
    permit: OwnedSemaphorePermit,
    span: tracing::Span,
) -> impl Stream<Item = Result<SseEvent, Infallible>> + Send {
    async_stream::stream! {
        let _permit = permit;
        let Plan { thread_id, run_id, history, prompt, documents, frontend } = plan;
        let mut guard = OutcomeGuard { span: span.clone(), recorded: false };
        let tools = run_tools(&shared.source, frontend, &run_id);
        let names: HashSet<String> = tools.iter().map(|tool| tool.name.clone()).collect();
        let mut mapper = Mapper::new(&thread_id, &run_id, shared.reasoning, names.clone());
        yield sse(&mapper.started());

        let Some(prompt) = prompt else {
            // Nothing to answer: the run is empty and calls no model.
            for event in mapper.finish(Outcome::Success { pending_tool_call_ids: None }) {
                yield sse(&event);
            }
            guard.record("success");
            return;
        };

        let agent = match &shared.source {
            Source::Fixed(agent) => agent.clone(),
            Source::Factory { build, .. } => {
                let proxies: Vec<DynamicTool> = tools.iter().filter_map(proxy).collect();
                (build)(proxies)
            }
        };
        let mut runner = agent
            .prompt(prompt)
            .history(history)
            .documents(documents);
        let stopped = Arc::new(AtomicBool::new(false));
        if !names.is_empty() {
            // One call at a time: when a frontend call stops the batch, no
            // backend call is in flight, so every backend output is known.
            runner = runner
                .tool_concurrency(1)
                .add_hook(FrontendHook {
                    names: Arc::new(names),
                    stopped: Arc::clone(&stopped),
                });
        }
        let mut stream = runner.stream();
        let deadline = Instant::now() + shared.max_run;

        let ending: Ending = loop {
            match tokio::time::timeout_at(deadline, stream.next()).await {
                Err(_elapsed) => {
                    tracing::warn!(parent: &span, max = ?shared.max_run, "an AG-UI run reached its time limit");
                    break Ending::Cancelled;
                }
                Ok(None) => {
                    if stopped.load(Ordering::SeqCst) {
                        break Ending::Pending;
                    }
                    break Ending::Failed("no_answer", "The agent ended without an answer.".to_owned());
                }
                Ok(Some(Ok(item))) => {
                    let last = matches!(item, MultiTurnStreamItem::FinalResponse(_));
                    for event in mapper.on(&item) {
                        yield sse(&event);
                    }
                    if last {
                        break Ending::Answered;
                    }
                }
                Ok(Some(Err(error))) => break error_ending(&error, &stopped),
            }
        };
        // The model connection is no longer needed: close it before the
        // terminal events, not when this stream is dropped.
        drop(stream);

        for event in finish_run(ending, &mut mapper, &mut guard, &span) {
            yield sse(&event);
        }
    }
}

/// The tools of the client that this run may use. A fixed server takes none;
/// a factory server takes the ones `accepted` keeps.
fn run_tools(source: &Source, frontend: Vec<FrontendTool>, run_id: &str) -> Vec<FrontendTool> {
    match source {
        Source::Fixed(_) => {
            if !frontend.is_empty() {
                tracing::debug!(run = %run_id, "frontend tools are ignored: the server was built with AgUiServer::new");
            }
            Vec::new()
        }
        Source::Factory { backend, .. } => accepted(frontend, backend, run_id),
    }
}

/// How a run ends when its stream reports an error. A cancellation is a
/// frontend stop only when our hook made it; any other is a plain cancel.
fn error_ending(error: &PromptError, stopped: &AtomicBool) -> Ending {
    if matches!(error, PromptError::Cancelled { .. }) {
        // Stopped by our frontend hook, or by some other hook:
        // only the first is a frontend stop.
        return if stopped.load(Ordering::SeqCst) {
            Ending::Pending
        } else {
            Ending::Cancelled
        };
    }
    let (code, message) = failure(error);
    Ending::Failed(code, message)
}

/// The terminal events of a run: what is open is closed, then the run ends
/// as `ending` says. Records the run's outcome on the span guard.
fn finish_run(
    ending: Ending,
    mapper: &mut Mapper,
    guard: &mut OutcomeGuard,
    span: &tracing::Span,
) -> Vec<Event> {
    match ending {
        Ending::Answered => {
            guard.record("success");
            mapper.finish(Outcome::Success {
                pending_tool_call_ids: None,
            })
        }
        Ending::Pending => {
            let (mut events, pending) = mapper.frontend_stop();
            guard.record("pending_tools");
            events.extend(mapper.finish(Outcome::Success {
                pending_tool_call_ids: (!pending.is_empty()).then_some(pending),
            }));
            events
        }
        Ending::Cancelled => {
            guard.record("cancelled");
            mapper.finish(Outcome::Cancelled)
        }
        Ending::Failed(code, message) => {
            tracing::warn!(parent: span, code, "an AG-UI run failed");
            guard.record("error");
            mapper.fail(code, message)
        }
    }
}

/// How a run ended, before its terminal event is built.
enum Ending {
    Answered,
    Pending,
    Cancelled,
    Failed(&'static str, String),
}

fn sse(event: &Event) -> Result<SseEvent, Infallible> {
    Ok(SseEvent::default().data(event.to_json()))
}

#[cfg(test)]
mod tests;
