//! Resource templates: listed by `resources/templates/list`, read for any URI
//! their variables match, refused when malformed or repeated, and completed by
//! variable name.

use std::sync::{Arc, Mutex, PoisonError};

use anyhow::ensure;
use rig_mcp_server::{BuildError, CompletionRequest, McpServer, TemplateVars};
use rmcp::ServiceError;
use rmcp::model::{ErrorCode, ReadResourceRequestParams, ResourceContents};
use serde_json::{Value, json};

use crate::mcp::connect;

/// A server with one template, `memo://{id}`, that answers with the id.
fn memo_server() -> McpServer {
    McpServer::new("test").resource_template(
        "memo://{id}",
        "memo",
        "A memo, by its id.",
        "text/plain",
        |vars: TemplateVars| async move {
            let id = vars.get("id").unwrap_or_default();
            Ok::<_, std::io::Error>(format!("memo {id}"))
        },
    )
}

fn error_of(result: Result<impl std::fmt::Debug, ServiceError>) -> anyhow::Result<rmcp::ErrorData> {
    match result {
        Err(ServiceError::McpError(error)) => Ok(error),
        other => anyhow::bail!("a JSON-RPC error: {other:?}"),
    }
}

#[tokio::test]
async fn templates_are_listed_and_the_capability_is_advertised() -> anyhow::Result<()> {
    let (client, _) = connect(memo_server()).await?;
    let info = client
        .peer_info()
        .ok_or_else(|| anyhow::anyhow!("the server sent its info"))?;
    let capabilities: Value = serde_json::to_value(&info.capabilities)?;
    ensure!(
        capabilities == json!({"resources": {}, "tools": {}}),
        "resources advertised for a template: {capabilities}"
    );
    let listed: Value = serde_json::to_value(client.list_all_resource_templates().await?)?;
    ensure!(
        listed
            == json!([{
                "uriTemplate": "memo://{id}",
                "name": "memo",
                "description": "A memo, by its id.",
                "mimeType": "text/plain",
            }]),
        "one template as written: {listed}"
    );
    let resources = client.list_all_resources().await?;
    ensure!(resources.is_empty(), "no static resources: {resources:?}");
    Ok(())
}

#[tokio::test]
async fn a_template_is_read_with_its_variables() -> anyhow::Result<()> {
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = Arc::clone(&seen);
    let server = McpServer::new("test").resource_template(
        "geo://{lat}/{lon}",
        "point",
        "A point.",
        "text/plain",
        move |vars: TemplateVars| {
            let line = format!(
                "{}|{}",
                vars.get("lat").unwrap_or_default(),
                vars.get("lon").unwrap_or_default()
            );
            log.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(line.clone());
            async move { Ok::<_, std::io::Error>(line) }
        },
    );
    let (client, _) = connect(server).await?;
    let read = client
        .read_resource(ReadResourceRequestParams::new("geo://1.5/-2"))
        .await?;
    let [
        ResourceContents::TextResourceContents {
            uri,
            mime_type,
            text,
            ..
        },
    ] = read.contents.as_slice()
    else {
        anyhow::bail!("one text content: {:?}", read.contents);
    };
    ensure!(uri == "geo://1.5/-2", "the URI read: {uri}");
    ensure!(mime_type.as_deref() == Some("text/plain"), "the mime type");
    ensure!(text == "1.5|-2", "both variables: {text}");

    // A variable matches one segment, so a URI with an extra one is not found.
    let extra = client
        .read_resource(ReadResourceRequestParams::new("geo://1/2/3"))
        .await
        .err();
    ensure!(
        matches!(&extra, Some(ServiceError::McpError(data)) if data.code == ErrorCode::RESOURCE_NOT_FOUND),
        "a slash is not part of a variable: {extra:?}"
    );
    let calls = seen.lock().unwrap_or_else(PoisonError::into_inner).len();
    ensure!(calls == 1, "the read handler ran once: {calls}");
    Ok(())
}

