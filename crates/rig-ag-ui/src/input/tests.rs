//! Input tests: each message role and part converts as the design says.

use rig_core::message::Message;
use serde_json::{Value, json};

use super::*;

fn parse(value: Value) -> RunAgentInput {
    serde_json::from_value(value).expect("the input parses")
}

fn run(messages: Value) -> RunAgentInput {
    parse(json!({"threadId": "t", "runId": "r", "messages": messages}))
}

#[test]
fn user_text_becomes_the_prompt() {
    let plan = convert(run(json!([{"role": "user", "content": "hi"}]))).unwrap();
    assert!(plan.history.is_empty());
    assert!(matches!(plan.prompt, Some(Message::User { .. })));
}

#[test]
fn empty_or_assistant_ending_runs_have_no_prompt() {
    assert!(convert(run(json!([]))).unwrap().prompt.is_none());
    let plan = convert(run(json!([
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": "hello"}
    ])))
    .unwrap();
    assert!(plan.prompt.is_none());
    assert_eq!(plan.history.len(), 2);
}

#[test]
fn tool_exchange_becomes_a_tool_result_prompt() {
    let plan = convert(run(json!([
        {"role": "user", "content": "weather?"},
        {"role": "assistant", "content": null, "toolCalls": [
            {"id": "c1", "type": "function", "function": {"name": "weather", "arguments": "{\"city\":\"Lima\"}"}}
        ]},
        {"role": "tool", "toolCallId": "c1", "content": "sunny"}
    ])))
    .unwrap();
    assert_eq!(
        plan.history.len(),
        2,
        "the user and the assistant turn are history"
    );
    match plan.prompt {
        Some(Message::User { content }) => assert_eq!(content.len(), 1),
        other => panic!("expected a tool-result prompt, got {other:?}"),
    }
}

#[test]
fn a_tool_message_without_a_call_is_dropped() {
    let plan = convert(run(json!([
        {"role": "user", "content": "hi"},
        {"role": "tool", "toolCallId": "nobody", "content": "x"}
    ])))
    .unwrap();
    assert!(plan.history.is_empty());
    assert!(plan.prompt.is_some());
}

#[test]
fn a_dangling_call_is_repaired_not_rejected() {
    let plan = convert(run(json!([
        {"role": "assistant", "toolCalls": [
            {"id": "c1", "function": {"name": "weather", "arguments": "{}"}}
        ]},
        {"role": "user", "content": "never mind"}
    ])))
    .unwrap();
    assert!(plan.prompt.is_some());
}

#[test]
fn system_developer_and_client_only_roles() {
    let plan = convert(run(json!([
        {"role": "system", "content": "be brief"},
        {"role": "developer", "content": "use metric"},
        {"role": "reasoning", "encryptedValue": "x"},
        {"role": "activity", "activityType": "x", "content": {}},
        {"role": "user", "content": "hi"}
    ])))
    .unwrap();
    assert_eq!(
        plan.history.len(),
        2,
        "two system messages; reasoning and activity are dropped"
    );
    assert!(
        plan.history
            .iter()
            .all(|m| matches!(m, Message::System { .. }))
    );
}

#[test]
fn user_parts_convert_and_unknown_kinds_are_skipped() {
    let plan = convert(run(json!([{"role": "user", "content": [
        {"type": "text", "text": "look"},
        {"type": "image", "source": {"type": "url", "value": "https://example.com/a.png", "mimeType": "image/png"}},
        {"type": "audio", "source": {"type": "data", "value": "AAAA", "mimeType": "audio/wav"}},
        {"type": "document", "source": {"type": "data", "value": "JVBER", "mimeType": "application/pdf"}}
    ]}])))
    .unwrap();
    match plan.prompt {
        Some(Message::User { content }) => assert_eq!(content.len(), 3),
        other => panic!("expected a user prompt, got {other:?}"),
    }
}

#[test]
fn a_malformed_part_is_an_input_error() {
    let error = convert(run(json!([{"role": "user", "content": [
        {"type": "text"}
    ]}])))
    .unwrap_err();
    assert!(error.to_string().contains("text field"), "{error}");
}

#[test]
fn context_becomes_documents_and_tools_become_frontend_tools() {
    let input = parse(json!({
        "threadId": "t", "runId": "r",
        "messages": [{"role": "user", "content": "hi"}],
        "context": [{"description": "locale", "value": "es-PE"}],
        "tools": [{"name": "confirm", "description": "ask", "parameters": {"type": "object"}}]
    }));
    let plan = convert(input).unwrap();
    assert_eq!(plan.documents.len(), 1);
    assert_eq!(plan.documents[0].id, "locale");
    assert_eq!(plan.documents[0].text, "es-PE");
    assert_eq!(plan.frontend[0].name, "confirm");
}

#[test]
fn null_state_is_absent_and_unknown_members_are_kept_aside() {
    let input = parse(json!({
        "threadId": "t", "runId": "r", "state": null, "fancy": 1,
        "messages": []
    }));
    assert!(input.state.is_none());
    assert!(input.unknown.contains_key("fancy"));
}

#[test]
fn protocol_versions() {
    assert!(check_version(None).is_ok());
    assert!(check_version(Some("1.0")).is_ok());
    assert!(
        check_version(Some("1.7")).is_ok(),
        "a newer minor is served"
    );
    assert!(
        check_version(Some("2.0")).is_err(),
        "another major is refused"
    );
    assert!(check_version(Some("latest")).is_err());
}
