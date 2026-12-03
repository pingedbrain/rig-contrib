//! Agents that pass the work to each other.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rig_agent::Agent;
use rig_agent::agent::{
    AgentHook, AgentRunner, HookContext, OutcomeAction, OutcomeEvent, PromptResponse,
};
use rig_agent::completion::PromptError;
use rig_core::completion::{AssistantContent, Usage};
use rig_core::tool::{Tool, ToolContext, ToolExecutionError};
use rig_core::wasm_compat::{WasmBoxedFuture, WasmBoxedStream, WasmCompatSend, WasmCompatSync};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tracing::Instrument;

use crate::BuildError;
use crate::checkpoint::{CheckpointError, Checkpoints, Journal, Saving};
use crate::events::{Emit, events, stream_agent};
use crate::human::{Clock, Question, answer};
use crate::node::{Meter, Node, NodeError, NodeIo, NodeOutput, in_conversation, turn_budget};
use crate::run_common::{instrumented, load_saved, millis, nested_saving, saving_for};

/// The model calls one agent's run may make unless the swarm or graph sets
/// another number.
pub(crate) const DEFAULT_MAX_TURNS: usize = 8;

/// The name of the tool a swarm gives each of its agents.
pub const HANDOFF_TOOL: &str = "handoff_to_agent";

/// The name of the tool a swarm that [allows questions](SwarmBuilder::allow_questions)
/// gives its agents.
pub const ASK_TOOL: &str = "ask_human";

/// A team of agents that pass the work to each other.
///
/// The run starts with the [entry](SwarmBuilder::entry) agent. Each agent
/// sees the task, who worked on it before, what they shared and what they
/// wrote and read before handing off, and the other agents it can hand off
/// to; it either answers, which ends the run with that answer, or calls
/// [`handoff_to_agent`](HANDOFF_TOOL), which ends its turn and starts the
/// agent it named. Every agent run starts with a fresh conversation: the
/// earlier agents' work reaches the next one as text in its prompt, not as
/// messages it made itself. The text and tool results of an agent that hands
/// off are forwarded to the next agent, so secrets in tool output reach it
/// too; the forwarded work is cut to a fixed budget, oldest first.
///
/// Cloning is cheap; clones share the agents.
#[derive(Clone)]
pub struct Swarm {
    inner: Arc<Inner>,
}

struct Inner {
    members: Vec<Arc<Member>>,
    /// The member the run starts with, one of `members`.
    entry: Arc<Member>,
    max_handoffs: usize,
    max_turns: usize,
    execution_timeout: Duration,
    agent_timeout: Duration,
    repetition: Option<Repetition>,
    questions: bool,
    checkpoints: Option<Checkpoints>,
}

struct Member {
    name: String,
    description: Option<String>,
    agent: Agent,
}

#[derive(Clone, Copy)]
struct Repetition {
    window: usize,
    min_unique: usize,
}

/// Builds a [`Swarm`].
#[must_use]
pub struct SwarmBuilder {
    agents: Vec<Agent>,
    entry: Option<String>,
    max_handoffs: usize,
    max_turns: usize,
    execution_timeout: Duration,
    agent_timeout: Duration,
    repetition: Option<Repetition>,
    questions: bool,
    checkpoints: Option<Checkpoints>,
}

impl Swarm {
    /// Start building a swarm.
    pub fn builder() -> SwarmBuilder {
        SwarmBuilder {
            agents: Vec::new(),
            entry: None,
            max_handoffs: 20,
            max_turns: DEFAULT_MAX_TURNS,
            execution_timeout: Duration::from_secs(15 * 60),
            agent_timeout: Duration::from_secs(5 * 60),
            repetition: None,
            questions: false,
            checkpoints: None,
        }
    }
}

impl SwarmBuilder {
    /// Add an agent. It needs a [name](rig_agent::AgentBuilder::name), which
    /// the others hand off to; its description tells them what it is for.
    ///
    /// The swarm adds the [`handoff_to_agent`](HANDOFF_TOOL) tool to the
    /// agent's tool set, which clones of the agent share.
    ///
    /// Each run of the agent gets [`max_turns_per_agent`](SwarmBuilder::max_turns_per_agent)
    /// model calls, or the agent's own
    /// [`default_max_turns`](rig_agent::AgentBuilder::default_max_turns) if
    /// that is higher. Rig's own default of one turn is never used here, so a
    /// refused handoff, or a tool whose result the agent must read, gets its
    /// follow-up answer.
    pub fn agent(mut self, agent: Agent) -> Self {
        self.agents.push(agent);
        self
    }

    /// The agent the run starts with. Defaults to the first one added.
    pub fn entry(mut self, name: impl Into<String>) -> Self {
        self.entry = Some(name.into());
        self
    }

    /// How many handoffs a run may make before it fails. Defaults to 20.
    pub fn max_handoffs(mut self, max_handoffs: usize) -> Self {
        self.max_handoffs = max_handoffs;
        self
    }

    /// How many model calls one agent's run may make, counting the first call
    /// and every follow-up after a tool call. Applies to each agent run; an
    /// agent whose own `default_max_turns` is higher keeps its own. Defaults
    /// to 8; zero fails the build with [`BuildError::ZeroTurns`]. A handoff
    /// ends the run at once, so the budget only has to cover the tool calls an
    /// agent makes before it answers or hands off.
    pub fn max_turns_per_agent(mut self, max_turns: usize) -> Self {
        self.max_turns = max_turns;
        self
    }

    /// How long a whole run may take. Defaults to 15 minutes.
    pub fn execution_timeout(mut self, timeout: Duration) -> Self {
        self.execution_timeout = timeout;
        self
    }

