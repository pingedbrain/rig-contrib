//! Agent extensions on the card and the `A2A-Extensions` header, over loopback.
#![cfg(not(target_family = "wasm"))]

use anyhow::ensure;
use rig_a2a::AgentExtension;
use rig_a2a::a2a::{Message, Part, Role, SendMessageRequest};
use rig_a2a::{A2aServer, V03_PATH};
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
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let mut server = A2aServer::new(agent(), &url);
    for extension in extensions {
        server = server.extension(extension);
    }
    let app = server.into_router();
    tokio::spawn(async move { rig_a2a::axum::serve(listener, app).await });
    Ok(url)
}

/// Sends a message over the HTTP+JSON binding, activating `activated` when set.
async fn send(url: &str, activated: Option<&str>) -> anyhow::Result<reqwest::Response> {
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
    if let Some(uris) = activated {
        request = request.header("X-A2A-Extensions", uris);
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
