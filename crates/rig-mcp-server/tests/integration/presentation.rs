//! Titles and icons: listed only where set, on the server and on each tool,
//! resource and prompt, and icon sources checked when the server is served.

use std::collections::HashMap;

use anyhow::ensure;
use rig_mcp_server::{BuildError, McpServer, Presentation};
use rmcp::model::{Icon, PromptArgument, PromptMessage, Role};
use serde_json::{Value, json};

use crate::mcp::{Add, connect};

const SVG: &str = "data:image/svg+xml;base64,PHN2Zy8+";

fn hello() -> impl Fn(&HashMap<String, String>) -> Vec<PromptMessage> + Send + Sync + 'static {
    |_: &HashMap<String, String>| vec![PromptMessage::new_text(Role::User, "hi")]
}

/// The first entry of a listing, or an error naming the listing.
fn first(listing: &Value) -> anyhow::Result<&Value> {
    listing
        .pointer("/0")
        .ok_or_else(|| anyhow::anyhow!("a listed entry: {listing}"))
}

#[tokio::test]
async fn titles_and_icons_are_left_out_unless_set() -> anyhow::Result<()> {
    let server = McpServer::new("plain")
        .tool(Add)
        .resource("memo://a", "a", "text/plain", "a")
        .prompt("hi", "Say hi.", vec![], hello());
    let (client, _) = connect(server).await?;

    let info: Value = serde_json::to_value(
        client
            .peer_info()
            .ok_or_else(|| anyhow::anyhow!("the server sent its info"))?,
    )?;
    ensure!(
        info.pointer("/serverInfo/title").is_none() && info.pointer("/serverInfo/icons").is_none(),
        "{info}"
    );
    let tools: Value = serde_json::to_value(client.list_all_tools().await?)?;
    let resources: Value = serde_json::to_value(client.list_all_resources().await?)?;
    let prompts: Value = serde_json::to_value(client.list_all_prompts().await?)?;
    for listing in [&tools, &resources, &prompts] {
        let item = first(listing)?;
        ensure!(
            item.get("title").is_none() && item.get("icons").is_none(),
            "{item}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn titles_and_icons_are_listed_for_what_sets_them() -> anyhow::Result<()> {
    let server = McpServer::new("shown")
        .title("Shown server")
        .icon(Icon::new("https://example.com/server.png").with_mime_type("image/png"))
        .tool_presented(Add, Presentation::new().title("Add").icon(Icon::new(SVG)))
        .resource_presented(
            "memo://a",
            "a",
            "text/plain",
            "a",
            Presentation::new().title("A memo"),
        )
        .prompt_presented(
            "hi",
            "Say hi.",
            vec![PromptArgument::new("name")],
            hello(),
            Presentation::new().icon(Icon::new("https://example.com/hi.png")),
        );
    let (client, _) = connect(server).await?;

    let info: Value = serde_json::to_value(
        client
            .peer_info()
            .ok_or_else(|| anyhow::anyhow!("the server sent its info"))?,
    )?;
    ensure!(
        info.pointer("/serverInfo/title") == Some(&json!("Shown server")),
        "{info}"
    );
    ensure!(
        info.pointer("/serverInfo/icons")
            == Some(&json!([{"src": "https://example.com/server.png", "mimeType": "image/png"}])),
        "{info}"
    );

    let tools: Value = serde_json::to_value(client.list_all_tools().await?)?;
    let tool = first(&tools)?;
    ensure!(tool.get("title") == Some(&json!("Add")), "{tools}");
    ensure!(tool.get("icons") == Some(&json!([{"src": SVG}])), "{tools}");

    let resources: Value = serde_json::to_value(client.list_all_resources().await?)?;
    let resource = first(&resources)?;
    ensure!(
        resource.get("title") == Some(&json!("A memo")),
        "{resources}"
    );
    ensure!(resource.get("icons").is_none(), "{resources}");

    let prompts: Value = serde_json::to_value(client.list_all_prompts().await?)?;
    let prompt = first(&prompts)?;
    ensure!(prompt.get("title").is_none(), "{prompts}");
    ensure!(
        prompt.get("icons") == Some(&json!([{"src": "https://example.com/hi.png"}])),
        "{prompts}"
    );
    Ok(())
}

#[tokio::test]
async fn icon_sources_must_be_http_urls_or_data_uris() -> anyhow::Result<()> {
    let bad_server = McpServer::new("bad").icon(Icon::new("file:///etc/icon.png"));
    let error = bad_server.into_router().err();
    ensure!(
        matches!(&error, Some(BuildError::InvalidIcon(src)) if src == "file:///etc/icon.png"),
        "{error:?}"
    );

    let bad_tool = McpServer::new("bad").tool_presented(
        Add,
        Presentation::new().icon(Icon::new("javascript:alert(1)")),
    );
    let error = bad_tool.into_router().err();
    ensure!(
        matches!(&error, Some(BuildError::InvalidIcon(_))),
        "{error:?}"
    );

    let bad_resource = McpServer::new("bad").resource_presented(
        "memo://a",
        "a",
        "text/plain",
        "a",
        Presentation::new().icon(Icon::new("file:///etc/icon.png")),
    );
    let error = bad_resource.into_router().err();
    ensure!(
        matches!(&error, Some(BuildError::InvalidIcon(src)) if src == "file:///etc/icon.png"),
        "{error:?}"
    );

    let bad_prompt = McpServer::new("bad").prompt_presented(
        "hi",
        "Say hi.",
        vec![],
        hello(),
        Presentation::new().icon(Icon::new("javascript:alert(1)")),
    );
    let error = bad_prompt.into_router().err();
    ensure!(
        matches!(&error, Some(BuildError::InvalidIcon(src)) if src == "javascript:alert(1)"),
        "{error:?}"
    );

    let good = McpServer::new("good")
        .icon(Icon::new("HTTPS://example.com/a.png"))
        .icon(Icon::new(SVG));
    ensure!(good.into_router().is_ok(), "http(s) and data: are accepted");
    Ok(())
}
