//! The `GET /ping` health route of the HTTP router: off by default, and on
//! with `ping_route`, with no bearer token. `/mcp` keeps its guard.

use anyhow::ensure;
use reqwest::StatusCode;
use reqwest::header::HOST;
use rig_mcp_server::McpServer;

/// Binds first, then serves the router at the bound address.
async fn serve(server: McpServer) -> anyhow::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = server.into_router()?;
    tokio::spawn(async move { rig_mcp_server::axum::serve(listener, app).await });
    Ok(address.to_string())
}

#[tokio::test]
async fn ping_is_absent_unless_asked_for() -> anyhow::Result<()> {
    let address = serve(McpServer::new("test")).await?;
    let response = reqwest::get(format!("http://{address}/ping")).await?;
    ensure!(
        response.status() == StatusCode::NOT_FOUND,
        "{}",
        response.status()
    );
    Ok(())
}

#[tokio::test]
async fn ping_answers_healthy_json_without_a_bearer_token() -> anyhow::Result<()> {
    let address = serve(McpServer::new("test").bearer_token("secret").ping_route()).await?;
    let response = reqwest::get(format!("http://{address}/ping")).await?;
    ensure!(response.status() == StatusCode::OK, "{}", response.status());
    let type_ = response.headers()["content-type"].to_str()?.to_owned();
    ensure!(type_.starts_with("application/json"), "{type_}");
    let body: serde_json::Value = response.json().await?;
    ensure!(body == serde_json::json!({"status": "Healthy"}), "{body}");
    Ok(())
}

#[tokio::test]
async fn mcp_keeps_its_bearer_guard_with_ping_on() -> anyhow::Result<()> {
    let address = serve(McpServer::new("test").bearer_token("secret").ping_route()).await?;
    let response = reqwest::Client::new()
        .post(format!("http://{address}/mcp"))
        .header("accept", "application/json, text/event-stream")
        .send()
        .await?;
    ensure!(
        response.status() == StatusCode::UNAUTHORIZED,
        "{}",
        response.status()
    );
    Ok(())
}

#[tokio::test]
async fn ping_answers_any_host_while_mcp_still_checks_it() -> anyhow::Result<()> {
    let address = serve(McpServer::new("test").ping_route()).await?;
    let ping = reqwest::Client::new()
        .get(format!("http://{address}/ping"))
        .header(HOST, "not-allowed.example")
        .send()
        .await?;
    ensure!(ping.status() == StatusCode::OK, "{}", ping.status());
    let mcp = reqwest::Client::new()
        .post(format!("http://{address}/mcp"))
        .header(HOST, "not-allowed.example")
        .header("accept", "application/json, text/event-stream")
        .send()
        .await?;
    ensure!(mcp.status() == StatusCode::FORBIDDEN, "{}", mcp.status());
    Ok(())
}