    /// How long one agent's turn may take. Defaults to 5 minutes.
    #[doc(alias = "node_timeout")]
    pub fn agent_timeout(mut self, timeout: Duration) -> Self {
        self.agent_timeout = timeout;
        self
    }

    /// Fail a run whose last `window` turns went to fewer than `min_unique`
    /// distinct agents: two agents passing the work back and forth. Off by
    /// default.
    pub fn detect_repetition(mut self, window: usize, min_unique: usize) -> Self {
        self.repetition = Some(Repetition { window, min_unique });
        self
    }

    /// Give the agents an [`ask_human`](ASK_TOOL) tool, to ask the person
    /// behind a [streamed](Swarm::stream) run for a decision or a fact. The
    /// agent waits for the answer within its turn, and the run's timeouts
    /// stop meanwhile. In a plain run nobody can answer, and the tool says
    /// so to the agent.
    pub fn allow_questions(mut self) -> Self {
        self.questions = true;
        self
    }

    /// Keep the progress of runs started with [`run_as`](Swarm::run_as) or
    /// [`stream_as`](Swarm::stream_as) in `store` (any rig-memory store: a
    /// `DirStore`, a database), so a run that stopped resumes where it was.
    ///
    /// A save before an agent's turn that fails, or a load that fails, ends
    /// the run with [`SwarmFailure::Checkpoint`]. A save that marks the run
    /// finished is logged at `warn` and the run goes on; a resumed run then
    /// repeats the last turn. A tool result or answer that cannot be journaled
    /// is logged the same way, and its tool may run again on resume.
    pub fn checkpoints(
        mut self,
        store: impl rig_memory::AsyncStore + WasmCompatSend + WasmCompatSync + 'static,
    ) -> Self {
        self.checkpoints = Some(Checkpoints::new(store, "swarm"));
        self
    }

    /// Check the agents and give each one the handoff tool, and the
    /// `ask_human` tool when questions are allowed. The handoff tool is added
    /// only when there is more than one agent.
    ///
    /// The tools are added to the agents passed in, not to copies: an agent's
    /// tool set is shared with its clones, so the caller's agents change too.
    /// Tools are never removed. Building a second swarm from the same agents
    /// adds the tools again, which replaces the registration of the same name
    /// and logs a warning. So an agent keeps `ask_human` from an earlier swarm
    /// that allowed questions, and a single-agent swarm leaves the handoff tool
    /// an earlier swarm added in place. That stale tool stays offered in a
    /// later standalone run, where a call fails because the tool works only
    /// during a swarm run.
    pub fn build(self) -> Result<Swarm, BuildError> {
        if self.agents.is_empty() {
            return Err(BuildError::Empty);
        }
        if self.max_turns == 0 {
            return Err(BuildError::ZeroTurns);
        }
        let mut members: Vec<Member> = Vec::with_capacity(self.agents.len());
        for agent in self.agents {
            let name = agent.name().ok_or(BuildError::UnnamedAgent)?.to_owned();
            if members.iter().any(|member| member.name == name) {
                return Err(BuildError::DuplicateName(name));
            }
            members.push(Member {
                description: agent.description().map(str::to_owned),
                name,
                agent,
            });
        }
        let members: Vec<Arc<Member>> = members.into_iter().map(Arc::new).collect();
        let entry = match &self.entry {
            None => members.first().ok_or(BuildError::Empty)?,
            Some(name) => members
                .iter()
                .find(|member| &member.name == name)
                .ok_or_else(|| BuildError::UnknownName(name.clone()))?,
        }
        .clone();
        // Shared with the caller's clones of each agent; see `build`.
        for member in &members {
            if members.len() > 1 {
                member.agent.tool_server_handle().add_tool(HandoffTool);
            }
            if self.questions {
                member.agent.tool_server_handle().add_tool(AskTool);
            }
        }
        Ok(Swarm {
            inner: Arc::new(Inner {
                members,
                entry,
                max_handoffs: self.max_handoffs,
                max_turns: self.max_turns,
                execution_timeout: self.execution_timeout,
                agent_timeout: self.agent_timeout,
                repetition: self.repetition,
                questions: self.questions,
                checkpoints: self.checkpoints,
            }),
        })
    }
}

/// One agent passing the work to another.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Handoff {
    /// The agent that handed off.
    pub from: String,
    /// The agent it handed off to.
    pub to: String,
    /// What it asked the next agent to do.
    pub message: String,
    /// What it shared with the agents after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Value>,
}

/// A swarm run that ended with an answer.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SwarmRun {
    /// The final answer.
    pub answer: String,
    /// The agent that gave it.
    pub agent: String,
    /// Every agent turn, in order, the last one included.
    pub agents: Vec<String>,
    /// Every handoff, in order.
    pub handoffs: Vec<Handoff>,
    /// The model tokens all the agents spent.
    pub usage: Usage,
    /// How long the run took.
    pub elapsed: Duration,
}

/// A swarm run that ended without an answer, with what happened before.
#[derive(Debug, thiserror::Error)]
#[error("{reason}")]
#[non_exhaustive]
pub struct SwarmError {
    /// Why the run stopped.
    pub reason: SwarmFailure,
    /// Every agent turn, in order, the failed one included.
    pub agents: Vec<String>,
    /// Every handoff, in order.
    pub handoffs: Vec<Handoff>,
    /// The model tokens all the agents spent.
    pub usage: Usage,
}

