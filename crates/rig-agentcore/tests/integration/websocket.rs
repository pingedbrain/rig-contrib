//! The `/ws` endpoint: one JSON prompt per text message, answered with frames
//! on scripted models, over a real WebSocket.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::http::{HeaderValue, StatusCode};
use futures::{SinkExt, StreamExt};
use rig_agent::AgentBuilder;
use rig_agent::agent::{AgentHook, HookContext, ObservationAction, TextDelta};
use rig_agentcore::{AgentCoreApp, DEFAULT_EVENT_BUFFER, SESSION_HEADER};
use rig_core::test_utils::{MockCompletionModel, MockStreamEvent};
use rig_core::tool::{Tool, ToolContext, ToolExecutionError};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

type Client =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn serve(app: AgentCoreApp) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app.router()).await.unwrap() });
    address
}

async fn connect(address: SocketAddr, session: Option<&str>) -> Client {
    let mut request = format!("ws://{address}/ws").into_client_request().unwrap();
    if let Some(session) = session {
        request
            .headers_mut()
            .insert(SESSION_HEADER, HeaderValue::from_str(session).unwrap());
    }
    let (socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    socket
}

async fn send(socket: &mut Client, text: impl Into<String>) {
    socket
        .send(Message::Text(text.into().into()))
        .await
        .unwrap();
}

/// Every frame up to and including the one that ends a run: a final answer or
/// an error.
async fn frames_until_end(socket: &mut Client) -> Vec<Value> {
    let mut frames = Vec::new();
    while let Some(Ok(Message::Text(text))) = socket.next().await {
        let frame: Value = serde_json::from_str(text.as_str()).unwrap();
        let ends = frame.get("message_type") != Some(&json!("agent_text"));
        frames.push(frame);
        if ends {
            break;
        }
    }
    frames
}

const WAIT: Duration = Duration::from_secs(5);

/// A tool that never returns. It tells the test when it starts, and when its
/// future is dropped, which is when its run is cancelled.
struct Parked {
    started: Arc<Notify>,
    dropped: Arc<Notify>,
}

/// Notifies on drop, so a dropped tool future is visible to the test.
struct OnDrop(Arc<Notify>);

impl Drop for OnDrop {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

impl Tool for Parked {
    const NAME: &'static str = "park";
    type Args = Value;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Waits forever".into()
    }

    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }

    async fn call(&self, _: &mut ToolContext, _: Self::Args) -> Result<String, Self::Error> {
        let _dropped = OnDrop(Arc::clone(&self.dropped));
        self.started.notify_one();
        std::future::pending::<()>().await;
        Ok("never".into())
    }
}

/// A model that calls `park` on the first message and answers `fresh` after.
fn parking_model() -> MockCompletionModel {
    MockCompletionModel::from_stream_turns([
        vec![
            MockStreamEvent::tool_call("call-1", "park", json!({})),
            MockStreamEvent::final_response_with_default_usage(),
        ],
        vec![
            MockStreamEvent::text("fresh"),
            MockStreamEvent::final_response_with_default_usage(),
        ],
    ])
}

fn sent(model: &MockCompletionModel, request: usize) -> String {
    let requests = model.requests();
    serde_json::to_string(&requests.get(request).expect("request").chat_history).unwrap()
}

