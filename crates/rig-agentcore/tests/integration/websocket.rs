//! The `/ws` endpoint: one JSON prompt per text message, answered with frames
//! on scripted models, over a real WebSocket.

use std::net::SocketAddr;

use axum::http::{HeaderValue, StatusCode};
use futures::{SinkExt, StreamExt};
use rig_agent::AgentBuilder;
use rig_agentcore::{AgentCoreApp, SESSION_HEADER};
use rig_core::test_utils::{MockCompletionModel, MockStreamEvent};
use serde_json::{Value, json};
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

    assert_eq!(
        frames,
        vec![
            json!({"text": "Hel", "session_id": "s", "message_type": "agent_text"}),
            json!({"text": "lo.", "session_id": "s", "message_type": "agent_text"}),
            json!({"response": "Hello.", "session_id": "s", "message_type": "agent_response"}),
        ]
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