/// Why a swarm run stopped without an answer.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SwarmFailure {
    /// An agent's run failed.
    #[error("agent {agent:?} failed: {source}")]
    Agent {
        /// The agent.
        agent: String,
        /// Its run's error.
        #[source]
        source: Box<PromptError>,
    },
    /// An agent's turn, or the whole run, ran out of time.
    #[error("agent {agent:?} did not finish in time")]
    Timeout {
        /// The agent whose turn was cut short.
        agent: String,
    },
    /// The agents handed off more times than [`SwarmBuilder::max_handoffs`].
    #[error("the swarm reached its limit of {limit} handoffs")]
    MaxHandoffs {
        /// The limit.
        limit: usize,
    },
    /// The checkpoint could not be read or written.
    #[error("checkpoint: {error}")]
    Checkpoint {
        /// What went wrong.
        #[source]
        error: CheckpointError,
    },
    /// The work kept bouncing among a few agents; see
    /// [`SwarmBuilder::detect_repetition`].
    #[error("the last {window} turns went to only {unique} agents")]
    Repetitive {
        /// How many recent turns were checked.
        window: usize,
        /// How many distinct agents they went to.
        unique: usize,
    },
}

/// What a [streamed](Swarm::stream) swarm run reports, as it happens.
#[derive(Debug)]
#[non_exhaustive]
pub enum SwarmEvent {
    /// An agent's turn started.
    AgentStarted {
        /// The agent.
        agent: String,
    },
    /// Text an agent's model wrote. A turn that ends in a handoff may write
    /// some before calling the tool; the final answer is the last turn's.
    Text {
        /// The agent.
        agent: String,
        /// The new text.
        text: String,
    },
    /// The run resumed from its checkpoint: the first event of a resumed
    /// [`stream_as`](Swarm::stream_as) run.
    Resumed {
        /// The agent whose turn starts the resumed run.
        agent: String,
        /// The handoffs made before the run stopped.
        handoffs: usize,
    },
    /// An agent passed the work on.
    Handoff(Handoff),
    /// An agent asks a person; it waits for the [answer](Question::answer),
    /// and the run's timeouts stop meanwhile. See [`SwarmBuilder::allow_questions`].
    Question(Question),
    /// The run ended: the last event. Boxed, so the many text events stay small.
    Finished(Box<Result<SwarmRun, SwarmError>>),
}

/// What a run has done so far.
#[derive(Default, Clone, Serialize, Deserialize)]
struct Trail {
    agents: Vec<String>,
    handoffs: Vec<Handoff>,
    shared: Vec<(String, Value)>,
    /// What each agent that handed off wrote and read in its turn, in order.
    #[serde(default)]
    work: Vec<(String, Vec<String>)>,
    usage: Usage,
}

/// A run's checkpoint: what it did, and whose turn is next.
#[derive(Serialize, Deserialize)]
struct Saved {
    task: String,
    finished: bool,
    /// The answer, once finished.
    #[serde(default)]
    answer: Option<String>,
    /// The agent whose turn comes next.
    current: String,
    message: Option<String>,
    trail: Trail,
    active_ms: u64,
    elapsed_ms: u64,
}

impl Trail {
    fn fail(self, reason: SwarmFailure) -> SwarmError {
        SwarmError {
            reason,
            agents: self.agents,
            handoffs: self.handoffs,
            usage: self.usage,
        }
    }
}

/// The span a swarm run is in. Its totals are recorded when the run ends:
/// tokens under `swarm.usage.*` (not `gen_ai.usage.*`, which the model calls
/// under it carry, so backends do not count them twice).
fn run_span(entry: &str, run_id: Option<&str>) -> tracing::Span {
    tracing::info_span!(
        "swarm.run",
        swarm.entry = %entry,
        swarm.run_id = run_id,
        swarm.agent = tracing::field::Empty,
        swarm.handoffs = tracing::field::Empty,
        swarm.usage.input_tokens = tracing::field::Empty,
        swarm.usage.output_tokens = tracing::field::Empty,
        otel.status_code = tracing::field::Empty,
        error.type = tracing::field::Empty,
    )
}

/// Record how a run ended on its span.
fn record_outcome(span: &tracing::Span, outcome: &Result<SwarmRun, SwarmError>) {
    let (handoffs, usage) = match outcome {
        Ok(run) => (run.handoffs.len(), run.usage),
        Err(error) => (error.handoffs.len(), error.usage),
    };
    span.record("swarm.handoffs", handoffs);
    if let Some(tokens) = usage.input_tokens {
        span.record("swarm.usage.input_tokens", tokens);
    }
    if let Some(tokens) = usage.output_tokens {
        span.record("swarm.usage.output_tokens", tokens);
    }
    match outcome {
        Ok(run) => {
            span.record("swarm.agent", run.agent.as_str());
        }
        Err(error) => {
            span.record("otel.status_code", "ERROR");
            span.record("error.type", error.reason.kind());
        }
    }
}

impl SwarmFailure {
    /// A short, stable name for the failure, for `error.type`.
    fn kind(&self) -> &'static str {
        match self {
            Self::Agent { .. } => "agent_failed",
            Self::Timeout { .. } => "timeout",
            Self::MaxHandoffs { .. } => "max_handoffs",
            Self::Repetitive { .. } => "repetitive_handoffs",
            Self::Checkpoint { .. } => "checkpoint",
        }
    }
}

impl Swarm {
    /// Run the swarm on `task` until an agent answers.
    pub async fn run(&self, task: impl Into<String>) -> Result<SwarmRun, SwarmError> {
        instrumented(
            run_span(&self.inner.entry.name, None),
            self.run_task(task.into(), None, false, None),
            record_outcome,
        )
        .await
    }

