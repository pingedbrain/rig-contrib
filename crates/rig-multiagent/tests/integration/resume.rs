//! Runs that stop (a failed step, a dropped stream standing in for a
//! restarted process) and resume from their checkpoints.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::StreamExt;
use rig_agent::{Agent, AgentBuilder};
use rig_core::test_utils::{MockCompletionModel, MockStreamEvent, MockTurn};
use rig_memory::{AsyncStore, DirStore, MemoryStore};
use rig_multiagent::{
    CheckpointError, Graph, GraphEvent, GraphFailure, GraphState, HANDOFF_TOOL, Node, NodeError,
    Swarm, SwarmEvent, SwarmFailure, human, node_fn,
};
use serde_json::json;

use crate::swarm::Lookup;

type Reply = std::pin::Pin<Box<dyn Future<Output = Result<String, NodeError>> + Send>>;

fn agent(name: &str, turns: Vec<MockTurn>) -> (Agent, MockCompletionModel) {
    let model = MockCompletionModel::from_turns(turns);
    let agent = AgentBuilder::new(model.clone())
        .name(name)
        .default_max_turns(3)
        .build();
    (agent, model)
}

fn streaming(name: &str, turns: Vec<Vec<MockStreamEvent>>) -> (Agent, MockCompletionModel) {
    let model = MockCompletionModel::from_stream_turns(turns.into_iter().map(|mut turn| {
        turn.push(MockStreamEvent::final_response_with_default_usage());
        turn
    }));
    let agent = AgentBuilder::new(model.clone())
        .name(name)
        .default_max_turns(3)
        .build();
    (agent, model)
}

fn handoff(to: &str) -> serde_json::Value {
    json!({"agent_name": to, "message": "Your turn"})
}

/// A node answering `text` that counts its runs, failing the first `fails`.
fn counted(text: &'static str, fails: usize) -> (impl Node, Arc<AtomicUsize>) {
    let runs = Arc::new(AtomicUsize::new(0));
    let count = runs.clone();
    let node = node_fn(move |_: String| -> Reply {
        let run = count.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if run < fails {
                Err("flaky".into())
            } else {
                Ok(text.to_owned())
            }
        })
    });
    (node, runs)
}

#[tokio::test]
async fn a_swarm_resumes_with_the_turn_that_failed() {
    let store = MemoryStore::default();
    let (first, _) = agent(
        "first",
        vec![MockTurn::tool_call(
            "call-1",
            HANDOFF_TOOL,
            handoff("second"),
        )],
    );
    // Fails once, then answers; the first agent has no turn left to replay.
    let (second, _) = agent(
        "second",
        vec![MockTurn::error("503"), MockTurn::text("done")],
    );
    let swarm = Swarm::builder()
        .agent(first)
        .agent(second)
        .checkpoints(store)
        .build()
        .unwrap();

    let error = swarm.run_as("job-1", "Do it").await.unwrap_err();
    assert!(matches!(error.reason, SwarmFailure::Agent { ref agent, .. } if agent == "second"));

    let run = swarm.run_as("job-1", "ignored on resume").await.unwrap();
    assert_eq!(run.answer, "done");
    assert_eq!(run.agents, ["first", "second"]);
    assert_eq!(
        run.handoffs.len(),
        1,
        "the handoff from before the failure is kept"
    );
}

#[tokio::test]
async fn a_swarm_resumes_in_a_new_process() {
    let dir = tempfile::tempdir().unwrap();
    let (first, _) = streaming(
        "first",
        vec![vec![MockStreamEvent::tool_call(
            "call-1",
            HANDOFF_TOOL,
            handoff("second"),
        )]],
    );
    let (second, _) = streaming("second", vec![]);
    let swarm = Swarm::builder()
        .agent(first)
        .agent(second)
        .checkpoints(DirStore::open(dir.path()).unwrap())
        .build()
        .unwrap();
    // The process "dies" as the second agent starts.
    let mut events = swarm.stream_as("job-2", "Do it");
    while let Some(event) = events.next().await {
        if matches!(&event, SwarmEvent::AgentStarted { agent } if agent == "second") {
            break;
        }
    }
    drop(events);

    // A new process: new agents, same store.
    let (first, first_model) = streaming("first", vec![]);
    let (second, _) = streaming("second", vec![vec![MockStreamEvent::text("done")]]);
    let swarm = Swarm::builder()
        .agent(first)
        .agent(second)
        .checkpoints(DirStore::open(dir.path()).unwrap())
        .build()
        .unwrap();
    let events: Vec<SwarmEvent> = swarm.stream_as("job-2", "Do it").collect().await;

    assert!(
        matches!(&events.first().expect("item 0"), SwarmEvent::Resumed { agent, handoffs: 1 } if agent == "second"),
        "{events:?}"
    );
    let SwarmEvent::Finished(outcome) = events.last().unwrap() else {
        panic!("{events:?}")
    };
    let run = outcome.as_ref().as_ref().unwrap();
    assert_eq!(run.answer, "done");
    assert_eq!(
        first_model.request_count(),
        0,
        "the first agent's turn is not replayed"
    );
}

