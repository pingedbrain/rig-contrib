//! The app builder: [`AgentCoreApp`], its settings, and the constants they
//! default to.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use rig_agent::Agent;
use rig_core::wasm_compat::{WasmCompatSend, WasmCompatSync};
use rig_memory::AsyncStore;
use rig_memory::recent::{Recent, TokenBudget};
use tokio::sync::Semaphore;

use crate::busy::{Busy, BusyGuard};
use crate::history::{HistoryStore, InMemory, Persistent, Summarizing};

/// The header AgentCore Runtime names the session with.
pub const SESSION_HEADER: &str = rig_otel::AGENTCORE_SESSION_HEADER;

/// How many sessions an app keeps by default. AgentCore gives each session
/// its own microVM, so one process usually sees one; this bounds the memory
/// when the app runs elsewhere.
pub const DEFAULT_MAX_SESSIONS: usize = 1000;

/// How many tokens of history a session keeps by default.
pub const DEFAULT_HISTORY_TOKENS: usize = 32_000;

/// The largest `/invocations` body by default, in bytes: the limit Axum's JSON
/// extractor already applied. A larger body gets 413.
pub const DEFAULT_MAX_REQUEST_BYTES: usize = 2 * 1024 * 1024;

/// The queue size for a `/ws` run that opts in with
/// [`AgentCoreApp::event_buffer`]: once that many events wait unread, the run
/// pauses until the client reads.
pub const DEFAULT_EVENT_BUFFER: usize = 256;

/// How long a `/ws` run with a bounded queue waits for room for one event
/// before it stops. Set another with [`AgentCoreApp::send_timeout`].
pub const DEFAULT_SEND_TIMEOUT: Duration = Duration::from_secs(60);

/// A Rig agent served on AgentCore Runtime's HTTP protocol contract.
#[derive(Clone)]
pub struct AgentCoreApp {
    pub(crate) inner: Arc<Inner>,
}

/// The settings every route reads. Shared by the app's clones.
#[derive(Clone)]
pub(crate) struct Inner {
    pub(crate) agent: Agent,
    pub(crate) history: Arc<dyn HistoryStore>,
    pub(crate) window: Arc<dyn Recent>,
    pub(crate) summarizing: Option<Summarizing>,
    pub(crate) record_content: Option<bool>,
    pub(crate) follow_agent_content: bool,
    pub(crate) slots: Option<Arc<Semaphore>>,
    pub(crate) max_run: Option<Duration>,
    pub(crate) max_request_bytes: usize,
    pub(crate) event_buffer: Option<usize>,
    pub(crate) send_timeout: Duration,
    pub(crate) busy: Arc<Busy>,
}

impl Inner {
    /// The value passed to each agent run. `None` leaves the agent's own
    /// setting in place, which only happens with
    /// [`AgentCoreApp::record_content_from_agent`] and no `record_content`.
    /// Otherwise an unset app passes `false`, as in 0.47.x.
    pub(crate) fn runner_content(&self) -> Option<bool> {
        match self.record_content {
            Some(record) => Some(record),
            None if self.follow_agent_content => None,
            None => Some(false),
        }
    }

    /// Whether the invocation span carries prompts and answers. With no
    /// [`AgentCoreApp::record_content`] there is no agent setting to follow
    /// here, so it does not.
    pub(crate) fn records_invocation_content(&self) -> bool {
        self.record_content == Some(true)
    }
}

impl AgentCoreApp {
    /// Serve `agent`.
    pub fn new(agent: Agent) -> Self {
        Self {
            inner: Arc::new(Inner {
                agent,
                history: Arc::new(InMemory::new(DEFAULT_MAX_SESSIONS)),
                window: Arc::new(TokenBudget::new(DEFAULT_HISTORY_TOKENS)),
                summarizing: None,
                record_content: None,
                follow_agent_content: false,
                slots: None,
                max_run: None,
                max_request_bytes: DEFAULT_MAX_REQUEST_BYTES,
                event_buffer: None,
                send_timeout: DEFAULT_SEND_TIMEOUT,
                busy: Busy::new(),
            }),
        }
    }

    /// Keep at most `max` sessions' conversations in memory, forgetting the
    /// oldest. This is the default, with [`DEFAULT_MAX_SESSIONS`]. It replaces
    /// a store set with [`history_store`](Self::history_store).
    #[must_use]
    pub fn max_sessions(self, max: usize) -> Self {
        self.rebuild(|inner| inner.history = Arc::new(InMemory::new(max)))
    }

