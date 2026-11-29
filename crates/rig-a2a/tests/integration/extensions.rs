//! Agent extensions on the card and the `A2A-Extensions` header, over loopback.
#![cfg(not(target_family = "wasm"))]

use std::sync::{Arc, Mutex};

use anyhow::ensure;
use rig_a2a::AgentExtension;
use rig_a2a::a2a::{Message, Part, Role, SendMessageRequest};
use rig_a2a::axum;
use rig_a2a::{A2aServer, RemoteAgent, V03_PATH};
use rig_agent::{Agent, AgentBuilder};
use rig_core::test_utils::{MockCompletionModel, MockStreamEvent};

const REQUIRED: &str = "https://example.com/ext/required/v1";
const OPTIONAL: &str = "https://example.com/ext/optional/v1";

fn agent() -> Agent {
    AgentBuilder::new(MockCompletionModel::from_stream_turns(Vec::<
        Vec<MockStreamEvent>,
    >::new()))
    .name("Echo")
    .description("Says things back.")
    .build()
}

fn extension(uri: &str, required: Option<bool>) -> AgentExtension {
    AgentExtension {
        uri: uri.to_owned(),
        description: None,
        required,
        params: None,
    }
}

/// Bind first, then declare each extension on a server at the bound URL.
async fn serve(extensions: Vec<AgentExtension>) -> anyhow::Result<String> {
    serve_agent(agent(), extensions, None).await
}

/// Serves `agent` with `extensions` declared, and a bearer token when given.
async fn serve_agent(
    agent: Agent,
    extensions: Vec<AgentExtension>,
    token: Option<&str>,
) -> anyhow::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let mut server = A2aServer::new(agent, &url);
    if let Some(token) = token {
        server = server.bearer_token(token);
    }
    for extension in extensions {
        server = server.extension(extension);
    }
    let app = server.into_router();
    tokio::spawn(async move { rig_a2a::axum::serve(listener, app).await });
    Ok(url)
}

/// Sends a message over the HTTP+JSON binding, activating `activated` when set.
async fn send(url: &str, activated: Option<&str>) -> anyhow::Result<reqwest::Response> {
    send_as(url, activated, None).await
}

/// As [`send`], also sending `token` as the bearer credential when set.
async fn send_as(
    url: &str,
    activated: Option<&str>,
    token: Option<&str>,
) -> anyhow::Result<reqwest::Response> {
    let body = SendMessageRequest {
        message: Message::new(Role::User, vec![Part::text("hi")]),
        configuration: None,
        metadata: None,
        tenant: None,
    };
    let mut request = reqwest::Client::new()
        .post(format!("{url}/rest/message:send"))
        .header("A2A-Version", "1.0")
        .json(&body);
    if let Some(uris) = activated {
        request = request.header("A2A-Extensions", uris);
    }
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    Ok(request.send().await?)
}

/// The card's declared extension URIs, in card order.
async fn listed(url: &str) -> anyhow::Result<Vec<String>> {
    let card: serde_json::Value = reqwest::get(format!("{url}/.well-known/agent-card.json"))
        .await?
        .json()
        .await?;
    Ok(card
        .pointer("/capabilities/extensions")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|extension| extension.get("uri"))
        .filter_map(serde_json::Value::as_str)
        .map(str::to_owned)
        .collect())
}

