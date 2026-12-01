//! `RunAgentInput` and its messages, and their conversion to Rig messages.
//! AG-UI keeps history on the client: `messages` is the whole conversation,
//! so the conversion is the whole memory of a run.

use std::collections::{BTreeMap, HashMap};

use rig_core::completion::Document;
use rig_core::conversation::pairing::repair;
use rig_core::message::{
    AssistantContent, AssistantMessage, CallId, DocumentContent, DocumentData, DocumentMediaType,
    DocumentSourceKind, Image, ImageMediaType, Message, Text, ToolCall, ToolFunction, ToolName,
    ToolResult, ToolResultContent, UserContent,
};
use serde::Deserialize;
use serde_json::Value;

/// The body of `POST /`: one run.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunAgentInput {
    pub(crate) thread_id: String,
    pub(crate) run_id: String,
    #[serde(default)]
    pub(crate) protocol_version: Option<String>,
    /// Accepted and ignored in v1: shared state is out of scope.
    #[serde(default)]
    #[allow(dead_code)]
    pub(crate) state: Option<Value>,
    pub(crate) messages: Vec<InputMessage>,
    #[serde(default)]
    pub(crate) tools: Vec<InputTool>,
    #[serde(default)]
    pub(crate) context: Vec<InputContext>,
    /// Accepted and ignored in v1.
    #[serde(default)]
    #[allow(dead_code)]
    pub(crate) forwarded_props: Option<Value>,
    /// Accepted and ignored in v1: interrupts are out of scope.
    #[serde(default)]
    #[allow(dead_code)]
    pub(crate) resume: Option<Value>,
    /// Members the spec does not define. Logged, then ignored.
    #[serde(flatten)]
    pub(crate) unknown: BTreeMap<String, Value>,
}

/// One message of the run's history.
#[derive(Debug, Deserialize)]
#[serde(
    tag = "role",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum InputMessage {
    User {
        content: InputUserContent,
    },
    Assistant {
        #[serde(default)]
        content: Option<String>,
        #[serde(default)]
        tool_calls: Vec<InputToolCall>,
    },
    Tool {
        content: String,
        tool_call_id: String,
        #[serde(default)]
        error: Option<String>,
    },
    System {
        content: String,
    },
    Developer {
        content: String,
    },
    /// Client-side material: dropped.
    Reasoning {},
    /// Client-side material: dropped.
    Activity {},
}

/// The content of a user message: a string, or a list of parts.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum InputUserContent {
    Text(String),
    Parts(Vec<Value>),
}

#[derive(Debug, Deserialize)]
pub(crate) struct InputToolCall {
    id: String,
    function: InputFunction,
}

#[derive(Debug, Deserialize)]
struct InputFunction {
    name: String,
    arguments: String,
}

/// A frontend tool the client offers for this run.
#[derive(Debug, Deserialize)]
pub(crate) struct InputTool {
    name: String,
    description: String,
    parameters: Value,
}

/// A context entry the client wants the model to see.
#[derive(Debug, Deserialize)]
pub(crate) struct InputContext {
    description: String,
    value: String,
}

/// A frontend tool, as the run needs it.
#[derive(Debug, Clone)]
pub(crate) struct FrontendTool {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) parameters: Value,
}

/// What one run needs from its input.
#[derive(Debug)]
pub(crate) struct Plan {
    pub(crate) thread_id: String,
    pub(crate) run_id: String,
    pub(crate) history: Vec<Message>,
    /// The message to answer. `None` when the run has nothing to answer.
    pub(crate) prompt: Option<Message>,
    pub(crate) documents: Vec<Document>,
    pub(crate) frontend: Vec<FrontendTool>,
}

/// The input cannot become a run: a part or call the spec defines is malformed.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct InputError(pub(crate) String);

/// `text`, cut to 64 characters (with `...` when cut) for errors and logs.
pub(crate) fn clip(text: &str) -> String {
    const MAX: usize = 64;
    if text.chars().count() <= MAX {
        return text.to_owned();
    }
    let head: String = text.chars().take(MAX).collect();
    format!("{head}...")
}

