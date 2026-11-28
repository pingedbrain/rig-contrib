//! The authenticated extended agent card, over loopback.
#![cfg(not(target_family = "wasm"))]

use anyhow::ensure;
use rig_a2a::A2aServer;
use rig_agent::{Agent, AgentBuilder};
use rig_core::test_utils::{MockCompletionModel, MockStreamEvent};

const TOKEN: &str = "s3cret";

fn agent() -> Agent {
    AgentBuilder::new(MockCompletionModel::from_stream_turns(Vec::<
        Vec<MockStreamEvent>,
    >::new()))
    .name("Echo")
    .description("Says things back.")
    .build()
}

/// Bind first, then build the server at the bound URL. The extended card is
/// the public card renamed, so tests can tell the two apart.
async fn serve(token: Option<&str>, extended: bool) -> anyhow::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let mut server = A2aServer::new(agent(), &url);
    if let Some(token) = token {
        server = server.bearer_token(token);
    }
    if extended {
        let mut card = server.card().clone();
        card.name = "Internal Echo".to_owned();
        server = server.extended_card(card);
    }
    let app = server.into_router();
    tokio::spawn(async move { rig_a2a::axum::serve(listener, app).await });
    Ok(url)
}

async fn public_card(url: &str) -> anyhow::Result<serde_json::Value> {
    Ok(reqwest::get(format!("{url}/.well-known/agent-card.json"))
        .await?
        .json()
        .await?)
}

fn advertised(card: &serde_json::Value) -> Option<bool> {
    card.pointer("/capabilities/extendedAgentCard")
        .and_then(serde_json::Value::as_bool)
}

/// Fetches the extended card over the HTTP+JSON binding.
async fn rest_fetch(url: &str, bearer: Option<&str>) -> anyhow::Result<reqwest::Response> {
    let mut request = reqwest::Client::new()
        .get(format!("{url}/rest/extendedAgentCard"))
        .header("A2A-Version", "1.0");
    if let Some(token) = bearer {
        request = request.bearer_auth(token);
    }
    Ok(request.send().await?)
}

/// Fetches the extended card over the JSON-RPC binding.
async fn rpc_fetch(url: &str, bearer: Option<&str>) -> anyhow::Result<reqwest::Response> {
    let body = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "GetExtendedAgentCard", "params": {}
    });
    let mut request = reqwest::Client::new()
        .post(format!("{url}/jsonrpc"))
        .header("A2A-Version", "1.0")
        .json(&body);
    if let Some(token) = bearer {
        request = request.bearer_auth(token);
    }
    Ok(request.send().await?)
}

#[tokio::test]
async fn the_capability_is_absent_by_default() -> anyhow::Result<()> {
    let url = serve(Some(TOKEN), false).await?;
    let card = public_card(&url).await?;
    ensure!(advertised(&card).is_none(), "{card}");
    Ok(())
}

#[tokio::test]
async fn the_public_card_advertises_the_extended_card() -> anyhow::Result<()> {
    let url = serve(Some(TOKEN), true).await?;
    let card = public_card(&url).await?;
    ensure!(advertised(&card) == Some(true), "{card}");
    // The public card itself is not replaced.
    ensure!(card.get("name").and_then(serde_json::Value::as_str) == Some("Echo"));
    Ok(())
}

#[tokio::test]
async fn rest_serves_the_extended_card_only_with_the_bearer() -> anyhow::Result<()> {
    let url = serve(Some(TOKEN), true).await?;
    let refused = rest_fetch(&url, None).await?;
    ensure!(refused.status() == reqwest::StatusCode::UNAUTHORIZED);
    let wrong = rest_fetch(&url, Some("nope")).await?;
    ensure!(wrong.status() == reqwest::StatusCode::UNAUTHORIZED);

    let served = rest_fetch(&url, Some(TOKEN)).await?;
    ensure!(served.status().is_success(), "{}", served.status());
    let card: serde_json::Value = served.json().await?;
    ensure!(
        card.get("name").and_then(serde_json::Value::as_str) == Some("Internal Echo"),
        "{card}"
    );
    Ok(())
}

#[tokio::test]
async fn jsonrpc_serves_the_extended_card_only_with_the_bearer() -> anyhow::Result<()> {
    let url = serve(Some(TOKEN), true).await?;
    let refused = rpc_fetch(&url, None).await?;
    ensure!(refused.status() == reqwest::StatusCode::UNAUTHORIZED);

    let served = rpc_fetch(&url, Some(TOKEN)).await?;
    ensure!(served.status().is_success(), "{}", served.status());
    let body: serde_json::Value = served.json().await?;
    ensure!(
        body.pointer("/result/name")
            .and_then(serde_json::Value::as_str)
            == Some("Internal Echo"),
        "{body}"
    );
    Ok(())
}

#[tokio::test]
async fn without_a_bearer_token_the_extended_card_stays_off() -> anyhow::Result<()> {
    let url = serve(None, true).await?;
    let card = public_card(&url).await?;
    ensure!(advertised(&card).is_none(), "{card}");
    // Not served without auth, and nothing to serve with auth either.
    let rest = rest_fetch(&url, Some(TOKEN)).await?;
    ensure!(!rest.status().is_success(), "{}", rest.status());
    let rpc: serde_json::Value = rpc_fetch(&url, Some(TOKEN)).await?.json().await?;
    ensure!(rpc.get("result").is_none(), "{rpc}");
    Ok(())
}
