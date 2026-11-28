//! The `Host` allowlist: loopback names by default, a list that replaces
//! them, and a switch that turns the check off.

use anyhow::ensure;
use rig_a2a::{A2aServer, RemoteAgent};
use rig_agent::{Agent, AgentBuilder};
use rig_core::test_utils::{MockCompletionModel, MockStreamEvent};

/// Bind first, then build the server at the bound URL, with `configure` applied.
async fn serve_agent(
    agent: Agent,
    configure: impl FnOnce(A2aServer) -> A2aServer,
) -> anyhow::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let app = configure(A2aServer::new(agent, &url)).into_router();
    tokio::spawn(async move { rig_a2a::axum::serve(listener, app).await });
    Ok(url)
}

fn echo(text: &str) -> Agent {
    let turns = [vec![
        MockStreamEvent::text(text),
        MockStreamEvent::final_response_with_default_usage(),
    ]];
    AgentBuilder::new(MockCompletionModel::from_stream_turns(turns))
        .name("Echo")
        .description("Says things back.")
        .build()
}

/// Status of a card request sent with the given `Host` header.
async fn card_status(url: &str, host: &str) -> anyhow::Result<reqwest::StatusCode> {
    let response = reqwest::Client::new()
        .get(format!("{url}/.well-known/agent-card.json"))
        .header(reqwest::header::HOST, host)
        .send()
        .await?;
    Ok(response.status())
}

fn port_of(url: &str) -> &str {
    url.rsplit(':').next().unwrap_or_default()
}

#[tokio::test]
async fn by_default_loopback_names_pass_with_any_port() -> anyhow::Result<()> {
    let url = serve_agent(echo("Hi"), |server| server).await?;
    let port = port_of(&url);

    ensure!(card_status(&url, &format!("localhost:{port}")).await? == 200);
    ensure!(card_status(&url, &format!("LOCALHOST:{port}")).await? == 200);
    ensure!(card_status(&url, "127.0.0.1").await? == 200);
    ensure!(card_status(&url, &format!("[::1]:{port}")).await? == 200);

    // A client built from the URL sends a loopback Host, so it gets through.
    let agent = RemoteAgent::connect(&url).await?;
    ensure!(agent.send("Hi", None).await?.text == "Hi");
    Ok(())
}

#[tokio::test]
async fn by_default_another_host_gets_403_before_the_agent_runs() -> anyhow::Result<()> {
    let url = serve_agent(echo("Hello"), |server| server).await?;

    ensure!(card_status(&url, "evil.example").await? == 403);

    let refused = reqwest::Client::new()
        .post(format!("{url}/rest/message:send"))
        .header(reqwest::header::HOST, "evil.example")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await?;
    ensure!(refused.status() == 403, "{}", refused.status());
    let body = refused.text().await?;
    ensure!(body.contains("Host not allowed"), "{body}");
    Ok(())
}

#[tokio::test]
async fn allow_any_host_turns_the_check_off() -> anyhow::Result<()> {
    let url = serve_agent(echo("Hi"), |server| server.allow_any_host()).await?;

    ensure!(card_status(&url, "evil.example").await? == 200);
    let agent = RemoteAgent::connect(&url).await?;
    ensure!(agent.send("Hi", None).await?.text == "Hi");
    Ok(())
}

#[tokio::test]
async fn an_explicit_list_replaces_the_default() -> anyhow::Result<()> {
    let url = serve_agent(echo("Hello"), |server| {
        server.allowed_hosts(["agent.example.com"])
    })
    .await?;
    let port = port_of(&url);

    ensure!(card_status(&url, "agent.example.com").await? == 200);
    ensure!(card_status(&url, &format!("localhost:{port}")).await? == 403);
    Ok(())
}
