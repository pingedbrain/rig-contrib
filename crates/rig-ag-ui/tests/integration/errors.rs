//! Errors: input refused before the stream, and provider failures as
//! `RUN_ERROR` without the provider's text.

use anyhow::ensure;
use rig_ag_ui::AgUiServer;
use rig_agent::AgentBuilder;
use rig_core::test_utils::{MockCompletionModel, MockStreamEvent};
use serde_json::json;

use crate::{kinds, post, run_input, spawn};

async fn raw(url: &str, body: &'static str) -> anyhow::Result<reqwest::StatusCode> {
    let response = reqwest::Client::new()
        .post(format!("{url}/"))
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await?;
    Ok(response.status())
}

fn agent() -> rig_agent::Agent {
    AgentBuilder::new(MockCompletionModel::from_stream_turns(Vec::<
        Vec<MockStreamEvent>,
    >::new()))
    .name("Helper")
    .build()
}

#[tokio::test]
async fn refused_input_is_an_http_error_with_no_stream() -> anyhow::Result<()> {
    let url = spawn(AgUiServer::new(agent())).await?;
    ensure!(raw(&url, "{").await? == 400, "bad JSON is 400");

    let bad_field = json!({"threadId": 5, "runId": "r", "messages": []});
    let response = post(&url, &bad_field, None).await?;
    ensure!(
        response.status() == 422,
        "a bad field is 422, got {}",
        response.status()
    );

    let other_major =
        json!({"threadId": "t", "runId": "r", "messages": [], "protocolVersion": "2.0"});
    let response = post(&url, &other_major, None).await?;
    ensure!(
        response.status() == 400,
        "another major is 400, got {}",
        response.status()
    );
    Ok(())
}

#[tokio::test]
async fn a_newer_minor_version_is_served() -> anyhow::Result<()> {
    let url = spawn(AgUiServer::new(agent())).await?;
    let body = json!({"threadId": "t", "runId": "r", "messages": [], "protocolVersion": "1.7"});
    let response = post(&url, &body, None).await?;
    ensure!(
        response.status() == 200,
        "1.7 is served, got {}",
        response.status()
    );
    Ok(())
}

#[tokio::test]
async fn provider_failure_is_run_error_without_provider_text() -> anyhow::Result<()> {
    let model = MockCompletionModel::from_stream_turns([vec![MockStreamEvent::error(
        "internal-detail: key sk-test-do-not-leak",
    )]]);
    let url = spawn(AgUiServer::new(
        AgentBuilder::new(model).name("Helper").build(),
    ))
    .await?;

    let body = run_input("run-err", json!([{"role": "user", "content": "hi"}]));
    let response = post(&url, &body, None).await?;
    ensure!(response.status() == 200, "the run started, so 200");
    let text = response.text().await?;
    ensure!(
        !text.contains("sk-test-do-not-leak") && !text.contains("internal-detail"),
        "{text}"
    );
    let events = crate::sse_events(&text)?;
    let last = events.last().expect("a terminal event");
    ensure!(last["type"] == "RUN_ERROR", "{events:?}");
    let code = last["code"].as_str().unwrap_or_default();
    ensure!(
        [
            "rate_limited",
            "provider_auth",
            "provider_unavailable",
            "provider_rejected",
            "run_failed"
        ]
        .contains(&code),
        "a fixed code: {code}"
    );
    ensure!(kinds(&events).contains(&"RUN_STARTED"), "{events:?}");
    Ok(())
}
