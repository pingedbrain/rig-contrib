//! The v0.3 surface, the bearer token and the client timeout, over loopback.
#![cfg(not(target_family = "wasm"))]

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, ensure};
use rig_a2a::a2a::TaskState;
use rig_a2a::{A2aServer, RemoteAgent, RemoteError, V03_PATH};
use rig_agent::{Agent, AgentBuilder};
use rig_core::test_utils::{MockCompletionModel, MockStreamEvent};
use rig_core::tool::{Tool, ToolContext, ToolExecutionError};
use tokio::sync::Notify;

/// Bind first, then build the server at the bound URL.
async fn serve_agent(agent: Agent, token: Option<&str>) -> anyhow::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let mut server = A2aServer::new(agent, &url);
    if let Some(token) = token {
        server = server.bearer_token(token);
    }
    let app = server.into_router();
    tokio::spawn(async move { rig_a2a::axum::serve(listener, app).await });
    Ok(url)
}

fn echo(replies: &[&str]) -> Agent {
    let turns = replies.iter().map(|text| {
        vec![
            MockStreamEvent::text(*text),
            MockStreamEvent::final_response_with_default_usage(),
        ]
    });
    AgentBuilder::new(MockCompletionModel::from_stream_turns(turns))
        .name("Echo")
        .description("Says things back.")
        .build()
}

#[tokio::test]
async fn a_v03_client_talks_to_the_v03_surface() -> anyhow::Result<()> {
    let url = serve_agent(echo(&["Hello", "Again"]), None).await?;

    // The v0.3 card is published under the prefix, in v0.3 shape.
    let card: serde_json::Value =
        reqwest::get(format!("{url}{V03_PATH}/.well-known/agent-card.json"))
            .await?
            .json()
            .await?;
    let field = |name: &str| card.get(name).and_then(serde_json::Value::as_str);
    ensure!(
        field("protocolVersion") == Some("0.3.0")
            && field("url") == Some(format!("{url}{V03_PATH}").as_str()),
        "{card}"
    );

    let agent = RemoteAgent::connect(&format!("{url}{V03_PATH}")).await?;
    ensure!(agent.card().name == "Echo");
    let first = agent.send("Hi", None).await?;
    ensure!(
        first.text == "Hello" && first.state == Some(TaskState::Completed),
        "{first:?}"
    );
    let second = agent.send("More", first.context_id.as_deref()).await?;
    ensure!(
        second.text == "Again" && second.context_id == first.context_id,
        "{second:?}"
    );
    Ok(())
}

#[tokio::test]
async fn v03_streams_as_server_sent_events() -> anyhow::Result<()> {
    let url = serve_agent(echo(&["Hel"]), None).await?;
    let body = serde_json::json!({
        "jsonrpc": "2.0", "id": 7, "method": "message/stream",
        "params": {"message": {"kind": "message", "role": "user", "messageId": "m1",
            "parts": [{"kind": "text", "text": "Hi"}]}}
    });
    let text = reqwest::Client::new()
        .post(format!("{url}{V03_PATH}"))
        .json(&body)
        .send()
        .await?
        .text()
        .await?;
    let events: Vec<serde_json::Value> = text
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(|data| serde_json::from_str(data.trim()))
        .collect::<Result<_, _>>()?;
    let kinds: Vec<&str> = events
        .iter()
        .filter_map(|e| e.pointer("/result/kind")?.as_str())
        .collect();
    ensure!(kinds.first() == Some(&"task"), "{kinds:?}");
    ensure!(kinds.contains(&"artifact-update"), "{kinds:?}");
    let last = events.last().context("no events")?;
    let at = |pointer: &str| last.pointer(pointer).cloned();
    ensure!(
        at("/id") == Some(7.into()),
        "frames answer the request id: {last}"
    );
    ensure!(
        at("/result/kind") == Some("status-update".into())
            && at("/result/status/state") == Some("completed".into())
            && at("/result/final") == Some(true.into()),
        "{last}"
    );
    Ok(())
}

