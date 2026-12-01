//! The `Host` allowlist: a request for another host gets 403, over loopback.
#![cfg(not(target_family = "wasm"))]

use anyhow::ensure;
use rig_a2a::{A2aServer, RemoteAgent};
use rig_agent::{Agent, AgentBuilder};
use rig_core::test_utils::{MockCompletionModel, MockStreamEvent, TraceCapture};

/// Bind first, then build the server at the bound URL.
async fn serve_agent(agent: Agent, hosts: Option<&[&str]>) -> anyhow::Result<String> {
    serve_with(agent, |server| match hosts {
        Some(hosts) => server.allowed_hosts(hosts.iter().copied()),
        None => server,
    })
    .await
}

/// Like `serve_agent`, but `configure` sets the server's host policy.
async fn serve_with(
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

#[tokio::test]
async fn unset_allows_every_host() -> anyhow::Result<()> {
    let url = serve_agent(echo("Hi"), None).await?;
    ensure!(card_status(&url, "evil.example").await? == 200);
    let agent = RemoteAgent::builder(url.clone()).connect().await?;
    ensure!(agent.send("Hi", None).await?.text == "Hi");
    Ok(())
}

#[tokio::test]
async fn an_allowed_host_passes_and_another_gets_403() -> anyhow::Result<()> {
    let url = serve_agent(echo("Hello"), Some(&["localhost", "127.0.0.1"])).await?;
    let port = url.rsplit(':').next().unwrap_or_default();

    // Host names compare without case, and an entry without a port matches any port.
    ensure!(card_status(&url, &format!("LOCALHOST:{port}")).await? == 200);
    ensure!(card_status(&url, "evil.example").await? == 403);
    ensure!(card_status(&url, &format!("127.0.0.1:{port}")).await? == 200);

    // A call with a foreign Host is refused before the agent runs.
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

    // A call with an allowed host still works.
    let agent = RemoteAgent::connect(&url).await?;
    ensure!(agent.send("Hi", None).await?.text == "Hello");
    Ok(())
}

/// Warnings about the one-time non-loopback Host notice.
fn host_warnings(capture: &TraceCapture) -> Vec<String> {
    capture
        .warnings()
        .into_iter()
        .filter(|line| line.contains("rig-a2a 0.48 will refuse"))
        .collect()
}

#[tokio::test] // current-thread: the thread-local subscriber sees the server too
async fn a_non_loopback_host_warns_once_and_loopback_never_does() -> anyhow::Result<()> {
    crate::pin_global_default();
    let capture = TraceCapture::default();
    let _guard = tracing::subscriber::set_default(capture.subscriber());
    let url = serve_agent(echo("Hi"), None).await?;
    let port = url.rsplit(':').next().unwrap_or_default();

    ensure!(card_status(&url, &format!("localhost:{port}")).await? == 200);
    ensure!(card_status(&url, &format!("127.0.0.1:{port}")).await? == 200);
    ensure!(card_status(&url, &format!("[::1]:{port}")).await? == 200);
    ensure!(card_status(&url, "localhost").await? == 200);
    ensure!(card_status(&url, "[::1]").await? == 200);
    ensure!(
        host_warnings(&capture).is_empty(),
        "{:?}",
        host_warnings(&capture)
    );

    // A long foreign Host is answered, warned about once, and clipped to 64 characters.
    let long = format!("{}.example", "a".repeat(100));
    ensure!(card_status(&url, &long).await? == 200);
    ensure!(card_status(&url, "other.example").await? == 200);
    let warnings = host_warnings(&capture);
    ensure!(warnings.len() == 1, "{warnings:?}");
    ensure!(
        warnings.iter().all(|line| line.contains("issues/98")),
        "{warnings:?}"
    );
    let events = capture.events();
    let shown = events
        .iter()
        .find_map(|event| event.fields.get("host").and_then(|value| value.as_str()))
        .unwrap_or_default();
    // Debug-quoted, so the expected value is the 64 clipped characters in quotes.
    ensure!(shown == format!("\"{}\"", "a".repeat(64)), "{shown}");
    Ok(())
}

#[tokio::test]
async fn allow_any_host_answers_every_host_without_a_warning() -> anyhow::Result<()> {
    crate::pin_global_default();
    let capture = TraceCapture::default();
    let _guard = tracing::subscriber::set_default(capture.subscriber());
    let url = serve_with(echo("Hi"), A2aServer::allow_any_host).await?;

    ensure!(card_status(&url, "evil.example").await? == 200);
    ensure!(card_status(&url, "other.example").await? == 200);
    ensure!(
        host_warnings(&capture).is_empty(),
        "{:?}",
        host_warnings(&capture)
    );
    Ok(())
}

#[tokio::test]
async fn the_last_host_call_wins() -> anyhow::Result<()> {
    // allow_any_host, then allowed_hosts: the allowlist applies.
    let url = serve_with(echo("Hi"), |server| {
        server.allow_any_host().allowed_hosts(["localhost"])
    })
    .await?;
    ensure!(card_status(&url, "evil.example").await? == 403);

    // allowed_hosts, then allow_any_host: every host is answered.
    let url = serve_with(echo("Hi"), |server| {
        server.allowed_hosts(["localhost"]).allow_any_host()
    })
    .await?;
    ensure!(card_status(&url, "evil.example").await? == 200);
    Ok(())
}