/// The AG-UI protocol version a request asks for: `1.x` is served, and
/// anything else is refused before the stream opens. A newer minor than
/// this crate speaks is served with a warning.
pub(crate) fn check_version(requested: Option<&str>) -> Result<(), String> {
    let Some(requested) = requested else {
        return Ok(());
    };
    let (major, minor) = requested
        .split_once('.')
        .ok_or_else(|| format!("protocolVersion {requested:?} is not a version"))?;
    let minor: u32 = minor
        .parse()
        .map_err(|_| format!("protocolVersion {requested:?} is not a version"))?;
    if major != "1" {
        return Err(format!(
            "protocolVersion {requested:?} is not supported; this server speaks {}",
            crate::PROTOCOL_VERSION
        ));
    }
    if minor > 0 {
        tracing::warn!(
            requested,
            "the client asks for a newer minor version; serving 1.0"
        );
    }
    Ok(())
}

/// Converts one run's input to its Rig plan.
pub(crate) fn convert(input: RunAgentInput) -> Result<Plan, InputError> {
    let mut names: HashMap<String, ToolName> = HashMap::new();
    let mut out: Vec<Message> = Vec::new();
    let mut results: Vec<ToolResult> = Vec::new();

    for (index, message) in input.messages.into_iter().enumerate() {
        if !matches!(message, InputMessage::Tool { .. }) {
            flush(&mut results, &mut out);
        }
        match message {
            InputMessage::User { content } => {
                let content = user_content(content, index)?;
                out.push(Message::User { content });
            }
            InputMessage::Assistant {
                content,
                tool_calls,
            } => {
                let mut items = Vec::new();
                if let Some(text) = content.filter(|text| !text.is_empty()) {
                    items.push(AssistantContent::Text(Text::new(text)));
                }
                for call in tool_calls {
                    let Ok(name) = ToolName::new(call.function.name.clone()) else {
                        tracing::warn!(call = %call.id, "a tool call without a name is dropped");
                        continue;
                    };
                    let arguments = serde_json::from_str::<Value>(&call.function.arguments)
                        .unwrap_or(Value::String(call.function.arguments.clone()));
                    names.insert(call.id.clone(), name.clone());
                    items.push(AssistantContent::ToolCall(ToolCall::from_wire(
                        call.id,
                        ToolFunction::new(name, arguments),
                    )));
                }
                out.push(Message::Assistant(AssistantMessage::new(items)));
            }
            InputMessage::Tool {
                content,
                tool_call_id,
                error,
            } => {
                let Some(name) = names.get(&tool_call_id).cloned() else {
                    tracing::warn!(call = %tool_call_id, "a tool message answers no call of this run; dropped");
                    continue;
                };
                results.push(ToolResult {
                    call: CallId::from_wire(tool_call_id),
                    name,
                    content: vec![ToolResultContent::Text(Text::new(content))],
                    is_error: error.is_some(),
                });
            }
            InputMessage::System { content } | InputMessage::Developer { content } => {
                out.push(Message::system(content));
            }
            InputMessage::Reasoning {} | InputMessage::Activity {} => {}
        }
    }
    flush(&mut results, &mut out);

    // Dangling calls get closed and split turns merged, so a client that
    // sends an unanswered call cannot break the provider request.
    let mut messages = repair(out).messages;
    let prompt = match messages.last() {
        Some(Message::User { .. }) => messages.pop(),
        _ => None,
    };

    let documents = input
        .context
        .into_iter()
        .map(|entry| Document {
            id: entry.description,
            text: entry.value,
            additional_props: HashMap::new(),
        })
        .collect();

    let frontend = input
        .tools
        .into_iter()
        .map(|tool| FrontendTool {
            name: tool.name,
            description: tool.description,
            parameters: tool.parameters,
        })
        .collect();

    Ok(Plan {
        thread_id: input.thread_id,
        run_id: input.run_id,
        history: messages,
        prompt,
        documents,
        frontend,
    })
}

