//! Argument completion: the capability is advertised only with a completer,
//! prompt arguments complete through it, long lists are cut to 100, and a
//! failing completer gives an error that carries no internal text.

use anyhow::ensure;
use rig_mcp_server::{CompletionRequest, McpServer};
use rmcp::ServiceError;
use rmcp::model::{CompletionContext, ErrorCode, PromptArgument};
use serde_json::{Value, json};

use crate::mcp::{Add, connect};

const TOPICS: [&str; 3] = ["rust", "ruby", "python"];

fn completing_server() -> McpServer {
    McpServer::new("test")
        .prompt(
            "explain",
            "Explain a topic.",
            vec![PromptArgument::new("topic").with_required(true)],
            |_| Vec::new(),
        )
        .completer(|request: &CompletionRequest| {
            let filtered = TOPICS
                .iter()
                .filter(|topic| topic.starts_with(request.value.as_str()))
                .map(|topic| topic.to_string())
                .collect();
            Ok::<_, std::io::Error>(filtered)
        })
}

#[tokio::test]
async fn completions_are_not_advertised_without_a_completer() -> anyhow::Result<()> {
    let (client, _) = connect(McpServer::new("test").tool(Add)).await?;
    let info = client
        .peer_info()
        .ok_or_else(|| anyhow::anyhow!("the server sent its info"))?;
    let capabilities: Value = serde_json::to_value(&info.capabilities)?;
    ensure!(
        capabilities == json!({"tools": {}}),
        "no completions without a completer: {capabilities}"
    );
    let error = client
        .complete_prompt_argument("explain", "topic", "r", None)
        .await
        .err();
    let Some(ServiceError::McpError(error)) = error else {
        anyhow::bail!("completion/complete is refused: {error:?}");
    };
    ensure!(
        error.code == ErrorCode::METHOD_NOT_FOUND,
        "method not found: {error:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_completer_advertises_the_completions_capability() -> anyhow::Result<()> {
    let (client, _) = connect(completing_server()).await?;
    let info = client
        .peer_info()
        .ok_or_else(|| anyhow::anyhow!("the server sent its info"))?;
    let capabilities: Value = serde_json::to_value(&info.capabilities)?;
    ensure!(
        capabilities == json!({"prompts": {}, "tools": {}, "completions": {}}),
        "completions with the prompts: {capabilities}"
    );
    Ok(())
}

#[tokio::test]
async fn a_prompt_argument_completes_with_the_filtered_values() -> anyhow::Result<()> {
    let (client, _) = connect(completing_server()).await?;
    let completion = client
        .complete_prompt_argument("explain", "topic", "ru", None)
        .await?;
    ensure!(
        completion.values == ["rust", "ruby"],
        "the topics that start with ru: {completion:?}"
    );
    ensure!(
        completion.has_more == Some(false),
        "nothing cut: {completion:?}"
    );
    Ok(())
}

#[tokio::test]
async fn the_completer_sees_the_reference_argument_and_context() -> anyhow::Result<()> {
    let server = McpServer::new("test").completer(|request: &CompletionRequest| {
        let seen = format!(
            "{:?}|{}|{}|{:?}",
            request.target,
            request.argument,
            request.value,
            request.context.get("lang"),
        );
        Ok::<_, std::io::Error>(vec![seen])
    });
    let (client, _) = connect(server).await?;
    let context = CompletionContext::with_arguments(
        [("lang".to_owned(), "en".to_owned())].into_iter().collect(),
    );
    let completion = client
        .complete_prompt_argument("explain", "topic", "x", Some(context))
        .await?;
    ensure!(
        completion.values == [r#"Prompt("explain")|topic|x|Some("en")"#],
        "what the completer saw: {completion:?}"
    );
    let completion = client
        .complete_resource_argument("memo://{id}", "id", "7", None)
        .await?;
    ensure!(
        completion.values == [r#"Resource("memo://{id}")|id|7|None"#],
        "a resource template reference: {completion:?}"
    );
    Ok(())
}

#[tokio::test]
async fn more_than_100_values_are_cut_and_flagged() -> anyhow::Result<()> {
    let server = McpServer::new("test").completer(|_: &CompletionRequest| {
        Ok::<_, std::io::Error>((0..150).map(|n| format!("value-{n}")).collect())
    });
    let (client, _) = connect(server).await?;
    let completion = client
        .complete_prompt_argument("explain", "topic", "", None)
        .await?;
    ensure!(completion.values.len() == 100, "capped: {completion:?}");
    ensure!(completion.has_more == Some(true), "hasMore: {completion:?}");
    ensure!(completion.total == Some(150), "total: {completion:?}");
    Ok(())
}

#[tokio::test]
async fn a_failing_completer_gives_an_error_without_its_text() -> anyhow::Result<()> {
    let server = McpServer::new("test").completer(|_: &CompletionRequest| {
        Err::<Vec<String>, _>(std::io::Error::other("token /etc/secret leaked"))
    });
    let (client, _) = connect(server).await?;
    let error = client
        .complete_prompt_argument("explain", "topic", "", None)
        .await
        .err();
    let Some(ServiceError::McpError(error)) = error else {
        anyhow::bail!("a JSON-RPC error: {error:?}");
    };
    ensure!(
        error.code == ErrorCode::INTERNAL_ERROR,
        "internal error: {error:?}"
    );
    ensure!(
        error.data.is_none() && !error.message.contains("secret"),
        "no internal text reaches the client: {error:?}"
    );
    Ok(())
}