    /// Run the swarm as run `run_id`: resume it from its last checkpoint if
    /// it has one and did not finish, or else start it on `task`. Progress
    /// is saved before every turn, so a run that stopped (the process
    /// restarted, an agent failed) carries on with the turn it was on. Each
    /// turn keeps a journal of its tool results (answers to `ask_human`
    /// included), so a turn run again replays them rather than running the
    /// tools twice.
    ///
    /// Needs [`checkpoints`](SwarmBuilder::checkpoints); without them it is
    /// [`run`](Self::run). A `run_id` is 1-128 of `[A-Za-z0-9_-]`.
    pub async fn run_as(
        &self,
        run_id: &str,
        task: impl Into<String>,
    ) -> Result<SwarmRun, SwarmError> {
        instrumented(
            run_span(&self.inner.entry.name, Some(run_id)),
            self.run_task(
                task.into(),
                saving_for(self.inner.checkpoints.as_ref(), Some(run_id)),
                false,
                None,
            ),
            record_outcome,
        )
        .await
    }

    /// Run the swarm on `task`, reporting each turn, the text its model
    /// writes and each handoff as they happen, and the outcome last.
    ///
    /// The run makes progress only while the stream is polled, and stops
    /// when the stream is dropped.
    ///
    /// ```no_run
    /// # async fn show(swarm: rig_multiagent::Swarm) {
    /// use futures::StreamExt;
    /// use rig_multiagent::SwarmEvent;
    ///
    /// let mut events = swarm.stream("Fix the flaky test");
    /// while let Some(event) = events.next().await {
    ///     match event {
    ///         SwarmEvent::AgentStarted { agent } => println!("\n[{agent}]"),
    ///         SwarmEvent::Text { text, .. } => print!("{text}"),
    ///         SwarmEvent::Handoff(handoff) => println!("\n-> {}", handoff.to),
    ///         SwarmEvent::Finished(outcome) => println!("\n{outcome:?}"),
    ///         _ => {}
    ///     }
    /// }
    /// # }
    /// ```
    pub fn stream(&self, task: impl Into<String>) -> WasmBoxedStream<'_, SwarmEvent> {
        self.stream_events(task.into(), None)
    }

    /// [`stream`](Self::stream) as run `run_id`, resuming it as
    /// [`run_as`](Self::run_as) does. A resumed run starts with
    /// [`SwarmEvent::Resumed`].
    pub fn stream_as<'a>(
        &'a self,
        run_id: &'a str,
        task: impl Into<String>,
    ) -> WasmBoxedStream<'a, SwarmEvent> {
        self.stream_events(task.into(), Some(run_id))
    }

    fn stream_events<'a>(
        &'a self,
        task: String,
        run_id: Option<&'a str>,
    ) -> WasmBoxedStream<'a, SwarmEvent> {
        let span = run_span(&self.inner.entry.name, run_id);
        events(
            move |sender| async move {
                let emit = move |event| {
                    let _ = sender.send(event);
                };
                let saving = saving_for(self.inner.checkpoints.as_ref(), run_id);
                instrumented(
                    span,
                    self.run_task(task, saving, false, Some(&emit)),
                    record_outcome,
                )
                .await
            },
            |outcome| SwarmEvent::Finished(Box::new(outcome)),
        )
    }

    /// Run `task`, resuming from `saving` when it has a checkpoint. A `nested`
    /// run (a graph node) that finished before answers as it did, rather than
    /// starting over: its graph lost track of it.
    async fn run_task(
        &self,
        task: String,
        saving: Option<Saving>,
        nested: bool,
        emit: Option<Emit<'_, SwarmEvent>>,
    ) -> Result<SwarmRun, SwarmError> {
        let started = Instant::now();
        let mut run = match Run::load(&self.inner, task, saving, nested, emit, started).await? {
            Start::Answered(run) => return Ok(run),
            Start::Run(run) => run,
        };
        loop {
            run.save_turn_start().await?;
            run.start_turn()?;
            if let Step::Answered(run) = run.turn().await? {
                return Ok(run);
            }
        }
    }
}

/// Where a swarm run starts: answered by its checkpoint, or to take turns.
enum Start<'a> {
    Answered(SwarmRun),
    Run(Run<'a>),
}

/// What a turn leaves the run to do: end with an answer, or hand off.
enum Step {
    Answered(SwarmRun),
    Handed,
}

/// One swarm run in progress: what it has done, whose turn is next, and
/// where its progress is saved.
struct Run<'a> {
    inner: &'a Inner,
    saving: Option<Saving>,
    emit: Option<Emit<'a, SwarmEvent>>,
    started: Instant,
    /// The time the run counted before the process last stopped.
    before: Duration,
    clock: Clock,
    task: String,
    trail: Trail,
    /// The agent whose turn comes next.
    current: Arc<Member>,
    /// The message of the handoff that brought the run to `current`.
    message: Option<String>,
}