#[tokio::test]
async fn a_finished_run_id_starts_over() {
    let store = MemoryStore::default();
    let (solo, model) = agent("solo", vec![MockTurn::text("one"), MockTurn::text("two")]);
    let swarm = Swarm::builder()
        .agent(solo)
        .checkpoints(store.clone())
        .build()
        .unwrap();

    assert_eq!(swarm.run_as("job-3", "First").await.unwrap().answer, "one");
    let saved = store
        .read_file_async("rig-multiagent/swarm/job-3.json")
        .await
        .unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(saved.get("finished"), Some(&serde_json::Value::Bool(true)));

    assert_eq!(swarm.run_as("job-3", "Second").await.unwrap().answer, "two");
    assert!(
        serde_json::to_string(&model.requests().get(1).expect("item 1").chat_history)
            .unwrap()
            .contains("Second")
    );
}

#[tokio::test]
async fn a_bad_run_id_is_refused() {
    let (solo, _) = agent("solo", vec![]);
    let swarm = Swarm::builder()
        .agent(solo)
        .checkpoints(MemoryStore::default())
        .build()
        .unwrap();
    let error = swarm.run_as("../escape", "Task").await.unwrap_err();
    assert!(
        matches!(error.reason, SwarmFailure::Checkpoint { .. }),
        "{error}"
    );
}