#[tokio::test]
async fn the_upgrade_succeeds() {
    let agent = AgentBuilder::new(MockCompletionModel::text("hi")).build();
    let address = serve(AgentCoreApp::new(agent)).await;
    let (mut socket, response) = tokio_tungstenite::connect_async(format!("ws://{address}/ws"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    socket.close(None).await.unwrap();
}

#[tokio::test]
async fn a_prompt_streams_events_then_the_final_message() {
    let model = MockCompletionModel::from_stream_turns([vec![
        MockStreamEvent::text("Hel"),
        MockStreamEvent::text("lo."),
        MockStreamEvent::final_response_with_default_usage(),
    ]]);
    let address = serve(AgentCoreApp::new(AgentBuilder::new(model).build())).await;
    let mut socket = connect(address, Some("s")).await;

    send(&mut socket, json!({"prompt": "Say hello"}).to_string()).await;
    let frames = frames_until_end(&mut socket).await;

    // Deltas that arrive within the text window share a frame, so only the
    // joined text is fixed.
    let text: String = frames
        .iter()
        .filter_map(|frame| frame.get("text").and_then(Value::as_str))
        .collect();
    assert_eq!(text, "Hello.");
    assert!(
        frames
            .iter()
            .all(|frame| frame.get("session_id") == Some(&json!("s")))
    );
    assert_eq!(
        frames.last(),
        Some(&json!({"response": "Hello.", "session_id": "s", "message_type": "agent_response"}))
    );
}

#[tokio::test]
async fn a_reply_over_the_frame_limit_is_an_error_frame_not_a_closed_connection() {
    let chunk = "a".repeat(20 * 1024);
    let mut turn: Vec<MockStreamEvent> = (0..5)
        .map(|_| MockStreamEvent::text(chunk.clone()))
        .collect();
    turn.push(MockStreamEvent::final_response_with_default_usage());
    let model = MockCompletionModel::from_stream_turns([
        turn,
        vec![
            MockStreamEvent::text("still here"),
            MockStreamEvent::final_response_with_default_usage(),
        ],
    ]);
    let address = serve(AgentCoreApp::new(AgentBuilder::new(model).build())).await;
    let mut socket = connect(address, None).await;

    send(&mut socket, json!({"prompt": "long"}).to_string()).await;
    let frames = frames_until_end(&mut socket).await;
    assert!(
        frames
            .iter()
            .all(|frame| frame.to_string().len() <= 64 * 1024)
    );
    assert_eq!(
        frames.last().and_then(|frame| frame.get("message_type")),
        Some(&json!("error"))
    );

    // The connection is still usable.
    send(&mut socket, json!({"prompt": "short"}).to_string()).await;
    let answered = frames_until_end(&mut socket).await;
    assert_eq!(
        answered.last().and_then(|frame| frame.get("response")),
        Some(&json!("still here"))
    );
}

#[tokio::test]
async fn the_session_header_ties_messages_to_one_history() {
    let model = MockCompletionModel::from_stream_turns([
        vec![
            MockStreamEvent::text("Hi Ana."),
            MockStreamEvent::final_response_with_default_usage(),
        ],
        vec![
            MockStreamEvent::text("Your name is Ana."),
            MockStreamEvent::final_response_with_default_usage(),
        ],
    ]);
    let address = serve(AgentCoreApp::new(AgentBuilder::new(model.clone()).build())).await;
    let mut socket = connect(address, Some("session-1")).await;

    send(&mut socket, json!({"prompt": "I am Ana"}).to_string()).await;
    frames_until_end(&mut socket).await;
    send(
        &mut socket,
        json!({"prompt": "What is my name?"}).to_string(),
    )
    .await;
    let second = frames_until_end(&mut socket).await;

    assert_eq!(
        second.last().and_then(|frame| frame.get("response")),
        Some(&json!("Your name is Ana."))
    );
    assert!(
        sent(&model, 1).contains("I am Ana"),
        "the second message carries the first"
    );
}

#[tokio::test]
async fn an_invalid_message_gets_an_error_frame_and_the_connection_stays_open() {
    let model = MockCompletionModel::from_stream_turns([vec![
        MockStreamEvent::text("ok"),
        MockStreamEvent::final_response_with_default_usage(),
    ]]);
    let address = serve(AgentCoreApp::new(AgentBuilder::new(model).build())).await;
    let mut socket = connect(address, None).await;

    send(&mut socket, "not json").await;
    let refused = frames_until_end(&mut socket).await;
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(
        refused.first().and_then(|frame| frame.get("message_type")),
        Some(&json!("error"))
    );

    send(&mut socket, json!({"prompt": "hi"}).to_string()).await;
    let answered = frames_until_end(&mut socket).await;
    assert_eq!(
        answered.last().and_then(|frame| frame.get("response")),
        Some(&json!("ok"))
    );
}

#[tokio::test]
async fn an_oversized_message_is_refused_before_the_agent_runs() {
    let model = MockCompletionModel::text("never");
    let app = AgentCoreApp::new(AgentBuilder::new(model.clone()).build()).max_request_bytes(256);
    let address = serve(app).await;
    let mut socket = connect(address, None).await;

    send(&mut socket, json!({"prompt": "x".repeat(1000)}).to_string()).await;
    let mut frames = Vec::new();
    while let Some(Ok(Message::Text(text))) = socket.next().await {
        frames.push(text.to_string());
    }

    assert!(
        frames.iter().all(|text| !text.contains("\"response\"")),
        "{frames:?}"
    );
    assert!(
        frames.iter().any(|text| text.contains("\"error\"")),
        "{frames:?}"
    );
    assert!(model.requests().is_empty(), "the agent was not called");
}

#[tokio::test]
async fn a_frame_far_over_the_limit_is_refused_before_the_agent_runs() {
    let model = MockCompletionModel::text("never");
    let app = AgentCoreApp::new(AgentBuilder::new(model.clone()).build()).max_request_bytes(1024);
    let address = serve(app).await;
    let mut socket = connect(address, None).await;

    // The server may close while this write is still going out; that is the refusal.
    let _ = socket
        .send(Message::Text(
            json!({"prompt": "x".repeat(4 * 1024 * 1024)})
                .to_string()
                .into(),
        ))
        .await;
    let mut frames = Vec::new();
    while let Some(Ok(Message::Text(text))) = socket.next().await {
        frames.push(text.to_string());
    }

    assert!(
        frames.iter().all(|text| !text.contains("\"response\"")),
        "{frames:?}"
    );
    assert!(model.requests().is_empty(), "the agent was not called");
}

#[tokio::test]
async fn a_run_stops_when_the_client_goes_away() {
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(Notify::new());
    let model = parking_model();
    let agent = AgentBuilder::new(model.clone())
        .tool(Parked {
            started: Arc::clone(&started),
            dropped: Arc::clone(&dropped),
        })
        .build();
    let address = serve(AgentCoreApp::new(agent)).await;

    let mut socket = connect(address, Some("s")).await;
    send(&mut socket, json!({"prompt": "abandoned"}).to_string()).await;
    timeout(WAIT, started.notified())
        .await
        .expect("the run started");
    drop(socket);
    timeout(WAIT, dropped.notified())
        .await
        .expect("the run was cancelled with its client");

    // The abandoned turn was never saved: the session starts from the new prompt.
    let mut socket = connect(address, Some("s")).await;
    send(&mut socket, json!({"prompt": "after"}).to_string()).await;
    let frames = frames_until_end(&mut socket).await;
    assert_eq!(
        frames.last().and_then(|frame| frame.get("response")),
        Some(&json!("fresh"))
    );
    assert!(sent(&model, 1).contains("after"));
    assert!(
        !sent(&model, 1).contains("abandoned"),
        "the abandoned turn was kept"
    );
}

#[tokio::test]
async fn during_a_run_pings_are_answered_and_another_message_is_busy() {
    let started = Arc::new(Notify::new());
    let agent = AgentBuilder::new(parking_model())
        .tool(Parked {
            started: Arc::clone(&started),
            dropped: Arc::new(Notify::new()),
        })
        .build();
    let address = serve(AgentCoreApp::new(agent)).await;
    let mut socket = connect(address, None).await;

    send(&mut socket, json!({"prompt": "first"}).to_string()).await;
    timeout(WAIT, started.notified())
        .await
        .expect("the run started");

    socket.send(Message::Ping(vec![7].into())).await.unwrap();
    let reply = timeout(WAIT, socket.next()).await.expect("a pong");
    assert!(
        matches!(&reply, Some(Ok(Message::Pong(payload))) if payload.as_ref() == [7u8].as_slice()),
        "{reply:?}"
    );

    send(&mut socket, json!({"prompt": "second"}).to_string()).await;
    let busy = frames_until_end(&mut socket).await;
    assert_eq!(busy.len(), 1, "{busy:?}");
    assert_eq!(
        busy.first().and_then(|frame| frame.get("message_type")),
        Some(&json!("error"))
    );
    assert!(
        busy.first()
            .and_then(|frame| frame.get("error"))
            .and_then(Value::as_str)
            .is_some_and(|text| text.contains("busy")),
        "{busy:?}"
    );
}

#[tokio::test]
async fn a_dropped_client_releases_its_slot_for_the_next_run() {
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(Notify::new());
    let agent = AgentBuilder::new(parking_model())
        .tool(Parked {
            started: Arc::clone(&started),
            dropped: Arc::clone(&dropped),
        })
        .build();
    let address = serve(AgentCoreApp::new(agent).max_concurrent_tasks(1)).await;

    let mut socket = connect(address, Some("s")).await;
    send(&mut socket, json!({"prompt": "abandoned"}).to_string()).await;
    timeout(WAIT, started.notified())
        .await
        .expect("the run started");
    drop(socket);
    timeout(WAIT, dropped.notified())
        .await
        .expect("the run was cancelled with its client");

    // The slot is released as the cancelled task ends, a moment after the tool
    // future drops, so a refused run is retried until the slot is free.
    let mut socket = connect(address, Some("s")).await;
    let answered = timeout(WAIT, async {
        loop {
            send(&mut socket, json!({"prompt": "after"}).to_string()).await;
            let frames = frames_until_end(&mut socket).await;
            if frames
                .last()
                .and_then(|frame| frame.get("response"))
                .is_some()
            {
                return frames;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a second run started");
    assert_eq!(
        answered.last().and_then(|frame| frame.get("response")),
        Some(&json!("fresh"))
    );
}

/// A tool that waits for the test to open it. Each open lets the next turn's
/// text stream, so the test controls when each run of deltas arrives.
struct Gate(Arc<Notify>);

impl Tool for Gate {
    const NAME: &'static str = "gate";
    type Args = Value;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Waits until the test opens it".into()
    }

    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }

    async fn call(&self, _: &mut ToolContext, _: Self::Args) -> Result<String, Self::Error> {
        self.0.notified().await;
        Ok("open".into())
    }
}

/// The outer bound on the whole run. Longer than `WAIT`: the run is 21 gated
/// turns, and a loaded CI box can take several seconds for that. It only
/// bounds a hang; a pass finishes far sooner.
const RUN_LIMIT: Duration = Duration::from_secs(20);

#[tokio::test]
async fn pings_during_a_streamed_run_lose_no_deltas() {
    const TURNS: usize = 20;
    const DELTAS_PER_TURN: usize = 50;
    let mut turns = Vec::new();
    for turn in 0..TURNS {
        let mut events: Vec<MockStreamEvent> = (turn * DELTAS_PER_TURN
            ..(turn + 1) * DELTAS_PER_TURN)
            .map(|index| MockStreamEvent::text(format!("{index},")))
            .collect();
        events.push(MockStreamEvent::tool_call(
            format!("call-{turn}"),
            "gate",
            json!({}),
        ));
        events.push(MockStreamEvent::final_response_with_default_usage());
        turns.push(events);
    }
    let last: Vec<MockStreamEvent> = (TURNS * DELTAS_PER_TURN..(TURNS + 1) * DELTAS_PER_TURN)
        .map(|index| MockStreamEvent::text(format!("{index},")))
        .chain([MockStreamEvent::final_response_with_default_usage()])
        .collect();
    turns.push(last);
    let model = MockCompletionModel::from_stream_turns(turns);
    let gate = Arc::new(Notify::new());
    let agent = AgentBuilder::new(model)
        .tool(Gate(Arc::clone(&gate)))
        .default_max_turns(TURNS + 2)
        .build();
    let address = serve(AgentCoreApp::new(agent)).await;
    let mut socket = connect(address, None).await;
    send(&mut socket, json!({"prompt": "stream"}).to_string()).await;

    let mut text = String::new();
    let mut text_frames = 0_usize;
    let mut ended = false;
    // A turn whose text was lost sends no frame, so the gate also opens on a timer.
    let mut opened = tokio::time::Instant::now();
    timeout(RUN_LIMIT, async {
        while !ended {
            // Once the first text arrives, ping the whole run, as a client would.
            if text_frames > 0 {
                socket.send(Message::Ping(vec![1].into())).await.unwrap();
            }
            // The gate also opens after 100 ms without a text frame, so a turn
            // whose text is lost cannot stall the run.
            if opened.elapsed() >= Duration::from_millis(100) {
                gate.notify_one();
                opened = tokio::time::Instant::now();
            }
            // Each ping's pong arrives at once and ends this read, so pings go out
            // at the round-trip rate; the 15 ms timeout only bounds a silent socket.
            let Ok(Some(Ok(Message::Text(body)))) =
                timeout(Duration::from_millis(15), socket.next()).await
            else {
                continue;
            };
            let frame: Value = serde_json::from_str(body.as_str()).unwrap();
            match frame.get("message_type").and_then(Value::as_str) {
                Some("agent_text") => {
                    text_frames += 1;
                    text.push_str(frame.get("text").and_then(Value::as_str).unwrap());
                    // Open the next turn's gate: its deltas gather while pings land.
                    gate.notify_one();
                    opened = tokio::time::Instant::now();
                }
                Some("agent_response") => ended = true,
                other => panic!("unexpected frame {other:?}: {frame}"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "the run did not end: {text_frames} agent_text frames, {} bytes",
            text.len()
        )
    });

    let total = (TURNS + 1) * DELTAS_PER_TURN;
    let expected: String = (0..total).map(|index| format!("{index},")).collect();
    assert!(text_frames >= 2, "only {text_frames} agent_text frames");
    assert!(
        text == expected,
        "a streamed delta was lost or reordered: got {} bytes, want {}",
        text.len(),
        expected.len()
    );
}

/// Counts the text deltas the run has pulled from the model, and wakes the test
/// when it pulls the `at`-th.
struct Pulled {
    count: Arc<AtomicUsize>,
    at: usize,
    reached: Arc<Notify>,
}

impl AgentHook for Pulled {
    async fn on_text_delta(&self, _: &HookContext, _: TextDelta<'_>) -> ObservationAction {
        if self.count.fetch_add(1, Ordering::SeqCst) + 1 == self.at {
            self.reached.notify_one();
        }
        ObservationAction::Continue
    }
}

/// The reply is this many deltas of this many bytes: 32 MB, well past what the
/// kernel buffers for a socket nobody reads.
const SLOW_DELTAS: usize = 8192;
const SLOW_DELTA_BYTES: usize = 4096;

/// How long the count of pulled deltas must stay still before the run counts
/// as stopped.
const SETTLE: Duration = Duration::from_millis(200);

/// Waits until `count` has not moved for `SETTLE`, and returns it. The poll
/// interval is `SETTLE` itself; callers bound the whole wait with a timeout.
async fn settled(count: &AtomicUsize) -> usize {
    let mut last = count.load(Ordering::SeqCst);
    loop {
        tokio::time::sleep(SETTLE).await;
        let now = count.load(Ordering::SeqCst);
        if now == last {
            return now;
        }
        last = now;
    }
}

#[tokio::test]
async fn a_slow_reader_pauses_the_run_and_loses_no_deltas() {
    let deltas: Vec<String> = (0..SLOW_DELTAS)
        .map(|index| format!("{index:06}:{}", "x".repeat(SLOW_DELTA_BYTES)))
        .collect();
    let mut turn: Vec<MockStreamEvent> = deltas
        .iter()
        .map(|delta| MockStreamEvent::text(delta.clone()))
        .collect();
    turn.push(MockStreamEvent::final_response_with_default_usage());
    let model = MockCompletionModel::from_stream_turns([turn]);
    let count = Arc::new(AtomicUsize::new(0));
    let reached = Arc::new(Notify::new());
    let agent = AgentBuilder::new(model)
        .add_hook(Pulled {
            count: Arc::clone(&count),
            at: SLOW_DELTAS,
            reached: Arc::clone(&reached),
        })
        .build();
    let app = AgentCoreApp::new(agent).event_buffer(DEFAULT_EVENT_BUFFER);
    let address = serve(app).await;
    let mut socket = connect(address, None).await;
    send(&mut socket, json!({"prompt": "long"}).to_string()).await;

    // The socket is not read. The run pulls deltas until the queue and the
    // kernel buffers are full, then waits; the count settles well short of all.
    let pulled = timeout(RUN_LIMIT, settled(&count))
        .await
        .expect("the run stopped pulling deltas");
    // The kernel socket buffers absorb a machine-dependent share of the reply,
    // so the bound is half the reply; an unbounded run pulls all of it.
    assert!(
        pulled < SLOW_DELTAS / 2,
        "the run pulled {pulled} of {SLOW_DELTAS} deltas while the client was not reading"
    );

    // Reading resumes the run. Every delta arrives, in order, on agent_text frames.
    let frames = timeout(RUN_LIMIT, frames_until_end(&mut socket))
        .await
        .expect("the run ends once the client reads");
    let text: String = frames
        .iter()
        .filter(|frame| frame.get("message_type") == Some(&json!("agent_text")))
        .filter_map(|frame| frame.get("text").and_then(Value::as_str))
        .collect();
    assert!(
        text == deltas.concat(),
        "a delta was lost or reordered: got {} bytes",
        text.len()
    );
}

#[tokio::test]
async fn an_event_buffer_of_zero_or_one_delivers_every_delta_in_order() {
    for capacity in [0_usize, 1] {
        let deltas: Vec<String> = (0..50).map(|index| format!("{index},")).collect();
        let mut turn: Vec<MockStreamEvent> = deltas
            .iter()
            .map(|delta| MockStreamEvent::text(delta.clone()))
            .collect();
        turn.push(MockStreamEvent::final_response_with_default_usage());
        let model = MockCompletionModel::from_stream_turns([turn]);
        let app = AgentCoreApp::new(AgentBuilder::new(model).build()).event_buffer(capacity);
        let address = serve(app).await;
        let mut socket = connect(address, None).await;
        send(&mut socket, json!({"prompt": "count"}).to_string()).await;

        let frames = timeout(RUN_LIMIT, frames_until_end(&mut socket))
            .await
            .expect("the run ends");
        let text: String = frames
            .iter()
            .filter_map(|frame| frame.get("text").and_then(Value::as_str))
            .collect();
        assert!(text == deltas.concat(), "capacity {capacity}: {text:?}");
        assert_eq!(
            frames.last().and_then(|frame| frame.get("response")),
            Some(&json!(deltas.concat())),
            "capacity {capacity}"
        );
    }
}

#[tokio::test]
async fn a_stalled_reader_past_the_send_timeout_ends_its_run_and_frees_its_slot() {
    let deltas: Vec<String> = (0..SLOW_DELTAS)
        .map(|index| format!("{index:06}:{}", "x".repeat(SLOW_DELTA_BYTES)))
        .collect();
    let mut turn: Vec<MockStreamEvent> = deltas
        .iter()
        .map(|delta| MockStreamEvent::text(delta.clone()))
        .collect();
    turn.push(MockStreamEvent::final_response_with_default_usage());
    let model = MockCompletionModel::from_stream_turns([
        turn,
        vec![
            MockStreamEvent::text("fresh"),
            MockStreamEvent::final_response_with_default_usage(),
        ],
    ]);
    let count = Arc::new(AtomicUsize::new(0));
    let agent = AgentBuilder::new(model)
        .add_hook(Pulled {
            count: Arc::clone(&count),
            at: usize::MAX,
            reached: Arc::new(Notify::new()),
        })
        .build();
    let app = AgentCoreApp::new(agent)
        .event_buffer(1)
        .send_timeout(Duration::from_millis(100))
        .max_concurrent_tasks(1);
    let address = serve(app).await;
    let mut socket = connect(address, None).await;
    send(&mut socket, json!({"prompt": "long"}).to_string()).await;

    // The client never reads. The run stalls on a full queue, then stops after
    // the send timeout: its pulls stop, and /ping goes back to Healthy.
    timeout(RUN_LIMIT, settled(&count))
        .await
        .expect("the run stopped pulling deltas");
    let url = format!("http://{address}/ping");
    timeout(RUN_LIMIT, async {
        loop {
            let body: Value = reqwest::get(&url).await.unwrap().json().await.unwrap();
            if body.get("status") == Some(&json!("Healthy")) {
                return;
            }
            tokio::time::sleep(SETTLE).await;
        }
    })
    .await
    .expect("the stalled run ended");

    // Its slot is free: a streamed invocation runs.
    let fresh = timeout(RUN_LIMIT, async {
        loop {
            let response = reqwest::Client::new()
                .post(format!("http://{address}/invocations"))
                .header("accept", "text/event-stream")
                .json(&json!({"prompt": "next"}))
                .send()
                .await
                .unwrap();
            if response.status() == reqwest::StatusCode::OK {
                return response.text().await.unwrap();
            }
            tokio::time::sleep(SETTLE).await;
        }
    })
    .await
    .expect("the slot was freed");
    assert!(fresh.contains(r#""response":"fresh""#), "{fresh}");
}

#[tokio::test]
async fn a_bounded_run_whose_client_disconnects_while_stalled_stops_without_the_send_timeout() {
    let deltas: Vec<String> = (0..SLOW_DELTAS)
        .map(|index| format!("{index:06}:{}", "x".repeat(SLOW_DELTA_BYTES)))
        .collect();
    let mut turn: Vec<MockStreamEvent> = deltas
        .iter()
        .map(|delta| MockStreamEvent::text(delta.clone()))
        .collect();
    turn.push(MockStreamEvent::final_response_with_default_usage());
    let model = MockCompletionModel::from_stream_turns([
        turn,
        vec![
            MockStreamEvent::text("fresh"),
            MockStreamEvent::final_response_with_default_usage(),
        ],
    ]);
    let count = Arc::new(AtomicUsize::new(0));
    let agent = AgentBuilder::new(model)
        .add_hook(Pulled {
            count: Arc::clone(&count),
            at: usize::MAX,
            reached: Arc::new(Notify::new()),
        })
        .build();
    // The default send timeout (60 s) is kept, so only the disconnect can stop
    // the run within the bound below.
    let app = AgentCoreApp::new(agent)
        .event_buffer(DEFAULT_EVENT_BUFFER)
        .max_concurrent_tasks(1);
    let address = serve(app).await;
    let mut socket = connect(address, None).await;
    send(&mut socket, json!({"prompt": "long"}).to_string()).await;

    // The client reads nothing, so the run stalls on the full queue.
    let pulled = timeout(RUN_LIMIT, settled(&count))
        .await
        .expect("the run stopped pulling deltas");
    assert!(
        pulled < SLOW_DELTAS / 2,
        "the run pulled {pulled} of {SLOW_DELTAS} deltas while the client was not reading"
    );

    // The client goes away. The run stops, and its slot frees, well before the
    // send timeout would have stopped it.
    drop(socket);
    let fresh = timeout(Duration::from_secs(10), async {
        loop {
            let response = reqwest::Client::new()
                .post(format!("http://{address}/invocations"))
                .header("accept", "text/event-stream")
                .json(&json!({"prompt": "next"}))
                .send()
                .await
                .unwrap();
            if response.status() == reqwest::StatusCode::OK {
                return response.text().await.unwrap();
            }
            tokio::time::sleep(SETTLE).await;
        }
    })
    .await
    .expect("the disconnected run did not free its slot");
    assert!(fresh.contains(r#""response":"fresh""#), "{fresh}");
}
