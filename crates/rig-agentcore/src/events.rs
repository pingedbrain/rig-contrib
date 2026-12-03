//! A run's events: the task that runs the agent and queues each event as a
//! JSON object, and the receiver the two transports read it from. Server-sent
//! events read them as they are; `/ws` turns them into frames.

use std::time::Duration;

use futures::StreamExt;
use rig_agent::agent::MultiTurnStreamItem;
use rig_core::streaming::{Item, StreamEvent};
use serde_json::json;
use tokio::sync::mpsc;
use tracing::Instrument;

use crate::app::{AgentCoreApp, Inner};
use crate::run::{
    LOAD_FAILED, RUN_FAILED, Run, Stop, agent_failed, deadline_of, finish, log_timeout, prepare,
    timeout_text, within,
};

/// The run's events as JSON objects: `{"text": ...}` as the model writes, then
/// `{"response": ...}` with the whole answer, or `{"error": ...}`. The run goes
/// on in a spawned task; the receiver ends when it does.
///
/// A `/ws` run queues its events without a limit, or in a bounded queue when
/// `event_buffer` is set, and it ends when its receiver drops. A `/invocations`
/// stream queues its events without a limit and ignores a receiver that has
/// gone: its run must finish even when the client has gone.
pub(crate) fn spawn_events(app: AgentCoreApp, run: Run, cancel_on_disconnect: bool) -> Events {
    let bound = app.inner.event_buffer.filter(|_| cancel_on_disconnect);
    let (sink, events) = match bound {
        Some(capacity) => {
            let (sender, receiver) = mpsc::channel(capacity);
            let wait = app.inner.send_timeout;
            (Sink::Bounded { sender, wait }, Events::Bounded(receiver))
        }
        None => {
            let (sender, receiver) = mpsc::unbounded_channel();
            (Sink::Unbounded(sender), Events::Unbounded(receiver))
        }
    };
    let span = run.span.clone();
    tokio::spawn(drive(app, run, sink, cancel_on_disconnect).instrument(span));
    events
}

/// The task behind a run's events. It loads the history, runs the agent, and
/// queues each event for the reader; the answer is saved as it is queued.
async fn drive(app: AgentCoreApp, run: Run, sink: Sink, cancel_on_disconnect: bool) {
    let Run {
        session,
        prompt,
        slot: _slot,
        busy: _busy,
        ..
    } = run;
    let inner = &app.inner;
    let deadline = deadline_of(inner.max_run);
    let request = match prepare(inner, &session, prompt, deadline).await {
        Ok(request) => request,
        Err(Stop::Load) => {
            deliver(inner, &sink, json!({"error": LOAD_FAILED}), deadline).await;
            return;
        }
        Err(Stop::Timeout) => {
            sink.offer(json!({"error": timeout_text(inner.max_run)}));
            return;
        }
    };
    let mut agent_run = request.stream();
    loop {
        // Only the agent's run is cancelled when the client goes (and only
        // on /ws). Saving a finished answer is not, so it is always kept.
        let next = if cancel_on_disconnect {
            tokio::select! {
                () = sink.closed() => return,
                next = within(deadline, agent_run.next()) => next,
            }
        } else {
            within(deadline, agent_run.next()).await
        };
        let item = match next {
            Ok(Some(item)) => item,
            Ok(None) => break,
            Err(_) => {
                log_timeout(inner.max_run);
                sink.offer(json!({"error": timeout_text(inner.max_run)}));
                return;
            }
        };
        match item {
            Ok(MultiTurnStreamItem::StreamAssistantItem(Item::Event(StreamEvent::Text {
                text,
                ..
            }))) => {
                // Waits here while a full bounded queue waits for its client.
                if !deliver(inner, &sink, json!({"text": text}), deadline).await {
                    return;
                }
            }
            Ok(MultiTurnStreamItem::FinalResponse(response)) => {
                let answer = finish(inner, &session, response).await;
                deliver(inner, &sink, json!({"response": answer}), deadline).await;
                return;
            }
            Ok(_) => {}
            Err(failure) => {
                agent_failed(inner, &failure);
                deliver(inner, &sink, json!({"error": RUN_FAILED}), deadline).await;
                return;
            }
        }
    }
    deliver(
        inner,
        &sink,
        json!({"error": "the agent run ended without an answer"}),
        deadline,
    )
    .await;
}