#[tokio::test]
async fn a_corrupt_checkpoint_is_refused_and_never_restarts_the_run() {
    let dir = tempfile::tempdir().unwrap();
    // Where the swarm keeps run `job-3`: a garbage file, not checkpoint JSON.
    // DirStore keeps named files under `files/`.
    let path = dir.path().join("files/rig-multiagent/swarm/job-3.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"{ not json").unwrap();

    let (solo, model) = agent("solo", vec![MockTurn::text("fresh start")]);
    let swarm = Swarm::builder()
        .agent(solo)
        .checkpoints(DirStore::open(dir.path()).unwrap())
        .build()
        .unwrap();

    let error = swarm.run_as("job-3", "Do it").await.unwrap_err();
    match &error.reason {
        SwarmFailure::Checkpoint {
            error: CheckpointError::Unreadable { name, .. },
        } => assert!(name.ends_with("job-3.json"), "{name}"),
        other => panic!("expected Unreadable, got {other:?}"),
    }
    assert_eq!(model.request_count(), 0, "the run must not restart");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"{ not json",
        "the corrupt checkpoint is left in place"
    );
}

#[tokio::test]
async fn a_graph_reruns_only_what_failed() {
    let store = MemoryStore::default();
    let (fetch, fetches) = counted("data", 0);
    let (parse, parses) = counted("rows", 1);
    let (report, reports) = counted("report", 0);
    let graph = Graph::builder()
        .node("fetch", fetch)
        .node("parse", parse)
        .node("report", report)
        .edge("fetch", "parse")
        .edge("parse", "report")
        .checkpoints(store)
        .build()
        .unwrap();

    let error = graph.run_as("job-4", "Task").await.unwrap_err();
    assert!(matches!(&error.failures[..], [GraphFailure::Node { node, .. }] if node == "parse"));

    let run = graph.run_as("job-4", "Task").await.unwrap();
    assert_eq!(run.answer(), "report");
    assert_eq!(
        (
            fetches.load(Ordering::SeqCst),
            parses.load(Ordering::SeqCst),
            reports.load(Ordering::SeqCst)
        ),
        (1, 2, 1)
    );
}

fn release(dir: &std::path::Path) -> (Graph, Arc<AtomicUsize>) {
    let (build, builds) = counted("release notes", 0);
    let approved = |state: &GraphState| state.output("approve") == Some("yes");
    let graph = Graph::builder()
        .node("build", build)
        .node("approve", human("Deploy?"))
        .node(
            "deploy",
            node_fn(|_: String| -> Reply { Box::pin(async { Ok("deployed".into()) }) }),
        )
        .edge("build", "approve")
        .edge_if("approve", "deploy", approved)
        .edge_if("build", "deploy", approved)
        .checkpoints(DirStore::open(dir).unwrap())
        .build()
        .unwrap();
    (graph, builds)
}

#[tokio::test]
async fn a_resumed_run_asks_a_waiting_question_again() {
    let dir = tempfile::tempdir().unwrap();

    // The process stops while the question waits for a person.
    let (graph, builds) = release(dir.path());
    let mut events = graph.stream_as("release-7", "Ship 1.2");
    while let Some(event) = events.next().await {
        if let GraphEvent::Question(question) = event {
            assert_eq!(question.question(), "Deploy?");
            break;
        }
    }
    drop(events);
    assert_eq!(builds.load(Ordering::SeqCst), 1);

    // Later, another process asks again and gets the answer.
    let (graph, builds) = release(dir.path());
    let mut events = graph.stream_as("release-7", "Ship 1.2");
    let mut resumed = None;
    let mut outcome = None;
    while let Some(event) = events.next().await {
        match event {
            GraphEvent::Resumed { done } => resumed = Some(done),
            GraphEvent::Question(question) => question.answer("yes"),
            GraphEvent::Finished(finished) => outcome = Some(*finished),
            _ => {}
        }
    }
    assert_eq!(resumed.unwrap(), ["build"]);
    assert_eq!(outcome.unwrap().unwrap().answer(), "deployed");
    assert_eq!(builds.load(Ordering::SeqCst), 0, "the build is not redone");
}

#[tokio::test]
async fn a_swarm_resumes_after_a_tool_call_and_a_failed_answer() {
    let store = MemoryStore::default();
    // The tool-then-answer script: the answer's call fails once, then answers.
    let model = MockCompletionModel::from_turns([
        MockTurn::tool_call("call-1", "lookup", json!({"topic": "export"})),
        MockTurn::error("503"),
        MockTurn::text("It has 3 columns."),
    ]);
    let researcher = AgentBuilder::new(model.clone())
        .name("researcher")
        .description("Looks things up")
        .tool(Lookup)
        .build();
    let (coder, _) = agent("coder", vec![]);
    let swarm = Swarm::builder()
        .agent(researcher)
        .agent(coder)
        .checkpoints(store)
        .build()
        .unwrap();

    let error = swarm
        .run_as("job-2", "How many columns?")
        .await
        .unwrap_err();
    assert!(matches!(error.reason, SwarmFailure::Agent { ref agent, .. } if agent == "researcher"));

    let run = swarm.run_as("job-2", "ignored on resume").await.unwrap();
    assert_eq!(run.answer, "It has 3 columns.");
    assert_eq!(run.agents, ["researcher"]);
}

/// A store whose first write succeeds and whose later writes fail.
#[derive(Clone, Default)]
struct RefusesLaterWrites {
    inner: MemoryStore,
    writes: Arc<AtomicUsize>,
}

impl AsyncStore for RefusesLaterWrites {
    async fn read_log_async(&self, name: &str) -> std::io::Result<Vec<u8>> {
        self.inner.read_log_async(name).await
    }

    async fn append_log_async(
        &self,
        name: &str,
        len: u64,
        bytes: &[u8],
    ) -> Result<(), rig_memory::LogWriteError> {
        self.inner.append_log_async(name, len, bytes).await
    }

    async fn replace_log_async(
        &self,
        name: &str,
        len: u64,
        bytes: &[u8],
    ) -> Result<(), rig_memory::LogWriteError> {
        self.inner.replace_log_async(name, len, bytes).await
    }

    async fn read_file_async(&self, name: &str) -> std::io::Result<Vec<u8>> {
        self.inner.read_file_async(name).await
    }

    async fn write_file_async(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        if self.writes.fetch_add(1, Ordering::SeqCst) == 0 {
            return self.inner.write_file_async(name, bytes).await;
        }
        Err(std::io::Error::other("the store refuses writes"))
    }
}

#[tokio::test]
async fn a_lost_finish_mark_does_not_fail_the_swarm_run() {
    let store = RefusesLaterWrites::default();
    let (solo, _) = agent("solo", vec![MockTurn::text("done")]);
    let swarm = Swarm::builder()
        .agent(solo)
        .checkpoints(store.clone())
        .build()
        .unwrap();

    let run = swarm.run_as("job-5", "Do it").await.unwrap();
    assert_eq!(run.answer, "done");

    // The mark was refused, so the checkpoint still shows the run unfinished.
    let saved = saved_swarm(&store, "job-5").await;
    assert_eq!(saved.get("finished"), Some(&serde_json::Value::Bool(false)));
}

/// The swarm checkpoint saved under `run_id` in `store`.
async fn saved_swarm(store: &impl AsyncStore, run_id: &str) -> serde_json::Value {
    let bytes = store
        .read_file_async(&format!("rig-multiagent/swarm/{run_id}.json"))
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn a_lost_end_save_does_not_fail_the_graph_run() {
    let store = RefusesLaterWrites::default();
    let (only, runs) = counted("done", 0);
    let graph = Graph::builder()
        .node("only", only)
        .checkpoints(store)
        .build()
        .unwrap();

    let run = graph.run_as("job-6", "Task").await.unwrap();
    assert_eq!(run.answer(), "done");
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}
