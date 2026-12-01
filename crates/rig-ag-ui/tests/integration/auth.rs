//! Bearer token and allowed hosts, both refused before the agent runs.

use anyhow::ensure;
use rig_ag_ui::AgUiServer;
use rig_agent::AgentBuilder;
use rig_core::test_utils::{MockCompletionModel, MockStreamEvent};
use serde_json::json;

use crate::{post, run_input, spawn};

fn agent() -> rig_agent::Agent {
    AgentBuilder::new(MockCompletionModel::from_stream_turns(Vec::<
        Vec<MockStreamEvent>,
    >::new()))
    .name("Helper")
    .build()
}

#[tokio::test]
async fn bearer_token_is_required_when_set() -> anyhow::Result<()> {
    let url = spawn(AgUiServer::new(agent()).bearer_token("s3cret")).await?;
    let body = run_input("run-1", json!([]));
    ensure!(
        post(&url, &body, None).await?.status() == 401,
        "no token is 401"
    );
    ensure!(
        post(&url, &body, Some("wrong")).await?.status() == 401,
        "a wrong token is 401"
    );
    ensure!(
        post(&url, &body, Some("s3cret")).await?.status() == 200,
        "the right token is served"
    );
    Ok(())
}

#[tokio::test]
async fn an_unlisted_host_is_refused() -> anyhow::Result<()> {
    let url = spawn(AgUiServer::new(agent()).allowed_hosts(["example.test"])).await?;
    let body = run_input("run-1", json!([]));
    ensure!(
        post(&url, &body, None).await?.status() == 403,
        "the Host is not listed"
    );

    let url = spawn(AgUiServer::new(agent()).allowed_hosts(["127.0.0.1"])).await?;
    ensure!(
        post(&url, &body, None).await?.status() == 200,
        "the listed Host is served"
    );
    Ok(())
}