impl<'a> Run<'a> {
    /// Resume the run from its checkpoint, or start it on `task`. A
    /// checkpoint that cannot be read, or names an agent the swarm does not
    /// have, fails the run before any turn runs.
    async fn load(
        inner: &'a Inner,
        task: String,
        saving: Option<Saving>,
        nested: bool,
        emit: Option<Emit<'a, SwarmEvent>>,
        started: Instant,
    ) -> Result<Start<'a>, SwarmError> {
        let saved = match load_saved::<Saved>(saving.as_ref()).await {
            Ok(Some(Saved {
                finished: true,
                answer: Some(answer),
                current,
                trail,
                elapsed_ms,
                ..
            })) if nested => {
                return Ok(Start::Answered(SwarmRun {
                    answer,
                    agent: current,
                    agents: trail.agents,
                    handoffs: trail.handoffs,
                    usage: trail.usage,
                    elapsed: Duration::from_millis(elapsed_ms),
                }));
            }
            Ok(saved) => saved.filter(|saved| !saved.finished),
            Err(error) => return Err(Trail::default().fail(SwarmFailure::Checkpoint { error })),
        };
        let Some(saved) = saved else {
            return Ok(Start::Run(Run {
                inner,
                saving,
                emit,
                started,
                before: Duration::ZERO,
                clock: Clock::resumed(Duration::ZERO),
                task,
                trail: Trail::default(),
                current: Arc::clone(&inner.entry),
                message: None,
            }));
        };
        let Some(current) = inner
            .members
            .iter()
            .find(|member| member.name == saved.current)
            .cloned()
        else {
            let error = CheckpointError::UnknownAgent(saved.current);
            return Err(saved.trail.fail(SwarmFailure::Checkpoint { error }));
        };
        tracing::info!(agent = %saved.current, handoffs = saved.trail.handoffs.len(), "swarm run resumed");
        if let Some(emit) = emit {
            emit(SwarmEvent::Resumed {
                agent: saved.current.clone(),
                handoffs: saved.trail.handoffs.len(),
            });
        }
        Ok(Start::Run(Run {
            inner,
            saving,
            emit,
            started,
            before: Duration::from_millis(saved.elapsed_ms),
            clock: Clock::resumed(Duration::from_millis(saved.active_ms)),
            task: saved.task,
            trail: saved.trail,
            current,
            message: saved.message,
        }))
    }

    /// Save the progress before a turn starts. A failure ends the run.
    async fn save_turn_start(&mut self) -> Result<(), SwarmError> {
        let Some(saving) = &self.saving else {
            return Ok(());
        };
        let saved = self.snapshot(None);
        let result = saving.checkpoints.save(&saving.run_id, &saved).await;
        match result {
            Ok(()) => Ok(()),
            Err(error) => Err(self.fail(SwarmFailure::Checkpoint { error })),
        }
    }

    /// Count the current agent's turn, and stop a run that keeps bouncing
    /// among a few agents.
    fn start_turn(&mut self) -> Result<(), SwarmError> {
        self.trail.agents.push(self.current.name.clone());
        if let Some(Repetition { window, min_unique }) = self.inner.repetition
            && window > 0
            && self.trail.agents.len() >= window
        {
            let recent = self.trail.agents.iter().rev().take(window);
            let unique = recent.collect::<HashSet<_>>().len();
            if unique < min_unique {
                return Err(self.fail(SwarmFailure::Repetitive { window, unique }));
            }
        }
        Ok(())
    }

    /// Take the current agent's turn, then act on how it ended.
    async fn turn(&mut self) -> Result<Step, SwarmError> {
        let member = Arc::clone(&self.current);
        let budget = self.inner.agent_timeout.min(
            self.inner
                .execution_timeout
                .saturating_sub(self.clock.active()),
        );
        let input = turn_input(
            self.inner,
            &member,
            &self.task,
            self.message.as_deref(),
            &self.trail,
        );
        // The turn's tools and hand-off state, shared with the hooks.
        let turn = Arc::new(Turn::new(self.inner, &member));
        let meter = Meter::default();
        let runner = self.runner(&member, input, &turn, &meter).await?;
        let run = self
            .run_agent(&member, &turn, runner)
            .instrument(tracing::info_span!("swarm.agent", swarm.agent = %member.name));
        let outcome = self.clock.within(budget, run).await;
        self.trail.usage += meter.total();
        let handoff = turn.take();
        self.conclude(&member, &turn, outcome, handoff).await
    }

    /// The agent run of a turn: the member's agent with the turn's tools,
    /// the meter, the journal of a resumed run, and the handoff stop.
    async fn runner(
        &mut self,
        member: &Member,
        input: String,
        turn: &Arc<Turn>,
        meter: &Meter,
    ) -> Result<AgentRunner, SwarmError> {
        // Each turn is a conversation of its own: one cache key for it, the
        // same when a resumed run repeats the turn.
        let part = self
            .saving
            .as_ref()
            .map(|saving| saving.part("journal", "turn", self.trail.agents.len()));
        let key = part.as_ref().map(|part| part.run_id.clone());
        let prompt = member
            .agent
            .prompt(input)
            .max_turns(turn_budget(&member.agent, self.inner.max_turns));
        let mut runner = in_conversation(prompt, &member.agent, key)
            .tool_context(ToolContext::new().with_scope(turn.clone()))
            .add_hook(meter.clone());
        if let Some(journal) = part {
            // A resumed turn replays the tools it ran before, answers to
            // ask_human included, rather than running them again.
            match Journal::open(journal).await {
                Ok(journal) => runner = runner.add_hook(journal),
                Err(error) => return Err(self.fail(SwarmFailure::Checkpoint { error })),
            }
        }
        Ok(runner.add_hook(StopOnHandoff(turn.clone())))
    }

    /// Run the agent of a turn. With an emitter, its text is reported as it
    /// is written, and the questions its tools ask are passed on while it
    /// waits for the answers.
    async fn run_agent(
        &self,
        member: &Member,
        turn: &Arc<Turn>,
        runner: AgentRunner,
    ) -> Result<PromptResponse, PromptError> {
        let Some(emit) = self.emit else {
            return runner.run().await;
        };
        emit(SwarmEvent::AgentStarted {
            agent: member.name.clone(),
        });
        let on_text = |text: &str| {
            emit(SwarmEvent::Text {
                agent: member.name.clone(),
                text: text.to_owned(),
            })
        };
        // Questions the agent's tool asks reach the run's reader while the
        // agent waits.
        let (asks, mut asked) = mpsc::unbounded_channel();
        if self.inner.questions {
            *turn.asks() = Some(asks);
        }
        let mut agent = std::pin::pin!(stream_agent(runner, &on_text));
        loop {
            tokio::select! {
                outcome = &mut agent => break outcome,
                Some(question) = asked.recv() => {
                    // The question's text stays out of telemetry, as Rig
                    // keeps prompts out unless content recording is on.
                    tracing::info!(swarm.agent = %question.from(), "human.question");
                    emit(SwarmEvent::Question(question.pausing(&self.clock)));
                }
            }
        }
    }

    /// Act on how a turn ended: a timeout or a failed agent ends the run, a
    /// handoff moves it on, and an answer ends it.
    async fn conclude(
        &mut self,
        member: &Member,
        turn: &Turn,
        outcome: Option<Result<PromptResponse, PromptError>>,
        handoff: Option<(Handoff, Arc<Member>)>,
    ) -> Result<Step, SwarmError> {
        match (outcome, handoff) {
            (None, _) => Err(self.fail(SwarmFailure::Timeout {
                agent: member.name.clone(),
            })),
            (Some(_), Some((handoff, next))) => {
                self.hand_off(turn, handoff, next)?;
                Ok(Step::Handed)
            }
            (Some(Ok(response)), None) => Ok(Step::Answered(self.answer(response).await)),
            (Some(Err(source)), None) => Err(self.fail(SwarmFailure::Agent {
                agent: member.name.clone(),
                source: Box::new(source),
            })),
        }
    }

    /// Move the run on to `next`, the agent the handoff named.
    fn hand_off(
        &mut self,
        turn: &Turn,
        handoff: Handoff,
        next: Arc<Member>,
    ) -> Result<(), SwarmError> {
        if self.trail.handoffs.len() >= self.inner.max_handoffs {
            let limit = self.inner.max_handoffs;
            return Err(self.fail(SwarmFailure::MaxHandoffs { limit }));
        }
        // A span event of the run: where the work went. The message is prompt
        // content, so only its length goes to telemetry.
        tracing::info!(
            swarm.from = %handoff.from,
            swarm.to = %handoff.to,
            swarm.message_chars = handoff.message.chars().count(),
            "swarm.handoff"
        );
        self.current = next;
        if let Some(context) = &handoff.context {
            self.trail
                .shared
                .push((handoff.from.clone(), context.clone()));
        }
        let work = turn.take_work();
        if !work.is_empty() {
            self.trail.work.push((handoff.from.clone(), work));
            trim_trail_work(&mut self.trail.work);
        }
        self.message = Some(handoff.message.clone());
        if let Some(emit) = self.emit {
            emit(SwarmEvent::Handoff(handoff.clone()));
        }
        self.trail.handoffs.push(handoff);
        Ok(())
    }

    /// End the run with the current agent's answer. The finished mark is
    /// saved; a mark that cannot be saved is logged, and the answer stands.
    async fn answer(&mut self, response: PromptResponse) -> SwarmRun {
        if let Some(saving) = &self.saving {
            let saved = self.snapshot(Some(response.output()));
            if saving
                .checkpoints
                .save(&saving.run_id, &saved)
                .await
                .is_err()
            {
                tracing::warn!(
                    target: "rig_multiagent::swarm",
                    kind = "checkpoint",
                    "could not mark the swarm run finished"
                );
            }
        }
        let trail = std::mem::take(&mut self.trail);
        SwarmRun {
            answer: response.output(),
            agent: self.current.name.clone(),
            agents: trail.agents,
            handoffs: trail.handoffs,
            usage: trail.usage,
            elapsed: self.before + self.started.elapsed(),
        }
    }

    /// The run as it stands, for its checkpoint, with `answer` once it has one.
    fn snapshot(&self, answer: Option<String>) -> Saved {
        Saved {
            task: self.task.clone(),
            finished: answer.is_some(),
            answer,
            current: self.current.name.clone(),
            message: self.message.clone(),
            trail: self.trail.clone(),
            active_ms: millis(self.clock.active()),
            elapsed_ms: millis(self.before + self.started.elapsed()),
        }
    }

    /// End the run with `reason`, keeping what it did so far.
    fn fail(&mut self, reason: SwarmFailure) -> SwarmError {
        std::mem::take(&mut self.trail).fail(reason)
    }
}