fn flush(results: &mut Vec<ToolResult>, out: &mut Vec<Message>) {
    if !results.is_empty() {
        out.push(Message::tool_results(std::mem::take(results)));
    }
}

fn user_content(content: InputUserContent, index: usize) -> Result<Vec<UserContent>, InputError> {
    match content {
        InputUserContent::Text(text) => Ok(vec![UserContent::Text(Text::new(text))]),
        InputUserContent::Parts(parts) => {
            let mut items = Vec::new();
            for part in parts {
                if let Some(item) = user_part(&part, index)? {
                    items.push(item);
                }
            }
            Ok(items)
        }
    }
}

/// One content part. Kinds the crate cannot send to a model are skipped
/// with a warning, as the spec asks; a malformed part is an error.
fn user_part(part: &Value, index: usize) -> Result<Option<UserContent>, InputError> {
    let raw = part.get("type").and_then(Value::as_str).unwrap_or_default();
    // The client chose this text: it is clipped before it reaches an error or a log.
    let kind = clip(raw);
    let bad = |reason: &str| InputError(format!("message {index}: a {kind} part {reason}"));
    match raw {
        "text" => {
            let text = part
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| bad("needs a text field"))?;
            Ok(Some(UserContent::Text(Text::new(text))))
        }
        "image" | "document" => {
            let source = part.get("source").ok_or_else(|| bad("needs a source"))?;
            let value = source
                .get("value")
                .and_then(Value::as_str)
                .ok_or_else(|| bad("needs a source value"))?
                .to_owned();
            let mime = source.get("mimeType").and_then(Value::as_str);
            let data = match source.get("type").and_then(Value::as_str) {
                Some("data") => value,
                Some("url") => {
                    return Ok(Some(url_part(raw, value, mime)));
                }
                _ => return Err(bad("has an unknown source type")),
            };
            if raw == "image" {
                Ok(Some(UserContent::Image(Image {
                    data: DocumentSourceKind::Base64(data),
                    media_type: mime.and_then(image_media_type),
                    detail: None,
                    native: None,
                })))
            } else {
                Ok(Some(UserContent::Document(DocumentContent {
                    data: DocumentData::File(DocumentSourceKind::Base64(data)),
                    media_type: mime.and_then(document_media_type),
                    ..Default::default()
                })))
            }
        }
        _ => {
            tracing::warn!(
                kind = %kind,
                message = index,
                "a content part the crate cannot send to the model is skipped"
            );
            Ok(None)
        }
    }
}

fn url_part(kind: &str, url: String, mime: Option<&str>) -> UserContent {
    if kind == "image" {
        UserContent::Image(Image {
            data: DocumentSourceKind::Url(url),
            media_type: mime.and_then(image_media_type),
            detail: None,
            native: None,
        })
    } else {
        UserContent::Document(DocumentContent {
            data: DocumentData::File(DocumentSourceKind::Url(url)),
            media_type: mime.and_then(document_media_type),
            ..Default::default()
        })
    }
}

fn image_media_type(mime: &str) -> Option<ImageMediaType> {
    Some(match mime {
        "image/jpeg" | "image/jpg" => ImageMediaType::JPEG,
        "image/png" => ImageMediaType::PNG,
        "image/gif" => ImageMediaType::GIF,
        "image/webp" => ImageMediaType::WEBP,
        "image/heic" => ImageMediaType::HEIC,
        "image/heif" => ImageMediaType::HEIF,
        "image/svg+xml" => ImageMediaType::SVG,
        _ => return None,
    })
}

fn document_media_type(mime: &str) -> Option<DocumentMediaType> {
    Some(match mime {
        "application/pdf" => DocumentMediaType::PDF,
        "text/plain" => DocumentMediaType::TXT,
        "text/html" => DocumentMediaType::HTML,
        "text/markdown" => DocumentMediaType::MARKDOWN,
        "text/csv" => DocumentMediaType::CSV,
        "text/xml" | "application/xml" => DocumentMediaType::XML,
        _ => return None,
    })
}

#[cfg(test)]
mod tests;