    /// Keep sessions in `store`, one session log per session id, so they
    /// survive restarts and several apps can share them: any [`rig_memory`]
    /// store, such as `rig_memory::DirStore` (feature `fs`) or the
    /// `rig-sqlite` and `rig-postgres` stores. Any session id works: one that
    /// is 1 to 128 ASCII letters, digits, `-` or `_` names its log as it is,
    /// any other is hashed into a safe log name. Two apps, or concurrent
    /// invocations of one session, saving at once do not lose either turn: a
    /// save that loses a race rereads and retries up to 10 times with a short
    /// jittered backoff. If a save still fails, the invocation's answer is
    /// returned anyway, the failure is logged, and that run's turn is not
    /// persisted, so later invocations do not see it. A load that fails is
    /// reported to the caller as an error, before the agent runs. The store
    /// keeps each session's whole conversation;
    /// [`history_window`](Self::history_window) limits only what an invocation
    /// sends. Replaces the in-memory store set by [`max_sessions`](Self::max_sessions).
    #[must_use]
    pub fn history_store<S>(self, store: S) -> Self
    where
        S: AsyncStore + WasmCompatSend + WasmCompatSync + 'static,
    {
        self.rebuild(|inner| inner.history = Arc::new(Persistent(store)))
    }

    /// Which newest messages of a session each invocation sends the model,
    /// such as `rig_memory::recent::TokenBudget::new(8_000)` or
    /// `LastMessages(20)`. Defaults to [`DEFAULT_HISTORY_TOKENS`] tokens. A
    /// tool result is never sent without its call. An empty window
    /// (`TokenBudget::new(0)`, `LastMessages(0)`) sends no history.
    ///
    /// With [`summarize_history`](Self::summarize_history), the summary is
    /// sent first, and the window limits only the messages after it.
    ///
    /// What the window also does depends on the store. In memory, messages
    /// beyond it are forgotten when a run is saved, so memory stays bounded.
    /// With [`history_store`](Self::history_store), the store keeps the whole
    /// conversation and the window only limits what is sent, so a later,
    /// wider window sees older turns again.
    #[must_use]
    pub fn history_window(self, window: impl Recent + 'static) -> Self {
        self.rebuild(|inner| inner.window = Arc::new(window))
    }

    /// Summarize a session's older history with `summarizer` once the session
    /// holds more than `trigger_messages` messages. The messages before the
    /// newest `keep_recent` are replaced by one summary, which becomes the
    /// session's first message: a user message in rig-memory's compaction frame
    /// ("The conversation history before this point was compacted into the
    /// following summary: <summary>...</summary>"). The newest messages stay
    /// verbatim, and the cut never separates a tool call from its result.
    ///
    /// The summary is always sent first, before the messages the window keeps,
    /// even when the window is narrower than the summary and the kept messages.
    /// In a session this option summarizes, a first message that opens with
    /// rig-memory's summary frame text is treated as the summary, even if a
    /// caller wrote it.
    /// `summarizer` should be an agent without tools: a tool call in its reply
    /// is not used. `trigger_messages` is raised to `keep_recent + 1` when it is
    /// not larger, since a cut needs something older than the kept messages.
    ///
    /// Summarizing runs before the invocation answers. Two concurrent
    /// invocations of one session may both summarize. A summary whose session
    /// changed under it (a concurrent summary, or a refused save to the store)
    /// is skipped and the history is kept, not lost.
    ///
    /// If a summary fails (the summarizer errors or returns no text, or the
    /// store refuses the change), a warning is logged, the session keeps its
    /// history, and the invocation answers as usual. The next invocation tries
    /// again. Without a store, a session whose summaries keep failing keeps at
    /// least its newest `2 * trigger_messages` messages, so memory stays
    /// bounded; older messages are dropped. With
    /// [`history_store`](Self::history_store), the store keeps the whole
    /// conversation as it does without summaries.
    ///
    /// Without a store, the summary is kept in memory with the session. With
    /// [`history_store`](Self::history_store), the summary is written to the
    /// store's log in place of the messages it replaces, which the log keeps in
    /// its history.
    ///
    /// Each attempt is traced as an `agentcore.summarize` span under the
    /// invocation span. It records the messages summarized and kept, the
    /// outcome (`summarized`, `skipped_changed`, `skipped_nothing_older` or
    /// `failed`), and the summarizer's token usage when the provider reports
    /// it. The prompt and the summary text are recorded only with
    /// [`record_content`](Self::record_content), as the other GenAI content is.
    #[must_use]
    pub fn summarize_history(
        self,
        summarizer: Agent,
        keep_recent: usize,
        trigger_messages: usize,
    ) -> Self {
        let trigger_messages = trigger_messages.max(keep_recent.saturating_add(1));
        self.rebuild(|inner| {
            inner.summarizing = Some(Summarizing {
                summarizer,
                keep_recent,
                trigger_messages,
            });
        })
    }

    /// Record prompts and replies on the GenAI spans. AgentCore Evaluations
    /// needs them to judge a session; they put conversation content into your
    /// telemetry.
    ///
    /// Set, this overrides the agent's own
    /// [`record_content_telemetry`](rig_agent::AgentBuilder::record_content_telemetry)
    /// for every invocation, in both directions. Unset, the app passes `false`
    /// to the agent unless [`record_content_from_agent`](Self::record_content_from_agent)
    /// is called. The invocation span (`gen_ai.task.input`, `gen_ai.task.output`
    /// and the `agentcore.invocation.*` fields) has no agent setting to follow,
    /// so it carries content only when this is set to `true`.
    ///
    /// This differs from `rig-ag-ui`, where the agent's setting is the only
    /// switch. Here the app's setting wins over the agent's.
    #[must_use]
    pub fn record_content(self, record: bool) -> Self {
        self.rebuild(|inner| inner.record_content = Some(record))
    }

