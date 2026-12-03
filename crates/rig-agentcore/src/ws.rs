//! `GET /ws`: a WebSocket where each text message is one `/invocations` body,
//! and the answer comes back as frames.

use std::time::Duration;

use axum::extract::State;
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::response::Response;
use serde::Deserialize;
use serde_json::json;

use crate::app::AgentCoreApp;
use crate::events::{Events, spawn_events};
use crate::history::local_id;
use crate::run::{BUSY, session_header, start_run};

/// Text deltas that arrive within this window go out in one frame, so a model
/// that streams a token at a time sends at most 100 text frames a second. The
/// WebSocket frame rate limit is 250 frames a second per connection.
const TEXT_WINDOW: Duration = Duration::from_millis(10);

/// Text gathered into one frame stops at this many bytes, well under the
/// 64 KB frame limit.
const TEXT_FRAME_BYTES: usize = 16 * 1024;

/// The WebSocket frame size limit AgentCore Runtime enforces.
const MAX_FRAME_BYTES: usize = 64 * 1024;

const BINARY: &str = "binary messages are not supported; send a text message holding a JSON object";
const BAD_MESSAGE: &str = "the message must be a JSON object with a \"prompt\" string";

/// A text message on `/ws`: the `/invocations` body, with the session it
/// names when the upgrade request named none.
#[derive(Deserialize)]
struct WsRequest {
    prompt: String,
    session_id: Option<String>,
}

/// The run in flight on a connection.
struct Running {
    session: String,
    events: Events,
    /// Text read but not yet sent. It lives here, not in [`next_event`], so a
    /// call that is dropped mid-gather loses nothing.
    pending: String,
    /// When `pending` is sent. Kept here, not as a sleep in [`next_event`], so
    /// a call dropped by a client ping does not push the deadline back.
    flush_at: Option<tokio::time::Instant>,
    /// An event read while text was gathered, sent on the next call.
    stashed: Option<serde_json::Value>,
}

/// `GET /ws`: the WebSocket upgrade. Each text message is one `/invocations`
/// body, and its session is the one named by the upgrade's session header,
/// else the `session_id` in the message, else a fresh id shared by the
/// connection. Replies are `agent_text`, `agent_response` and `error` frames,
/// each carrying `session_id` and `message_type`. A message is limited to
/// `max_request_bytes`. Events queue without a limit unless
/// [`AgentCoreApp::event_buffer`] bounds them.
pub(crate) async fn socket(
    State(app): State<AgentCoreApp>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let limit = app.inner.max_request_bytes;
    let named = session_header(&headers);
    upgrade
        .max_message_size(limit)
        .max_frame_size(limit)
        .on_upgrade(move |socket| converse(app, headers, named, socket))
}

/// One connection. A run's frames go out as they come, while the socket is
/// still read, so pings are answered and a close is seen during a run. A
/// message that arrives during a run gets a busy error frame: a connection has
/// at most one run in flight. A message that cannot be used gets an error
/// frame, and the connection stays open. When the connection ends, its run is
/// cancelled.
async fn converse(
    app: AgentCoreApp,
    headers: HeaderMap,
    named: Option<String>,
    mut socket: WebSocket,
) {
    let limit = app.inner.max_request_bytes;
    // The session for messages that name none, when the upgrade named none.
    let fallback = local_id();
    let mut running: Option<Running> = None;
    loop {
        tokio::select! {
            incoming = socket.recv() => {
                let text = match incoming {
                    Some(Ok(WsMessage::Text(text))) => text,
                    Some(Ok(WsMessage::Close(_))) | None => break,
                    // Ping and pong are answered by the socket itself.
                    Some(Ok(WsMessage::Ping(_) | WsMessage::Pong(_))) => continue,
                    Some(Ok(WsMessage::Binary(_))) => {
                        if !send(&mut socket, error_frame(BINARY)).await {
                            break;
                        }
                        continue;
                    }
                    // Over the message limit, or a broken frame: say why, then close.
                    Some(Err(_)) => {
                        let frame = error_frame(&format!(
                            "the message could not be read; a message is limited to {limit} bytes"
                        ));
                        let _ = send(&mut socket, frame).await;
                        break;
                    }
                };
                if running.is_some() {
                    if !send(&mut socket, error_frame(BUSY)).await {
                        break;
                    }
                    continue;
                }
                let request = match serde_json::from_str::<WsRequest>(text.as_str()) {
                    Ok(request) => request,
                    Err(_) => {
                        if !send(&mut socket, error_frame(BAD_MESSAGE)).await {
                            break;
                        }
                        continue;
                    }
                };
                let session = named
                    .clone()
                    .or_else(|| request.session_id.filter(|id| !id.is_empty()))
                    .unwrap_or_else(|| fallback.clone());
                match start_run(&app, &headers, session.clone(), request.prompt) {
                    Some(run) => {
                        running = Some(Running {
                            session,
                            events: spawn_events(app.clone(), run, true),
                            pending: String::new(),
                            flush_at: None,
                            stashed: None,
                        });
                    }
                    None => {
                        if !send(&mut socket, error_frame(BUSY)).await {
                            break;
                        }
                    }
                }
            }
            next = next_event(&mut running), if running.is_some() => match next {
                Some(frame) => {
                    if !send(&mut socket, frame).await {
                        break;
                    }
                }
                None => running = None,
            },
        }
    }
}

