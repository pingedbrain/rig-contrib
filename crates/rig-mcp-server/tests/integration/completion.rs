//! Argument completion: the capability is advertised only with a completer,
//! prompt and resource references are checked before the completer runs,
//! long lists are cut to 100, and a failing completer gives an error that
//! carries no internal text.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::ensure;
use rig_mcp_server::{CompletionRequest, CompletionTarget, McpServer};
use rmcp::ServiceError;
use rmcp::model::{CompletionContext, ErrorCode, PromptArgument};
use serde_json::{Value, json};

use crate::mcp::{Add, connect};

const TOPICS: [&str; 3] = ["rust", "ruby", "python"];

/// A server with a prompt `explain` (arguments `topic` and `tone`) and a
/// resource at `memo://7`, and no completer yet.
fn base() -> McpServer {
    McpServer::new("test")
        .prompt(
            "explain",
            "Explain a topic.",
            vec![
                PromptArgument::new("topic").with_required(true),
                PromptArgument::new("tone"),
            ],
            |_| Vec::new(),
        )
        .resource("memo://7", "seven", "text/plain", "seven")
}

/// What a user's completer decides, kept as a plain function so it can be
/// unit-tested without a server.
fn suggest(request: &CompletionRequest) -> Vec<String> {
    TOPICS
        .iter()
        .filter(|topic| topic.starts_with(request.value.as_str()))
        .map(|topic| topic.to_string())
        .collect()
}

fn error_of(result: Result<impl std::fmt::Debug, ServiceError>) -> anyhow::Result<rmcp::ErrorData> {
    match result {
        Err(ServiceError::McpError(error)) => Ok(error),
        other => anyhow::bail!("a JSON-RPC error: {other:?}"),
    }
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
    let error = error_of(
        client
            .complete_prompt_argument("explain", "topic", "r", None)
            .await,
    )?;
    ensure!(
        error.code == ErrorCode::METHOD_NOT_FOUND,
        "method not found: {error:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_completer_advertises_the_completions_capability() -> anyhow::Result<()> {
    let server = base().completer(|request: CompletionRequest| async move {
        Ok::<_, std::io::Error>(suggest(&request))
    });
    let (client, _) = connect(server).await?;
    let info = client
        .peer_info()
        .ok_or_else(|| anyhow::anyhow!("the server sent its info"))?;
    let capabilities: Value = serde_json::to_value(&info.capabilities)?;
    ensure!(
        capabilities == json!({"prompts": {}, "resources": {}, "tools": {}, "completions": {}}),
        "completions next to the others: {capabilities}"
    );
    Ok(())
}

#[tokio::test]
async fn a_completer_can_be_unit_tested_on_its_own() -> anyhow::Result<()> {
    let request = CompletionRequest::new(
        CompletionTarget::Prompt("explain".to_owned()),
        "topic",
        "py",
        HashMap::new(),
    );
    ensure!(suggest(&request) == ["python"], "python only");
    ensure!(request.argument == "topic" && request.value == "py");
    Ok(())
}

#[tokio::test]
async fn a_prompt_argument_completes_with_the_filtered_values() -> anyhow::Result<()> {
    let server = base().completer(|request: CompletionRequest| async move {
        Ok::<_, std::io::Error>(suggest(&request))
    });
    let (client, _) = connect(server).await?;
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
async fn the_completer_sees_the_target_argument_and_context() -> anyhow::Result<()> {
    let server = base().completer(|request: CompletionRequest| {
        let seen = format!(
            "{:?}|{}|{}|{:?}",
            request.target,
            request.argument,
            request.value,
            request.context.get("lang"),
        );
        async move { Ok::<_, std::io::Error>(vec![seen]) }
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
        .complete_resource_argument("memo://7", "id", "7", None)
        .await?;
    ensure!(
        completion.values == [r#"Resource("memo://7")|id|7|None"#],
        "a served resource: {completion:?}"
    );
    Ok(())
}

#[tokio::test]
async fn more_than_100_values_are_cut_and_flagged() -> anyhow::Result<()> {
    let server = base().completer(|_: CompletionRequest| async move {
        Ok::<_, std::io::Error>((0..150).map(|n| format!("value-{n}")).collect::<Vec<_>>())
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
    let server = base().completer(|_: CompletionRequest| async move {
        Err::<Vec<String>, _>(std::io::Error::other("token /etc/secret leaked"))
    });
    let (client, _) = connect(server).await?;
    let error = error_of(
        client
            .complete_prompt_argument("explain", "topic", "", None)
            .await,
    )?;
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

/// A server whose completer counts its calls, so a test can see whether a
/// refused request ever reached it.
fn counting_server() -> (McpServer, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let server = base().completer(move |request: CompletionRequest| {
        counter.fetch_add(1, Ordering::SeqCst);
        let values = suggest(&request);
        async move { Ok::<_, std::io::Error>(values) }
    });
    (server, calls)
}

#[tokio::test]
async fn an_unknown_prompt_is_invalid_params_and_the_completer_is_not_called() -> anyhow::Result<()>
{
    let (server, calls) = counting_server();
    let (client, _) = connect(server).await?;
    let error = error_of(
        client
            .complete_prompt_argument("missing", "topic", "", None)
            .await,
    )?;
    ensure!(
        error.code == ErrorCode::INVALID_PARAMS,
        "invalid params: {error:?}"
    );
    ensure!(calls.load(Ordering::SeqCst) == 0, "completer not called");
    Ok(())
}

#[tokio::test]
async fn an_unknown_argument_is_invalid_params_and_the_completer_is_not_called()
-> anyhow::Result<()> {
    let (server, calls) = counting_server();
    let (client, _) = connect(server).await?;
    let error = error_of(
        client
            .complete_prompt_argument("explain", "missing", "", None)
            .await,
    )?;
    ensure!(
        error.code == ErrorCode::INVALID_PARAMS,
        "invalid params: {error:?}"
    );
    ensure!(calls.load(Ordering::SeqCst) == 0, "completer not called");
    Ok(())
}

#[tokio::test]
async fn an_unknown_resource_is_invalid_params_and_the_completer_is_not_called()
-> anyhow::Result<()> {
    let (server, calls) = counting_server();
    let (client, _) = connect(server).await?;
    let error = error_of(
        client
            .complete_resource_argument("memo://8", "id", "", None)
            .await,
    )?;
    ensure!(
        error.code == ErrorCode::INVALID_PARAMS,
        "invalid params: {error:?}"
    );
    ensure!(calls.load(Ordering::SeqCst) == 0, "completer not called");
    Ok(())
}