    /// Let the agent's own
    /// [`record_content_telemetry`](rig_agent::AgentBuilder::record_content_telemetry)
    /// apply when [`record_content`](Self::record_content) is not set. Without
    /// this call an unset app passes `false`, so the agent's setting is ignored.
    /// `record_content` always wins when set.
    #[must_use]
    pub fn record_content_from_agent(self) -> Self {
        self.rebuild(|inner| inner.follow_agent_content = true)
    }

    /// Run at most `max` invocations at once (at least one). An invocation
    /// beyond that gets 429 Too Many Requests before the agent runs; 429 is the
    /// conventional throttle status. Without this there is no cap, which is the
    /// default: AgentCore Runtime gives each session its own microVM. Outside
    /// AgentCore Runtime, a cap around 32 suits most single-process apps.
    ///
    /// A `/invocations` stream whose client disconnects is not cancelled: its
    /// run goes on until it ends or [`max_run_duration`](Self::max_run_duration)
    /// stops it, and it holds its slot until then. A `/ws` client that
    /// disconnects cancels its run. With [`event_buffer`](Self::event_buffer)
    /// set, a `/ws` client that stops reading holds its run, and so its slot,
    /// until it reads again, its socket errors, or the send timeout or
    /// `max_run_duration` stops the run.
    #[must_use]
    pub fn max_concurrent_tasks(self, max: usize) -> Self {
        self.rebuild(|inner| inner.slots = Some(Arc::new(Semaphore::new(max.max(1)))))
    }

    /// Bound the events a `/ws` run holds for its client to `events` (at least
    /// one). Past that, the run waits for the client to read, so the run's
    /// memory stays bounded, and it stops once a send has waited
    /// [`send_timeout`](Self::send_timeout). Without this, a `/ws` run queues
    /// its events without a limit, as in 0.47.x. The bounded queue is planned
    /// to become the default in 0.48 (#98). `/invocations` streams are not
    /// paced by their client, so this does not apply to them.
    #[must_use]
    pub fn event_buffer(self, events: usize) -> Self {
        self.rebuild(|inner| inner.event_buffer = Some(events.max(1)))
    }

    /// How long a `/ws` run waits for room in a full bounded queue, for one
    /// event, before it stops. The run then ends and frees its slot. Defaults
    /// to [`DEFAULT_SEND_TIMEOUT`]. It has no effect without
    /// [`event_buffer`](Self::event_buffer), and it applies whether or not
    /// `max_run_duration` is set.
    #[must_use]
    pub fn send_timeout(self, timeout: Duration) -> Self {
        self.rebuild(|inner| inner.send_timeout = timeout)
    }

    /// Stop an invocation that runs longer than `max`, counting the summarizing
    /// step that can run before it. A stopped invocation answers 504 Gateway
    /// Timeout (or an `{"error"}` event when streaming), and its turn is not
    /// added to the session. Without this there is no limit, which is the
    /// default. Outside AgentCore Runtime, ten minutes suits most agents.
    #[must_use]
    pub fn max_run_duration(self, max: Duration) -> Self {
        self.rebuild(|inner| inner.max_run = Some(max))
    }

    /// Refuse an `/invocations` body larger than `bytes` with 413 Payload Too
    /// Large, before it is parsed. The same bound applies to a `/ws` message:
    /// a larger one gets an error frame and the connection closes. Defaults to
    /// [`DEFAULT_MAX_REQUEST_BYTES`].
    #[must_use]
    pub fn max_request_bytes(self, bytes: usize) -> Self {
        self.rebuild(|inner| inner.max_request_bytes = bytes)
    }

    /// Mark background work as open until the returned guard drops. While any
    /// guard is alive, `/ping` answers `HealthyBusy`, so AgentCore Runtime keeps
    /// the session running; once they are all dropped it answers `Healthy`
    /// again. Use it for work that outlives an invocation, such as a task the
    /// app starts on its own.
    pub fn track_task(&self) -> BusyGuard {
        Busy::open(&self.inner.busy)
    }

    /// Run `future` on the Tokio runtime as background work. `/ping` answers
    /// `HealthyBusy` until it finishes, or until its task is aborted. Dropping
    /// the returned handle does not stop the task. Call it on a running Tokio
    /// runtime, as for [`tokio::spawn`].
    ///
    /// ```no_run
    /// # async fn run(app: &rig_agentcore::AgentCoreApp) {
    /// app.spawn_task(async {
    ///     // Work that outlives the invocation that started it.
    /// });
    /// # }
    /// ```
    pub fn spawn_task<F>(&self, future: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let guard = self.track_task();
        tokio::spawn(async move {
            let _guard = guard;
            future.await
        })
    }

    fn rebuild(self, change: impl FnOnce(&mut Inner)) -> Self {
        let mut inner = Arc::try_unwrap(self.inner).unwrap_or_else(|shared| (*shared).clone());
        change(&mut inner);
        Self {
            inner: Arc::new(inner),
        }
    }
}
