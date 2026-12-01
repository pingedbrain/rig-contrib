//! Integration tests: the router on a loopback port, with scripted models
//! and a real HTTP client reading the server-sent events.
#![cfg(not(target_family = "wasm"))]
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod auth;
mod errors;
mod frontend;
mod history;
mod limits;
mod serve;
mod tools;

use anyhow::Context as _;
use rig_ag_ui::AgUiServer;
use serde_json::{Value, json};

/// Serves `server` on a free loopback port and returns its base URL.
pub async fn spawn(server: AgUiServer) -> anyhow::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let app = server.into_router();
    tokio::spawn(async move { rig_ag_ui::axum::serve(listener, app).await });
    Ok(url)
}

/// A `RunAgentInput` with the given messages and no tools.
pub fn run_input(run: &str, messages: Value) -> Value {
    json!({"threadId": "thread-1", "runId": run, "messages": messages})
}

/// Posts one run and returns the response, without reading the body.
pub async fn post(
    url: &str,
    body: &Value,
    token: Option<&str>,
) -> anyhow::Result<reqwest::Response> {
    let mut request = reqwest::Client::new()
        .post(format!("{url}/"))
        .header("accept", "text/event-stream")
        .json(body);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    request.send().await.context("the run request failed")
}

/// Posts one run and reads its events. Fails unless the status is 200.
pub async fn run(url: &str, body: &Value) -> anyhow::Result<(String, Vec<Value>)> {
    let response = post(url, body, None).await?;
    let status = response.status();
    anyhow::ensure!(status == 200, "status {status}");
    let text = response.text().await?;
    let events = sse_events(&text)?;
    Ok((text, events))
}

/// The JSON object of each `data:` line, in order.
pub fn sse_events(text: &str) -> anyhow::Result<Vec<Value>> {
    text.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|data| serde_json::from_str(data).with_context(|| format!("not JSON: {data}")))
        .collect()
}

/// The event types, in order.
pub fn kinds(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .map(|event| event["type"].as_str().unwrap_or_default())
        .collect()
}