#[tokio::test]
async fn the_card_lists_declared_extensions_only_when_set() -> anyhow::Result<()> {
    let bare = serve(vec![]).await?;
    let card: serde_json::Value = reqwest::get(format!("{bare}/.well-known/agent-card.json"))
        .await?
        .json()
        .await?;
    ensure!(
        card.pointer("/capabilities/extensions").is_none(),
        "an unset server lists extensions: {card}"
    );

    let url = serve(vec![
        extension(REQUIRED, Some(true)),
        extension(OPTIONAL, None),
    ])
    .await?;
    let uris = listed(&url).await?;
    ensure!(
        uris == [REQUIRED, OPTIONAL],
        "declared extensions: {uris:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_request_without_a_required_extension_is_refused() -> anyhow::Result<()> {
    let url = serve(vec![extension(REQUIRED, Some(true))]).await?;
    let response = send(&url, None).await?;
    let status = response.status();
    let body = response.text().await?;
    ensure!(!status.is_success(), "refused request got {status}: {body}");
    ensure!(
        body.contains(&format!("extension support required: {REQUIRED}")),
        "not the extension error: {body}"
    );
    Ok(())
}

#[tokio::test]
async fn an_activated_optional_extension_is_accepted_and_echoed() -> anyhow::Result<()> {
    let url = serve(vec![
        extension(OPTIONAL, None),
        extension(REQUIRED, Some(true)),
    ])
    .await?;
    let activated = format!("{OPTIONAL}, {REQUIRED}");
    let response = send(&url, Some(&activated)).await?;
    ensure!(
        response.status().is_success(),
        "status {}",
        response.status()
    );
    let echoed = response
        .headers()
        .get("a2a-extensions")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let body: serde_json::Value = response.json().await?;
    ensure!(body.get("error").is_none(), "error reply: {body}");
    ensure!(
        echoed.as_deref() == Some(activated.as_str()),
        "echoed {echoed:?}"
    );
    Ok(())
}

/// A v0.3 `message/send`, activating `activated` in the v0.3 header when set.
async fn send_v03(url: &str, activated: Option<&str>) -> anyhow::Result<reqwest::Response> {
    let headers: Vec<(&str, &str)> = activated
        .map(|uris| ("X-A2A-Extensions", uris))
        .into_iter()
        .collect();
    send_v03_with(url, &headers).await
}

/// A v0.3 `message/send` with each header in `headers` set.
async fn send_v03_with(url: &str, headers: &[(&str, &str)]) -> anyhow::Result<reqwest::Response> {
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "message/send",
        "params": {"message": {
            "kind": "message",
            "messageId": "m-1",
            "role": "user",
            "parts": [{"kind": "text", "text": "hi"}],
        }},
    });
    let mut request = reqwest::Client::new()
        .post(format!("{url}{V03_PATH}"))
        .json(&body);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    Ok(request.send().await?)
}

#[tokio::test]
async fn the_v03_surface_honors_the_v03_extensions_header() -> anyhow::Result<()> {
    let url = serve(vec![
        extension(OPTIONAL, None),
        extension(REQUIRED, Some(true)),
    ])
    .await?;

    // Without the header, the required extension refuses the v0.3 call.
    let refused: serde_json::Value = send_v03(&url, None).await?.json().await?;
    ensure!(
        refused
            .pointer("/error/message")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|message| message.contains(REQUIRED)),
        "not the extension error: {refused}"
    );

    // With it, the call succeeds and the activated declared URIs are echoed
    // in the v0.3 header.
    let activated = format!("{OPTIONAL}, {REQUIRED}");
    let response = send_v03(&url, Some(&activated)).await?;
    ensure!(
        response.status().is_success(),
        "status {}",
        response.status()
    );
    let echoed = response
        .headers()
        .get("x-a2a-extensions")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let body: serde_json::Value = response.json().await?;
    ensure!(body.get("error").is_none(), "error reply: {body}");
    ensure!(
        echoed.as_deref() == Some(activated.as_str()),
        "echoed {echoed:?}"
    );
    Ok(())
}

#[tokio::test]
async fn the_v03_card_lists_declared_extensions() -> anyhow::Result<()> {
    let url = serve(vec![
        extension(REQUIRED, Some(true)),
        extension(OPTIONAL, None),
    ])
    .await?;
    let card: serde_json::Value =
        reqwest::get(format!("{url}{V03_PATH}/.well-known/agent-card.json"))
            .await?
            .json()
            .await?;
    let uris: Vec<&str> = card
        .pointer("/capabilities/extensions")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|extension| extension.get("uri"))
        .filter_map(serde_json::Value::as_str)
        .collect();
    ensure!(
        uris == [REQUIRED, OPTIONAL],
        "v0.3 card extensions: {uris:?}"
    );
    ensure!(
        card.pointer("/capabilities/extensions/0/required") == Some(&serde_json::Value::Bool(true)),
        "required flag lost: {card}"
    );
    Ok(())
}