/// Send one JSON frame. False when the client has gone.
async fn send(socket: &mut WebSocket, frame: serde_json::Value) -> bool {
    socket
        .send(WsMessage::Text(frame.to_string().into()))
        .await
        .is_ok()
}

/// The next frame of the run in flight, or `None` when that run has ended.
/// Waits forever when no run is in flight; the caller's condition rules that out.
///
/// Cancel-safe: the caller may drop this future at any await point. Text is
/// kept in [`Running::pending`] as soon as it is read, and its deadline in
/// [`Running::flush_at`].
async fn next_event(running: &mut Option<Running>) -> Option<serde_json::Value> {
    let Some(run) = running else {
        return std::future::pending().await;
    };
    if run.pending.is_empty() {
        let event = match run.stashed.take() {
            Some(event) => event,
            None => run.events.recv().await?,
        };
        match text_of(&event) {
            Some(text) => {
                run.pending.push_str(text);
                run.flush_at = Some(tokio::time::Instant::now() + TEXT_WINDOW);
            }
            None => return Some(frame(&event, &run.session)),
        }
    }
    let flush_at = *run
        .flush_at
        .get_or_insert_with(|| tokio::time::Instant::now() + TEXT_WINDOW);
    while run.pending.len() < TEXT_FRAME_BYTES && run.stashed.is_none() {
        tokio::select! {
            () = tokio::time::sleep_until(flush_at) => break,
            next = run.events.recv() => match next {
                None => break,
                Some(next) => match text_of(&next) {
                    Some(more) => run.pending.push_str(more),
                    None => run.stashed = Some(next),
                },
            },
        }
    }
    run.flush_at = None;
    let text = std::mem::take(&mut run.pending);
    Some(frame(&json!({"text": text}), &run.session))
}

fn text_of(event: &serde_json::Value) -> Option<&str> {
    event.get("text").and_then(serde_json::Value::as_str)
}

/// An event from [`spawn_events`] as a frame: the same object, with the session and
/// the kind of message it is. A frame over the 64 KB limit becomes an error
/// frame, since the connection would otherwise be closed.
fn frame(event: &serde_json::Value, session: &str) -> serde_json::Value {
    let kind = if event.get("error").is_some() {
        "error"
    } else if event.get("response").is_some() {
        "agent_response"
    } else {
        "agent_text"
    };
    let mut frame = event.clone();
    if let Some(object) = frame.as_object_mut() {
        object.insert("session_id".to_owned(), json!(session));
        object.insert("message_type".to_owned(), json!(kind));
    }
    if frame.to_string().len() > MAX_FRAME_BYTES {
        return error_frame(
            "the reply is larger than the 64 KB WebSocket frame limit; its text was streamed in agent_text frames, or use /invocations",
        );
    }
    frame
}

fn error_frame(message: &str) -> serde_json::Value {
    json!({"error": message, "status": "error", "message_type": "error"})
}
