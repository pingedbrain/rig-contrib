//! The run core the invocation paths share: starting a run, loading the
//! session and building the agent request, saving the finished turn, and the
//! logs and limits around them. The paths differ only in how they answer,
//! which is why this module does not produce answers itself.

use std::fmt::Display;
use std::sync::Arc;
use std::time::Duration;

use axum::http::HeaderMap;
use rig_agent::agent::{AgentRunner, PromptResponse};
use rig_core::message::Message;
use rig_memory::recent::{Recent, view};
use tokio::sync::OwnedSemaphorePermit;

use crate::app::{AgentCoreApp, Inner, SESSION_HEADER};
use crate::busy::BusyGuard;
use crate::history::{HistoryError, Retained, is_summary, summarize};

pub(crate) const BUSY: &str = "the agent is busy; try again shortly";
pub(crate) const LOAD_FAILED: &str = "the conversation could not be loaded";
pub(crate) const RUN_FAILED: &str = "the agent run failed";

/// The session the caller names in the session header, when it names one.
pub(crate) fn session_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get(SESSION_HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// A run the app has accepted: its session and prompt, its span, and the slot
/// and busy guard that count it against the app's limits and `/ping`.
pub(crate) struct Run {
    pub(crate) session: String,
    pub(crate) prompt: String,
    pub(crate) span: tracing::Span,
    pub(crate) slot: Option<OwnedSemaphorePermit>,
    pub(crate) busy: BusyGuard,
}

/// Start a run, or `None` when the app is at its concurrency cap. Checked
/// before the session is loaded, so a refused run never touches the agent or
/// the history.
pub(crate) fn start_run(
    app: &AgentCoreApp,
    headers: &HeaderMap,
    session: String,
    prompt: String,
) -> Option<Run> {
    // Held until the run ends, however it ends.
    let slot = match &app.inner.slots {
        None => None,
        Some(slots) => Some(Arc::clone(slots).try_acquire_owned().ok()?),
    };
    // Open for the whole run, however it ends. Opened after the slot, so a
    // refused run does not flip the status.
    let busy = app.track_task();
    // The invocation is the agent run AgentCore Evaluations looks for: an
    // `invoke_agent` span (Rig adopts it as the run's span, so it makes none
    // of its own), with the prompt and the answer when content is recorded.
    let agent_name = app.inner.agent.name().unwrap_or("agent").to_owned();
    let span = tracing::info_span!(
        target: "rig_agentcore",
        "agentcore.invocation",
        otel.name = %format!("invoke_agent {agent_name}"),
        otel.kind = "server",
        agentcore.session_id = %session,
        gen_ai.operation.name = "invoke_agent",
        gen_ai.agent.name = %agent_name,
        gen_ai.task.input = tracing::field::Empty,
        gen_ai.task.output = tracing::field::Empty,
        agentcore.invocation.user_prompt = tracing::field::Empty,
        agentcore.invocation.agent_response = tracing::field::Empty,
    );
    if app.inner.records_invocation_content() {
        span.record("gen_ai.task.input", prompt.as_str());
        span.record("agentcore.invocation.user_prompt", prompt.as_str());
    }
    // Without an OpenTelemetry layer there is nothing to continue: fine.
    let _ = rig_otel::continue_trace(&span, headers, &session);
    Some(Run {
        session,
        prompt,
        span,
        slot,
        busy,
    })
}

/// Why a run stopped before the agent was called. Each path answers it in
/// its own way.
pub(crate) enum Stop {
    /// The session's history could not be loaded.
    Load,
    /// `max_run_duration` passed while the history was loading.
    Timeout,
}

/// The agent request for `prompt`, carrying the session's history and the
/// content setting. Loading the history is bounded by `deadline` and logged
/// when it fails.
pub(crate) async fn prepare(
    inner: &Inner,
    session: &str,
    prompt: String,
    deadline: Option<tokio::time::Instant>,
) -> Result<AgentRunner, Stop> {
    let history = match within(deadline, history_of(inner, session)).await {
        Ok(Ok(history)) => history,
        Ok(Err(failure)) => {
            tracing::warn!(target: "rig_agentcore", error = %logged(inner.records_invocation_content(), "store_error", &failure), "could not load the conversation");
            return Err(Stop::Load);
        }
        Err(_) => {
            log_timeout(inner.max_run);
            return Err(Stop::Timeout);
        }
    };
    let request = inner.agent.prompt(prompt).history(history);
    Ok(match inner.runner_content() {
        Some(record) => request.record_content_telemetry(record),
        None => request,
    })
}

/// The session's conversation as a request sends it: the newest messages
/// the window keeps, after a summary when the history has grown past the
/// summarizing trigger.
async fn history_of(inner: &Inner, session: &str) -> Result<Vec<Message>, HistoryError> {
    let mut messages = inner.history.load(session).await?;
    if let Some(summarizing) = &inner.summarizing
        && messages.len() > summarizing.trigger_messages
        && let Some(summarized) = summarize(
            inner.history.as_ref(),
            summarizing,
            session,
            &messages,
            inner.records_invocation_content(),
        )
        .await
    {
        messages = summarized;
    }
    // The summary, when the session has one, goes first; the window applies to
    // the messages after it, so a narrow window cannot drop it.
    let mut sent = Vec::new();
    let rest = match messages.split_first() {
        Some((first, rest)) if inner.summarizing.is_some() && is_summary(first) => {
            sent.push((**first).clone());
            rest
        }
        _ => messages.as_slice(),
    };
    sent.extend(
        view(rest, inner.window.as_ref())
            .iter()
            .map(|message| (**message).clone()),
    );
    Ok(sent)
}

/// Saves a finished run's turn and records its answer on the invocation span.
/// Returns the answer. Called only for a run that finished: a run that was
/// stopped is dropped before this, so its turn is not kept.
pub(crate) async fn finish(inner: &Inner, session: &str, response: PromptResponse) -> String {
    let answer = response.output();
    save(inner, session, response.messages).await;
    record_answer(inner.records_invocation_content(), &answer);
    answer
}

/// Add a finished run to its session. A save that fails is logged, not
/// reported: the answer was already produced.
async fn save(inner: &Inner, session: &str, messages: Vec<Message>) {
    // With a summarizer, the window trims the session only down to its newest
    // 2 * trigger messages, so a summary (kept first) is not dropped while it
    // is still needed, and a failing summarizer cannot grow the session forever.
    let floor = inner.summarizing.as_ref().map_or(0, |summarizing| {
        summarizing.trigger_messages.saturating_mul(2)
    });
    let retained = Retained {
        window: inner.window.as_ref(),
        floor,
    };
    let window: &dyn Recent = match inner.summarizing {
        Some(_) => &retained,
        None => inner.window.as_ref(),
    };
    if let Err(failure) = inner.history.append(session, messages, window).await {
        tracing::warn!(target: "rig_agentcore", error = %logged(inner.records_invocation_content(), "store_error", &failure), "could not save the conversation");
    }
}

/// Logs a run the agent failed. Its error text is logged only with
/// `record_content`, as [`logged`] describes.
pub(crate) fn agent_failed(inner: &Inner, failure: &dyn Display) {
    tracing::warn!(target: "rig_agentcore", error = %logged(inner.records_invocation_content(), "run_failed", failure), "agent run failed");
}

/// Logs a run that passed `max_run_duration`.
pub(crate) fn log_timeout(max: Option<Duration>) {
    tracing::warn!(target: "rig_agentcore", max = ?max, "agent run took too long");
}

/// The deadline for an invocation's run, from the start of the invocation.
pub(crate) fn deadline_of(max: Option<Duration>) -> Option<tokio::time::Instant> {
    max.map(|max| tokio::time::Instant::now() + max)
}

/// `future`, stopped at `deadline` when there is one.
pub(crate) async fn within<F: std::future::Future>(
    deadline: Option<tokio::time::Instant>,
    future: F,
) -> Result<F::Output, tokio::time::error::Elapsed> {
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, future).await,
        None => Ok(future.await),
    }
}

pub(crate) fn timeout_text(max: Option<Duration>) -> String {
    match max {
        Some(max) => format!("the agent run took longer than {max:?}"),
        None => "the agent run took too long".to_owned(),
    }
}

/// What a log line says about a failure. A provider's error text can echo the
/// prompt, so it is logged only with `record_content`; otherwise its kind is.
pub(crate) fn logged(record_content: bool, kind: &'static str, failure: &dyn Display) -> String {
    if record_content {
        failure.to_string()
    } else {
        kind.to_owned()
    }
}

/// Record the agent's answer on the invocation span, the current one.
fn record_answer(record_content: bool, answer: &str) {
    if record_content {
        let span = tracing::Span::current();
        span.record("gen_ai.task.output", answer);
        span.record("agentcore.invocation.agent_response", answer);
    }
}