#[tokio::test]
async fn a_call_refused_by_the_guard_is_not_echoed() -> anyhow::Result<()> {
    let url = serve_agent(
        agent(),
        vec![extension(REQUIRED, Some(true))],
        Some("secret"),
    )
    .await?;

    // A 401 from the bearer guard leaves the activation unanswered.
    let refused = send_as(&url, Some(REQUIRED), Some("wrong")).await?;
    ensure!(
        refused.status() == reqwest::StatusCode::UNAUTHORIZED,
        "status {}",
        refused.status()
    );
    ensure!(
        refused.headers().get("a2a-extensions").is_none(),
        "a 401 echoed the extensions"
    );

    // A call the handler answers echoes what it activated.
    let answered = send_as(&url, Some(REQUIRED), Some("secret")).await?;
    ensure!(
        answered
            .headers()
            .get("a2a-extensions")
            .is_some_and(|value| value == REQUIRED),
        "a handled call did not echo"
    );
    Ok(())
}

#[tokio::test]
async fn the_v1_route_ignores_the_v03_header() -> anyhow::Result<()> {
    let url = serve(vec![extension(REQUIRED, Some(true))]).await?;
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "SendMessage",
        "params": SendMessageRequest {
            message: Message::new(Role::User, vec![Part::text("hi")]),
            configuration: None,
            metadata: None,
            tenant: None,
        },
    });
    let post = |header: Option<&str>| {
        let mut request = reqwest::Client::new()
            .post(format!("{url}/jsonrpc"))
            .header("A2A-Version", "1.0")
            .json(&body);
        if let Some(uris) = header {
            request = request.header("X-A2A-Extensions", uris);
        }
        request
    };

    // Only the v0.3 header on the v1.0 route: still refused.
    let refused: serde_json::Value = post(Some(REQUIRED)).send().await?.json().await?;
    ensure!(
        refused
            .pointer("/error/message")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|message| message.contains(REQUIRED)),
        "v0.3 header activated a v1.0 call: {refused}"
    );

    // The same body with the v1.0 header is accepted, so the body is not the cause.
    let accepted: serde_json::Value = reqwest::Client::new()
        .post(format!("{url}/jsonrpc"))
        .header("A2A-Version", "1.0")
        .header("A2A-Extensions", REQUIRED)
        .json(&body)
        .send()
        .await?
        .json()
        .await?;
    ensure!(
        accepted.get("error").is_none(),
        "v1.0 header refused: {accepted}"
    );
    Ok(())
}

#[tokio::test]
async fn a_v03_call_with_both_headers_activates_the_union() -> anyhow::Result<()> {
    let url = serve(vec![
        extension(OPTIONAL, None),
        extension(REQUIRED, Some(true)),
    ])
    .await?;
    // The required extension comes in the v1.0 header, the optional one in the v0.3 header.
    let response = send_v03_with(
        &url,
        &[("X-A2A-Extensions", OPTIONAL), ("A2A-Extensions", REQUIRED)],
    )
    .await?;
    let body: serde_json::Value = response.json().await?;
    ensure!(body.get("error").is_none(), "union refused: {body}");
    Ok(())
}

/// A reply turn of a mock model, as the client tests use.
fn answering(text: &str) -> MockCompletionModel {
    MockCompletionModel::from_stream_turns([vec![
        MockStreamEvent::text(text),
        MockStreamEvent::final_response_with_default_usage(),
    ]])
}