impl Turn {
    /// A turn of `member`, which can hand off to every other member.
    fn new(inner: &Inner, member: &Member) -> Self {
        Self {
            agent: member.name.clone(),
            others: inner
                .members
                .iter()
                .filter(|other| other.name != member.name)
                .cloned()
                .collect(),
            handoff: Mutex::new(None),
            work: Mutex::new(Vec::new()),
            questions: Mutex::new(None),
        }
    }
}

/// The prompt an agent's turn starts with.
fn turn_input(
    inner: &Inner,
    current: &Member,
    task: &str,
    message: Option<&str>,
    trail: &Trail,
) -> String {
    let members = &inner.members;
    let mut text = String::new();
    if let (Some(message), Some(last)) = (message, trail.handoffs.last()) {
        let _ = write!(text, "Handoff from {}: {message}\n\n", last.from);
    }
    let _ = write!(text, "User request: {task}\n\n");
    let before: &[String] = trail
        .agents
        .split_last()
        .map(|(_, before)| before)
        .unwrap_or_default();
    if !before.is_empty() {
        let _ = write!(
            text,
            "Agents who worked on this so far: {}\n\n",
            before.join(" -> ")
        );
    }
    if !trail.shared.is_empty() {
        text.push_str("Shared by previous agents:\n");
        for (agent, context) in &trail.shared {
            let _ = writeln!(text, "- {agent}: {context}");
        }
        text.push('\n');
    }
    for (agent, work) in &trail.work {
        let _ = writeln!(text, "What {agent} wrote and read before handing off:");
        for line in work {
            let _ = writeln!(text, "{line}");
        }
        text.push('\n');
    }
    let others: Vec<&Member> = members
        .iter()
        .filter(|member| member.name != current.name)
        .map(|member| &**member)
        .collect();
    if !others.is_empty() {
        text.push_str("Other agents you can hand off to:\n");
        for other in others {
            match &other.description {
                Some(description) => {
                    let _ = writeln!(text, "- {}: {description}", other.name);
                }
                None => {
                    let _ = writeln!(text, "- {}", other.name);
                }
            }
        }
        let _ = write!(
            text,
            "\nIf you can complete the user request yourself, answer it: your answer is the \
             final one. Hand off only when another agent must do something you cannot, by \
             calling {HANDOFF_TOOL} with the agent's name and a message saying what it should \
             do; your turn ends there."
        );
    }
    if inner.questions {
        let _ = write!(
            text,
            "\n\nIf you need a decision or a fact only the user has, call {ASK_TOOL} \
             with your question and wait for the answer."
        );
    }
    text.trim_end().to_owned()
}