/// Why a send gave up before its event was queued.
#[derive(Clone, Copy)]
enum Stall {
    /// The run's `max_run_duration` passed while it waited.
    Deadline,
    /// The bounded queue stayed full for the whole send timeout.
    SendTimeout,
}

/// The producing end of a run's events.
enum Sink {
    /// A `/ws` run with `event_buffer` set: a bounded queue, so the run waits
    /// for a slow client, for at most `wait` per event.
    Bounded {
        sender: mpsc::Sender<serde_json::Value>,
        wait: Duration,
    },
    /// Every other run: an unbounded queue, so the run never waits.
    Unbounded(mpsc::UnboundedSender<serde_json::Value>),
}

impl Sink {
    /// Queue `event`. A full bounded queue makes this wait, which is the
    /// backpressure. The wait ends at `deadline` or after the send timeout,
    /// whichever comes first. A reader that has gone does not fail the send:
    /// the `/ws` run ends through its cancel select, and an `/invocations`
    /// stream's answer is still saved.
    async fn send(
        &self,
        event: serde_json::Value,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<(), Stall> {
        match self {
            Self::Bounded { sender, wait } => {
                match within(deadline, tokio::time::timeout(*wait, sender.send(event))).await {
                    Err(_) => Err(Stall::Deadline),
                    Ok(Err(_)) => Err(Stall::SendTimeout),
                    Ok(Ok(_)) => Ok(()),
                }
            }
            Self::Unbounded(sender) => {
                let _ = sender.send(event);
                Ok(())
            }
        }
    }

    /// Queue `event` if there is room, without waiting. This is the error that
    /// ends a run past its deadline: with a full queue the reader is not
    /// reading, so it would not see the error anyway.
    fn offer(&self, event: serde_json::Value) {
        match self {
            Self::Bounded { sender, .. } => {
                let _ = sender.try_send(event);
            }
            Self::Unbounded(sender) => {
                let _ = sender.send(event);
            }
        }
    }

    /// Resolves when the reader has gone.
    async fn closed(&self) {
        match self {
            Self::Bounded { sender, .. } => sender.closed().await,
            Self::Unbounded(sender) => sender.closed().await,
        }
    }

    fn is_closed(&self) -> bool {
        match self {
            Self::Bounded { sender, .. } => sender.is_closed(),
            Self::Unbounded(sender) => sender.is_closed(),
        }
    }
}

/// Queue `event` for the reader. False when the run must stop: its deadline or
/// send timeout passed while the queue was full.
async fn deliver(
    inner: &Inner,
    sink: &Sink,
    event: serde_json::Value,
    deadline: Option<tokio::time::Instant>,
) -> bool {
    match sink.send(event, deadline).await {
        Ok(()) => true,
        Err(stall) => {
            stalled(inner, sink, stall);
            false
        }
    }
}

/// Logs why a run stopped waiting on its reader. A reader that has gone is
/// not logged: no client is left to be slow.
fn stalled(inner: &Inner, sink: &Sink, stall: Stall) {
    if sink.is_closed() {
        return;
    }
    match stall {
        Stall::Deadline => log_timeout(inner.max_run),
        Stall::SendTimeout => tracing::warn!(
            target: "rig_agentcore",
            wait = ?inner.send_timeout,
            "a /ws client did not read its queued events in time; the run is stopped"
        ),
    }
}

/// The receiving end of a run's events, matching its [`Sink`].
pub(crate) enum Events {
    Bounded(mpsc::Receiver<serde_json::Value>),
    Unbounded(mpsc::UnboundedReceiver<serde_json::Value>),
}

impl Events {
    /// Cancel-safe, as both channel receives are.
    pub(crate) async fn recv(&mut self) -> Option<serde_json::Value> {
        match self {
            Self::Bounded(receiver) => receiver.recv().await,
            Self::Unbounded(receiver) => receiver.recv().await,
        }
    }
}