#[tokio::test]
async fn remote_agent_activates_the_extensions_it_is_given() -> anyhow::Result<()> {
    let required = vec![extension(REQUIRED, Some(true))];

    // v1.0 agent: refused without the extension, answers with it.
    let v1 = serve_agent(
        AgentBuilder::new(answering("v1 answer"))
            .name("Echo")
            .build(),
        required.clone(),
        None,
    )
    .await?;
    let refused = RemoteAgent::connect(&v1).await?.send("hi", None).await;
    ensure!(
        refused
            .as_ref()
            .is_err_and(|error| error.to_string().contains(REQUIRED)),
        "v1.0 call without the extension was not refused: {refused:?}"
    );
    let reply = RemoteAgent::builder(&v1)
        .extension(REQUIRED)
        .connect()
        .await?
        .send("hi", None)
        .await?;
    ensure!(reply.text == "v1 answer", "v1.0 reply: {reply:?}");

    // v0.3 agent: the same, through the v0.3 header.
    let v03 = format!(
        "{}{V03_PATH}",
        serve_agent(
            AgentBuilder::new(answering("v0.3 answer"))
                .name("Echo")
                .build(),
            required,
            None,
        )
        .await?
    );
    let refused = RemoteAgent::connect(&v03).await?.send("hi", None).await;
    ensure!(
        refused
            .as_ref()
            .is_err_and(|error| error.to_string().contains(REQUIRED)),
        "v0.3 call without the extension was not refused: {refused:?}"
    );
    let reply = RemoteAgent::builder(&v03)
        .extension(REQUIRED)
        .connect()
        .await?
        .send("hi", None)
        .await?;
    ensure!(reply.text == "v0.3 answer", "v0.3 reply: {reply:?}");
    Ok(())
}

#[tokio::test]
async fn a_repeated_extension_is_listed_once_and_the_first_declaration_wins() -> anyhow::Result<()>
{
    let url = serve(vec![
        extension(REQUIRED, Some(true)),
        extension(OPTIONAL, None),
        extension(REQUIRED, Some(false)),
    ])
    .await?;
    let uris = listed(&url).await?;
    ensure!(uris == [REQUIRED, OPTIONAL], "listed: {uris:?}");
    // The first declaration still says `required`, so a call without it is refused.
    let refused = send(&url, None).await?;
    let body = refused.text().await?;
    ensure!(
        body.contains(&format!("extension support required: {REQUIRED}")),
        "the second declaration overrode the first: {body}"
    );
    Ok(())
}

#[tokio::test]
async fn a_repeated_extension_is_sent_once_by_the_client() -> anyhow::Result<()> {
    // Records the `A2A-Extensions` header values each request carries.
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let recorder = Arc::clone(&seen);
    let app = A2aServer::new(
        AgentBuilder::new(answering("once")).name("Echo").build(),
        &url,
    )
    .extension(extension(OPTIONAL, None))
    .into_router()
    .layer(axum::middleware::from_fn(
        move |request: axum::extract::Request, next: axum::middleware::Next| {
            let seen = Arc::clone(&recorder);
            async move {
                let values: Vec<String> = request
                    .headers()
                    .get_all("a2a-extensions")
                    .iter()
                    .filter_map(|value| value.to_str().ok())
                    .map(str::to_owned)
                    .collect();
                if !values.is_empty()
                    && let Ok(mut seen) = seen.lock()
                {
                    seen.extend(values);
                }
                next.run(request).await
            }
        },
    ));
    tokio::spawn(async move { rig_a2a::axum::serve(listener, app).await });

    let reply = RemoteAgent::builder(&url)
        .extension(OPTIONAL)
        .extension(OPTIONAL)
        .connect()
        .await?
        .send("hi", None)
        .await?;
    ensure!(reply.text == "once", "reply: {reply:?}");
    let seen = seen
        .lock()
        .map_err(|e| anyhow::anyhow!("lock: {e}"))?
        .clone();
    ensure!(seen == [OPTIONAL], "header values sent: {seen:?}");
    Ok(())
}