impl Node for Swarm {
    /// Streams every agent's text, handing-off turns included, and passes on
    /// their questions. In a checkpointed graph run, the swarm keeps its own
    /// progress (in its store, or else the graph's), so a resumed graph
    /// resumes the swarm inside the node too.
    fn run<'a>(
        &'a self,
        input: String,
        io: &'a NodeIo<'a>,
    ) -> WasmBoxedFuture<'a, Result<NodeOutput, NodeError>> {
        Box::pin(async move {
            let saving = nested_saving(io, self.inner.checkpoints.as_ref(), "swarm");
            let emit = |event| match event {
                SwarmEvent::Text { text, .. } => io.text(&text),
                SwarmEvent::Question(question) => io.forward(question),
                _ => {}
            };
            let emit: Option<Emit<'_, SwarmEvent>> = io.is_streaming().then_some(&emit);
            let run = self.run_task(input, saving, true, emit).await?;
            Ok(NodeOutput::new(run.answer).with_usage(run.usage))
        })
    }
}

/// Longest text one entry of the work so far keeps, in bytes. A longer one is
/// cut and marked.
const WORK_LINE_BYTES: usize = 4 * 1024;

/// Most text the work so far keeps across all agents, in bytes. The oldest
/// goes first.
const WORK_TOTAL_BYTES: usize = 32 * 1024;

fn bounded_line(line: String) -> String {
    if line.len() <= WORK_LINE_BYTES {
        return line;
    }
    let mut end = WORK_LINE_BYTES;
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    let mut cut = line;
    cut.truncate(end);
    cut.push_str(" [truncated]");
    cut
}

/// Drops the oldest lines of one turn's work until it fits the total budget.
fn trim_oldest(work: &mut Vec<String>) {
    let mut total: usize = work.iter().map(String::len).sum();
    let dropped = work
        .iter()
        .take_while(|line| {
            let over = total > WORK_TOTAL_BYTES;
            total = total.saturating_sub(line.len());
            over
        })
        .count();
    work.drain(..dropped);
}

/// Drops the oldest lines of the run's work, across agents, until it fits the
/// total budget. An agent left with no lines is dropped too.
fn trim_trail_work(work: &mut Vec<(String, Vec<String>)>) {
    let mut total: usize = work
        .iter()
        .flat_map(|(_, lines)| lines)
        .map(String::len)
        .sum();
    while total > WORK_TOTAL_BYTES {
        let Some((_, lines)) = work.first_mut() else {
            break;
        };
        if lines.is_empty() {
            work.remove(0);
            continue;
        }
        total -= lines.remove(0).len();
        if lines.is_empty() {
            work.remove(0);
        }
    }
}

/// One agent's turn, as the handoff tool and hook see it.
struct Turn {
    agent: String,
    /// The members it can hand off to.
    others: Vec<Arc<Member>>,
    /// The handoff it made, with the member it hands off to.
    handoff: Mutex<Option<(Handoff, Arc<Member>)>>,
    /// The text the agent wrote and the tool results it got, in order, for
    /// the agents after it.
    work: Mutex<Vec<String>>,
    /// Where the ask tool sends questions; `None` when nobody can answer.
    questions: Mutex<Option<mpsc::UnboundedSender<Question>>>,
}

impl Turn {
    fn asks(&self) -> std::sync::MutexGuard<'_, Option<mpsc::UnboundedSender<Question>>> {
        self.questions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn slot(&self) -> std::sync::MutexGuard<'_, Option<(Handoff, Arc<Member>)>> {
        self.handoff.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn take(&self) -> Option<(Handoff, Arc<Member>)> {
        self.slot().take()
    }

    fn note(&self, lines: impl IntoIterator<Item = String>) {
        let mut work = self.work.lock().unwrap_or_else(PoisonError::into_inner);
        work.extend(
            lines
                .into_iter()
                .filter(|line| !line.trim().is_empty())
                .map(bounded_line),
        );
        trim_oldest(&mut work);
    }

    fn take_work(&self) -> Vec<String> {
        let mut work = self.work.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *work)
    }
}