#[tokio::test]
async fn unknown_v03_methods_are_json_rpc_errors() -> anyhow::Result<()> {
    let url = serve_agent(echo(&[]), None).await?;
    let response: serde_json::Value = reqwest::Client::new()
        .post(format!("{url}{V03_PATH}"))
        .json(&serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "nope", "params": {}}))
        .send()
        .await?
        .json()
        .await?;
    ensure!(
        response.pointer("/error/code") == Some(&(-32601).into()),
        "{response}"
    );
    Ok(())
}

#[tokio::test]
async fn the_bearer_token_guards_calls_but_not_cards() -> anyhow::Result<()> {
    let url = serve_agent(echo(&["v1", "v03"]), Some("s3cret")).await?;

    // Cards stay public and declare the scheme.
    for path in ["", V03_PATH] {
        let card: serde_json::Value =
            reqwest::get(format!("{url}{path}/.well-known/agent-card.json"))
                .await?
                .error_for_status()?
                .json()
                .await?;
        ensure!(
            card.pointer("/securitySchemes/bearer")
                .is_some_and(serde_json::Value::is_object),
            "{path}: {card}"
        );
    }

    // One raw call per path with the given `Authorization` value.
    async fn call(url: &str, path: &str, auth: Option<&str>) -> anyhow::Result<reqwest::Response> {
        let mut request = reqwest::Client::new()
            .post(format!("{url}{path}"))
            .header("A2A-Version", "1.0")
            .json(&serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "message/send", "params": {}}));
        if let Some(auth) = auth {
            request = request.header(reqwest::header::AUTHORIZATION, auth);
        }
        Ok(request.send().await?)
    }

    // Without a token, or with a wrong one: 401 with the challenge, on both versions.
    for path in ["/jsonrpc", V03_PATH] {
        for auth in [None, Some("Bearer guess")] {
            let refused = call(&url, path, auth).await?;
            ensure!(
                refused.status() == reqwest::StatusCode::UNAUTHORIZED,
                "{path} with {auth:?}: status {}",
                refused.status()
            );
            ensure!(
                refused.headers().get("www-authenticate").is_some(),
                "{path} with {auth:?}: no challenge"
            );
        }
    }

    // The scheme is case-insensitive, as RFC 9110 has it: the call reaches the handler.
    for auth in ["bearer s3cret", "BEARER s3cret"] {
        let passed = call(&url, V03_PATH, Some(auth)).await?;
        ensure!(
            passed.status().is_success(),
            "{auth}: status {}",
            passed.status()
        );
        let body: serde_json::Value = passed.json().await?;
        ensure!(
            body.get("jsonrpc") == Some(&"2.0".into()),
            "{auth}: not a JSON-RPC answer: {body}"
        );
    }

    // With it: answered.
    for (path, expected) in [("", "v1"), (V03_PATH, "v03")] {
        let agent = RemoteAgent::builder(format!("{url}{path}"))
            .bearer_token("s3cret")
            .connect()
            .await?;
        let reply = agent.send("Hi", None).await?;
        ensure!(reply.text == expected, "{path}: {reply:?}");
    }
    Ok(())
}

/// A tool that never returns, so the remote run never ends.
struct Hang(Arc<Notify>);

impl Tool for Hang {
    const NAME: &'static str = "hang";
    type Args = serde_json::Value;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Never returns".into()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }

    async fn call(&self, _: &mut ToolContext, _: Self::Args) -> Result<String, Self::Error> {
        self.0.notified().await;
        Ok("unreachable".into())
    }
}

#[tokio::test]
async fn a_silent_remote_times_out() -> anyhow::Result<()> {
    let model = MockCompletionModel::from_stream_turns([vec![
        MockStreamEvent::tool_call("call-1", "hang", serde_json::json!({})),
        MockStreamEvent::final_response_with_default_usage(),
    ]]);
    let agent = AgentBuilder::new(model)
        .name("Slow")
        .tool(Hang(Arc::new(Notify::new())))
        .default_max_turns(2)
        .build();
    let url = serve_agent(agent, None).await?;

    let remote = RemoteAgent::builder(url)
        .timeout(Duration::from_millis(300))
        .connect()
        .await?;
    match remote.send("Hi", None).await {
        Err(RemoteError::Timeout(after)) => ensure!(after == Duration::from_millis(300)),
        other => anyhow::bail!("expected a timeout, got {other:?}"),
    }
    Ok(())
}
