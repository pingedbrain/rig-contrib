//! A small Chrome DevTools Protocol client over one WebSocket.
//!
//! Calls are sent one at a time. While a call waits for its reply, events are
//! read and kept: page loads, JavaScript dialogs (dismissed at once) and new
//! tabs opened by the page.

use std::collections::HashSet;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::http::Request;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
};

use crate::error::{BoxError, BrowserError};
use crate::json::field;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// The longest wait for one reply from the browser.
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);

/// The largest message and frame the browser may send, in bytes. A snapshot
/// or a screenshot fits well inside them.
const MAX_MESSAGE_BYTES: usize = 16 << 20;
const MAX_FRAME_BYTES: usize = 4 << 20;

/// Longest text of a dialog kept for the model, in characters.
const DIALOG_CHARS: usize = 1_000;

/// One connection to the browser, attached to one page.
pub(crate) struct Cdp {
    socket: Socket,
    next_id: u64,
    target: String,
    session: String,
    seen: HashSet<(String, String)>,
    dialog: Option<String>,
    new_targets: Vec<String>,
}

impl Cdp {
    /// Opens the WebSocket. `request` carries the signed headers.
    pub(crate) async fn open(
        request: Request<()>,
        connector: Option<Connector>,
    ) -> Result<Self, BrowserError> {
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_FRAME_BYTES));
        let (socket, _) = connect_async_tls_with_config(request, Some(config), false, connector)
            .await
            .map_err(|error| BrowserError::Connect(boxed(error)))?;
        Ok(Self {
            socket,
            next_id: 1,
            target: String::new(),
            session: String::new(),
            seen: HashSet::new(),
            dialog: None,
            new_targets: Vec::new(),
        })
    }

    /// Enables the browser-wide events and attaches to a page: the first page
    /// target, or a new blank one when there is none.
    pub(crate) async fn attach_first_page(&mut self) -> Result<(), BrowserError> {
        self.send("Target.setDiscoverTargets", json!({"discover": true}), None)
            .await?;
        self.send(
            "Browser.setDownloadBehavior",
            json!({"behavior": "deny"}),
            None,
        )
        .await?;
        let targets = self.send("Target.getTargets", json!({}), None).await?;
        let page = field(&targets, "targetInfos")
            .as_array()
            .into_iter()
            .flatten()
            .find(|info| *field(info, "type") == "page")
            .and_then(|info| field(info, "targetId").as_str())
            .map(str::to_owned);
        let target = match page {
            Some(target) => target,
            None => {
                let created = self
                    .send("Target.createTarget", json!({"url": "about:blank"}), None)
                    .await?;
                string_field(&created, "targetId")?
            }
        };
        self.attach(&target).await
    }

    /// Attaches to `target` with a flat session and enables the page domains.
    pub(crate) async fn attach(&mut self, target: &str) -> Result<(), BrowserError> {
        let attached = self
            .send(
                "Target.attachToTarget",
                json!({"targetId": target, "flatten": true}),
                None,
            )
            .await?;
        self.target = target.to_owned();
        self.session = string_field(&attached, "sessionId")?;
        self.seen.clear();
        for method in [
            "Page.enable",
            "DOM.enable",
            "Accessibility.enable",
            "Runtime.enable",
        ] {
            self.call(method, json!({})).await?;
        }
        Ok(())
    }

    /// Sends a call on the attached page and returns its result.
    pub(crate) async fn call(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<Value, BrowserError> {
        let session = self.session.clone();
        self.send(method, params, Some(session)).await
    }

    /// Forgets the events seen so far. Call before an action, so a wait only
    /// sees events the action caused.
    pub(crate) fn clear_seen(&mut self) {
        self.seen.clear();
    }

    /// Waits until `method` has been seen on the page, or `timeout` passes.
    /// Returns whether it was seen.
    pub(crate) async fn wait_for(
        &mut self,
        method: &str,
        timeout: Duration,
    ) -> Result<bool, BrowserError> {
        let key = (self.session.clone(), method.to_owned());
        if self.seen.contains(&key) {
            return Ok(true);
        }
        let deadline = deadline_after(timeout);
        loop {
            let Some(frame) = self.next_frame(deadline).await? else {
                return Ok(false);
            };
            self.note(&frame).await?;
            if self.seen.contains(&key) {
                return Ok(true);
            }
        }
    }

    /// The text of a JavaScript dialog that was dismissed since the last call.
    pub(crate) fn take_dialog(&mut self) -> Option<String> {
        self.dialog.take()
    }

    /// The target id of a new tab opened by the page, if one was opened.
    pub(crate) fn take_new_target(&mut self) -> Option<String> {
        if self.new_targets.is_empty() {
            None
        } else {
            Some(self.new_targets.remove(0))
        }
    }

    async fn send(
        &mut self,
        method: &str,
        params: Value,
        session: Option<String>,
    ) -> Result<Value, BrowserError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut message = json!({"id": id, "method": method, "params": params});
        if let (Some(session), Some(map)) = (session, message.as_object_mut()) {
            map.insert("sessionId".into(), Value::String(session));
        }
        self.socket
            .send(Message::Text(message.to_string().into()))
            .await
            .map_err(|error| BrowserError::Connect(boxed(error)))?;
        let deadline = deadline_after(REPLY_TIMEOUT);
        loop {
            let Some(frame) = self.next_frame(deadline).await? else {
                return Err(BrowserError::Protocol(format!(
                    "{method} did not answer in time"
                )));
            };
            if field(&frame, "id").as_u64() == Some(id) {
                if let Some(error) = frame.get("error") {
                    let text = field(error, "message").as_str().unwrap_or("unknown error");
                    return Err(BrowserError::Protocol(format!("{method}: {text}")));
                }
                return Ok(frame.get("result").cloned().unwrap_or(Value::Null));
            }
            self.note(&frame).await?;
        }
    }

    /// Reads the next JSON frame, or `None` when `deadline` passes first.
    async fn next_frame(&mut self, deadline: Instant) -> Result<Option<Value>, BrowserError> {
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let next = match tokio::time::timeout(remaining, self.socket.next()).await {
                Err(_) => return Ok(None),
                Ok(next) => next,
            };
            match next {
                None | Some(Ok(Message::Close(_))) => {
                    return Err(BrowserError::Connect(boxed(ClosedError)));
                }
                Some(Err(error)) => return Err(BrowserError::Connect(boxed(error))),
                Some(Ok(Message::Text(text))) => {
                    let frame = serde_json::from_str(text.as_str())
                        .map_err(|_| BrowserError::Protocol("unreadable message".into()))?;
                    return Ok(Some(frame));
                }
                Some(Ok(_)) => continue,
            }
        }
    }

    /// Records an event, and handles the ones that need a reply.
    async fn note(&mut self, frame: &Value) -> Result<(), BrowserError> {
        let Some(method) = field(frame, "method").as_str() else {
            return Ok(());
        };
        let session = field(frame, "sessionId").as_str().unwrap_or("").to_owned();
        match method {
            "Target.targetCreated" => {
                let info = &field(field(frame, "params"), "targetInfo");
                if *field(info, "type") == "page"
                    && field(info, "openerId").as_str() == Some(self.target.as_str())
                    && let Some(id) = field(info, "targetId").as_str()
                {
                    self.new_targets.push(id.to_owned());
                }
            }
            "Page.javascriptDialogOpening" if session == self.session => {
                let message = field(field(frame, "params"), "message")
                    .as_str()
                    .unwrap_or("");
                self.dialog = Some(message.chars().take(DIALOG_CHARS).collect());
                // Dismiss it now, or the page stays blocked. The reply is not awaited.
                let id = self.next_id;
                self.next_id += 1;
                let dismiss = json!({
                    "id": id,
                    "method": "Page.handleJavaScriptDialog",
                    "params": {"accept": false},
                    "sessionId": session,
                });
                self.socket
                    .send(Message::Text(dismiss.to_string().into()))
                    .await
                    .map_err(|error| BrowserError::Connect(boxed(error)))?;
            }
            _ => {}
        }
        if session == self.session {
            self.seen.insert((session, method.to_owned()));
        }
        Ok(())
    }
}

/// The instant `timeout` from now. A timeout too long for the clock is clamped
/// to a day, rather than panicking on the addition.
pub(crate) fn deadline_after(timeout: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(timeout)
        .unwrap_or_else(|| now + Duration::from_secs(86_400))
}

fn string_field(value: &Value, field: &str) -> Result<String, BrowserError> {
    value[field]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| BrowserError::Protocol(format!("the browser sent no {field}")))
}

fn boxed<E>(error: E) -> BoxError
where
    E: std::error::Error + Send + Sync + 'static,
{
    Box::new(error)
}

/// The error for a socket the other end closed.
#[derive(Debug)]
struct ClosedError;

impl std::fmt::Display for ClosedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the browser closed the connection")
    }
}

impl std::error::Error for ClosedError {}