#[derive(Deserialize)]
struct HandoffArgs {
    agent_name: String,
    message: String,
    #[serde(default)]
    context: Option<Value>,
}

#[derive(Debug, thiserror::Error)]
enum HandoffError {
    #[error("{HANDOFF_TOOL} works only during a swarm run")]
    NotInSwarm,
    #[error("you are {0}; hand off to another agent or answer yourself")]
    ToSelf(String),
    #[error("no agent is named {0:?}; you can hand off to: {1}")]
    Unknown(String, String),
    #[error("you already handed off to {0} this turn")]
    Twice(String),
}

/// The tool a swarm adds to its agents. It records the handoff for the turn
/// it runs in (found through the tool context), and [`StopOnHandoff`] ends
/// the turn.
struct HandoffTool;

impl Tool for HandoffTool {
    const NAME: &'static str = HANDOFF_TOOL;
    type Args = HandoffArgs;
    type Output = String;
    type Error = HandoffError;

    fn description(&self) -> String {
        "Pass the work to another agent of the swarm, with a message saying what it should do \
         next and why, and optionally context to share with the agents after you. Your turn \
         ends when you call this. Answer directly yourself when you can; hand off only work \
         that another agent must do. Do not hand back to the agent that just handed the work \
         to you unless you have new information for it."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "agent_name": {"type": "string", "description": "The agent to hand off to."},
                "message": {"type": "string", "description": "What the next agent should do, and why."},
                "context": {"type": "object", "description": "Facts to share with the agents after you."}
            },
            "required": ["agent_name", "message"]
        })
    }

    /// The messages name the agents to pick from, so the model sees them.
    fn map_error(&self, error: HandoffError) -> ToolExecutionError {
        let feedback = error.to_string();
        ToolExecutionError::from_error(error).with_model_feedback(feedback)
    }

    async fn call(
        &self,
        context: &mut ToolContext,
        args: HandoffArgs,
    ) -> Result<String, HandoffError> {
        let turn = context.scope::<Turn>().ok_or(HandoffError::NotInSwarm)?;
        if args.agent_name == turn.agent {
            return Err(HandoffError::ToSelf(turn.agent.clone()));
        }
        let Some(next) = turn
            .others
            .iter()
            .find(|other| other.name == args.agent_name)
        else {
            let names: Vec<&str> = turn
                .others
                .iter()
                .map(|other| other.name.as_str())
                .collect();
            return Err(HandoffError::Unknown(args.agent_name, names.join(", ")));
        };
        let mut slot = turn.slot();
        if let Some((earlier, _)) = &*slot {
            return Err(HandoffError::Twice(earlier.to.clone()));
        }
        let reply = format!("Handing off to {}.", args.agent_name);
        let handoff = Handoff {
            from: turn.agent.clone(),
            to: args.agent_name,
            message: args.message,
            context: args.context.filter(|context| !context.is_null()),
        };
        *slot = Some((handoff, Arc::clone(next)));
        Ok(reply)
    }
}

#[derive(Deserialize)]
struct AskArgs {
    question: String,
}

#[derive(Debug, thiserror::Error)]
enum AskError {
    #[error("{ASK_TOOL} works only during a swarm run")]
    NotInSwarm,
    #[error("nobody can answer questions in this run; decide on your own")]
    Nobody,
    #[error("{0}; decide on your own")]
    Unanswered(NodeError),
}

/// The tool a swarm that allows questions adds to its agents: it sends the
/// question to the run's reader and waits for the answer, within the turn.
struct AskTool;

impl Tool for AskTool {
    const NAME: &'static str = ASK_TOOL;
    type Args = AskArgs;
    type Output = String;
    type Error = AskError;

    fn description(&self) -> String {
        "Ask the user a question (a decision, a missing fact, an approval) and wait for the \
         answer."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "question": {"type": "string", "description": "The question, standing on its own."}
            },
            "required": ["question"]
        })
    }

    fn map_error(&self, error: AskError) -> ToolExecutionError {
        let feedback = error.to_string();
        ToolExecutionError::from_error(error).with_model_feedback(feedback)
    }

    async fn call(&self, context: &mut ToolContext, args: AskArgs) -> Result<String, AskError> {
        let turn = context.scope::<Turn>().ok_or(AskError::NotInSwarm)?;
        let (question, reply) = Question::new(turn.agent.clone(), args.question, "");
        let sent = turn.asks().as_ref().map(|asks| asks.send(question));
        if !matches!(sent, Some(Ok(()))) {
            return Err(AskError::Nobody);
        }
        answer(reply).await.map_err(AskError::Unanswered)
    }
}

/// Ends an agent's turn once it has handed off, so it does not keep working
/// on what the next agent now owns. It also notes the turn's text and tool
/// results, which the agents after it are given as the work so far.
struct StopOnHandoff(Arc<Turn>);

impl AgentHook for StopOnHandoff {
    async fn on_outcome(&self, _ctx: &HookContext, event: OutcomeEvent<'_>) -> OutcomeAction {
        let handed_off = self.0.slot().is_some();
        if let Some(response) = event.completion() {
            self.0.note(
                response
                    .choice
                    .iter()
                    .filter_map(AssistantContent::as_text)
                    .map(str::to_owned),
            );
        } else if let Some(result) = event.tool_result()
            && !handed_off
        {
            // The handoff's own result is left out: the next agent is told it.
            self.0.note([result.output().render()]);
        }
        if event.tool_result().is_some() && handed_off {
            OutcomeAction::stop("handed off")
        } else {
            OutcomeAction::proceed()
        }
    }
}