#[tokio::test]
async fn a_static_resource_wins_over_a_template() -> anyhow::Result<()> {
    let server = memo_server().resource("memo://special", "special", "text/plain", "static");
    let (client, _) = connect(server).await?;
    let special = client
        .read_resource(ReadResourceRequestParams::new("memo://special"))
        .await?;
    let [ResourceContents::TextResourceContents { text, .. }] = special.contents.as_slice() else {
        anyhow::bail!("one text content: {:?}", special.contents);
    };
    ensure!(text == "static", "the static resource: {text}");

    let other = client
        .read_resource(ReadResourceRequestParams::new("memo://7"))
        .await?;
    let [ResourceContents::TextResourceContents { text, .. }] = other.contents.as_slice() else {
        anyhow::bail!("one text content: {:?}", other.contents);
    };
    ensure!(text == "memo 7", "the template for the rest: {text}");

    let missing = client
        .read_resource(ReadResourceRequestParams::new("memo://"))
        .await
        .err();
    ensure!(
        matches!(&missing, Some(ServiceError::McpError(data)) if data.code == ErrorCode::RESOURCE_NOT_FOUND),
        "an empty variable is not found: {missing:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_failing_template_read_gives_an_error_without_its_text() -> anyhow::Result<()> {
    let server = McpServer::new("test").resource_template(
        "secret://{name}",
        "secret",
        "Fails.",
        "text/plain",
        |_: TemplateVars| async move {
            Err::<String, _>(std::io::Error::other("token /etc/secret leaked"))
        },
    );
    let (client, _) = connect(server).await?;
    let error = error_of(
        client
            .read_resource(ReadResourceRequestParams::new("secret://x"))
            .await,
    )?;
    ensure!(
        error.code == ErrorCode::INTERNAL_ERROR && !error.message.contains("secret"),
        "internal error, no text: {error:?}"
    );
    Ok(())
}

#[test]
fn a_malformed_template_is_refused_at_build() {
    for bad in [
        "memo://{id",
        "memo://{}",
        "memo://{+id}",
        "memo://id}",
        "memo://{a-b}",
        "m://{a}{a}",
    ] {
        let server = McpServer::new("test").resource_template(
            bad,
            "bad",
            "Bad.",
            "text/plain",
            |_: TemplateVars| async move { Ok::<_, std::io::Error>(String::new()) },
        );
        assert!(
            matches!(server.into_router(), Err(BuildError::InvalidResourceTemplate(text)) if text == bad),
            "refused: {bad}"
        );
    }
}

#[test]
fn two_templates_with_the_same_text_are_refused_at_build() {
    let twice = memo_server().resource_template(
        "memo://{id}",
        "again",
        "Again.",
        "text/plain",
        |_: TemplateVars| async move { Ok::<_, std::io::Error>(String::new()) },
    );
    assert!(
        matches!(twice.into_router(), Err(BuildError::DuplicateResourceTemplate(text)) if text == "memo://{id}"),
        "refused"
    );
}

#[tokio::test]
async fn completion_on_a_template_reaches_the_completer_with_the_variable_name()
-> anyhow::Result<()> {
    let server = memo_server().completer(|request: CompletionRequest| {
        let seen = format!(
            "{:?}|{}|{}",
            request.target, request.argument, request.value
        );
        async move { Ok::<_, std::io::Error>(vec![seen]) }
    });
    let (client, _) = connect(server).await?;
    let completion = client
        .complete_resource_argument("memo://{id}", "id", "4", None)
        .await?;
    ensure!(
        completion.values == [r#"Resource("memo://{id}")|id|4"#],
        "the completer got the template and the variable: {completion:?}"
    );

    let error = error_of(
        client
            .complete_resource_argument("memo://{id}", "missing", "", None)
            .await,
    )?;
    ensure!(
        error.code == ErrorCode::INVALID_PARAMS,
        "a name that is not a variable is refused: {error:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_template_takes_presentation_like_other_items() -> anyhow::Result<()> {
    let server = McpServer::new("test").resource_template_presented(
        "memo://{id}",
        "memo",
        "A memo.",
        "text/plain",
        rig_mcp_server::Presentation::new().title("A memo"),
        |_: TemplateVars| async move { Ok::<_, std::io::Error>(String::new()) },
    );
    let (client, _) = connect(server).await?;
    let listed: Value = serde_json::to_value(client.list_all_resource_templates().await?)?;
    ensure!(
        listed.get(0).and_then(|t| t.get("title")) == Some(&json!("A memo")),
        "the title is listed: {listed}"
    );
    Ok(())
}

/// A server with templates that show decoding, literals around variables, and
/// two templates that match the same URIs.
fn shapes_server() -> McpServer {
    let echo = |label: &'static str| {
        move |vars: TemplateVars| async move {
            let value = vars
                .get("id")
                .or(vars.get("a"))
                .or(vars.get("b"))
                .unwrap_or_default();
            Ok::<_, std::io::Error>(format!("{label} {value}"))
        }
    };
    McpServer::new("test")
        .resource_template("memo://{id}", "memo", "d", "text/plain", echo("memo"))
        .resource_template("doc://{id}/notes", "notes", "d", "text/plain", echo("doc"))
        .resource_template("item://v1/{id}", "item", "d", "text/plain", echo("item"))
        .resource_template("pair://{a}", "first", "d", "text/plain", echo("first"))
        .resource_template("pair://{b}", "second", "d", "text/plain", echo("second"))
}

/// The text a `resources/read` of `uri` returns, or the JSON-RPC error.
async fn read_text(
    client: &rmcp::service::RunningService<rmcp::RoleClient, crate::mcp::Client>,
    uri: &str,
) -> anyhow::Result<Result<String, ErrorCode>> {
    match client
        .read_resource(ReadResourceRequestParams::new(uri))
        .await
    {
        Ok(read) => {
            let [ResourceContents::TextResourceContents { text, .. }] = read.contents.as_slice()
            else {
                anyhow::bail!("one text content: {:?}", read.contents);
            };
            Ok(Ok(text.clone()))
        }
        Err(ServiceError::McpError(error)) => Ok(Err(error.code)),
        Err(other) => anyhow::bail!("a JSON-RPC error: {other:?}"),
    }
}

#[tokio::test]
async fn values_are_percent_decoded_after_matching() -> anyhow::Result<()> {
    let (client, _) = connect(shapes_server()).await?;
    ensure!(
        read_text(&client, "memo://a%20b").await? == Ok("memo a b".to_owned()),
        "a space"
    );
    ensure!(
        read_text(&client, "memo://x%2Fy").await? == Ok("memo x/y".to_owned()),
        "an encoded slash matches one segment and decodes to /"
    );
    ensure!(
        read_text(&client, "memo://x%2fy").await? == Ok("memo x/y".to_owned()),
        "lower-case hex decodes too"
    );
    ensure!(
        read_text(&client, "memo://%zz").await? == Err(ErrorCode::RESOURCE_NOT_FOUND),
        "invalid encoding is not found"
    );
    ensure!(
        read_text(&client, "memo://%C3").await? == Err(ErrorCode::RESOURCE_NOT_FOUND),
        "a value that is not UTF-8 after decoding is not found"
    );
    Ok(())
}

#[tokio::test]
async fn a_trailing_literal_and_a_leading_literal_both_match() -> anyhow::Result<()> {
    let (client, _) = connect(shapes_server()).await?;
    ensure!(
        read_text(&client, "doc://7/notes").await? == Ok("doc 7".to_owned()),
        "a trailing literal"
    );
    ensure!(
        read_text(&client, "doc://7/other").await? == Err(ErrorCode::RESOURCE_NOT_FOUND),
        "the wrong trailing literal is not found"
    );
    ensure!(
        read_text(&client, "item://v1/9").await? == Ok("item 9".to_owned()),
        "a leading literal"
    );
    ensure!(
        read_text(&client, "item://v2/9").await? == Err(ErrorCode::RESOURCE_NOT_FOUND),
        "the wrong leading literal is not found"
    );
    Ok(())
}

#[tokio::test]
async fn overlapping_templates_resolve_in_registration_order() -> anyhow::Result<()> {
    let (client, _) = connect(shapes_server()).await?;
    ensure!(
        read_text(&client, "pair://x").await? == Ok("first x".to_owned()),
        "the first registered template is read"
    );
    Ok(())
}
