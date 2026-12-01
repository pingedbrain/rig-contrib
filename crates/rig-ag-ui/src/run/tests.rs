//! Mapper tests. Each emitted list is also checked against the AG-UI
//! ordering rules, so every test covers them.

use std::collections::HashSet;

use rig_core::message::{
    AssistantContent, CallId, Text, ToolCall, ToolFunction, ToolName, ToolResult, ToolResultContent,
};
use rig_core::streaming::{Item, Part, PartKind, StreamEvent};
use serde_json::{Value, json};

use super::*;
use crate::wire::Outcome;

fn start(index: u32, kind: PartKind) -> MultiTurnStreamItem {
    MultiTurnStreamItem::StreamAssistantItem(Item::Event(StreamEvent::Start {
        part: Part::new(index),
        kind,
        name: None,
    }))
}

fn delta(index: u32, text: &str, reasoning: bool) -> MultiTurnStreamItem {
    let part = Part::new(index);
    let event = if reasoning {
        StreamEvent::Reasoning {
            part,
            text: text.to_owned(),
        }
    } else {
        StreamEvent::Text {
            part,
            text: text.to_owned(),
        }
    };
    MultiTurnStreamItem::StreamAssistantItem(Item::Event(event))
}

fn end(index: u32) -> MultiTurnStreamItem {
    MultiTurnStreamItem::StreamAssistantItem(Item::Event(StreamEvent::End {
        part: Part::new(index),
        content: AssistantContent::Text(Text::new("")),
    }))
}

fn call(id: &str, name: &str) -> MultiTurnStreamItem {
    MultiTurnStreamItem::ToolCall {
        tool_call: ToolCall::from_wire(
            id,
            ToolFunction::new(ToolName::new(name).unwrap(), json!({"city": "Lima"})),
        ),
    }
}

fn result(id: &str, output: &str) -> MultiTurnStreamItem {
    MultiTurnStreamItem::ToolResult {
        tool_result: ToolResult {
            call: CallId::from_wire(id),
            name: ToolName::new("weather").unwrap(),
            content: vec![ToolResultContent::Text(Text::new(output))],
            is_error: false,
        },
    }
}

fn json_of(events: &[Event]) -> Vec<Value> {
    events
        .iter()
        .map(|event| serde_json::from_str(&event.to_json()).unwrap())
        .collect()
}

fn kinds(json: &[Value]) -> Vec<&str> {
    json.iter()
        .map(|event| event["type"].as_str().unwrap_or_default())
        .collect()
}

/// Replays a whole run's events and checks the AG-UI 1.0 ordering rules:
/// the run opens first and ends once; every message, reasoning span and
/// call is opened, extended and closed by id; all are closed before the
/// terminal event; no field is `null`.
fn assert_well_formed(events: &[Value]) {
    assert_eq!(
        events[0]["type"], "RUN_STARTED",
        "the first event: {events:?}"
    );
    let mut open_messages: HashSet<String> = HashSet::new();
    let mut open_calls: HashSet<String> = HashSet::new();
    let mut terminal = false;
    for (index, event) in events.iter().enumerate() {
        assert!(!terminal, "nothing after the terminal event: {events:?}");
        assert!(!has_null(event), "no null members: {event}");
        let kind = event["type"].as_str().unwrap_or_default();
        let id = |key: &str| event[key].as_str().unwrap_or_default().to_owned();
        match kind {
            "RUN_STARTED" => assert_eq!(index, 0, "RUN_STARTED only first"),
            "RUN_FINISHED" | "RUN_ERROR" => {
                assert!(
                    open_messages.is_empty(),
                    "open messages at {kind}: {open_messages:?}"
                );
                assert!(
                    open_calls.is_empty(),
                    "open calls at {kind}: {open_calls:?}"
                );
                terminal = true;
            }
            "TEXT_MESSAGE_START" | "REASONING_MESSAGE_START" => {
                assert!(
                    open_messages.insert(id("messageId")),
                    "opened twice: {event}"
                );
            }
            "TEXT_MESSAGE_CONTENT" | "REASONING_MESSAGE_CONTENT" => {
                assert!(
                    open_messages.contains(&id("messageId")),
                    "content after close: {event}"
                );
            }
            "TEXT_MESSAGE_END" | "REASONING_MESSAGE_END" => {
                assert!(
                    open_messages.remove(&id("messageId")),
                    "end without start: {event}"
                );
            }
            "REASONING_START" | "REASONING_END" => {}
            "TOOL_CALL_START" => {
                assert!(
                    open_calls.insert(id("toolCallId")),
                    "call opened twice: {event}"
                );
            }
            "TOOL_CALL_ARGS" => {
                assert!(
                    open_calls.contains(&id("toolCallId")),
                    "args after close: {event}"
                );
            }
            "TOOL_CALL_END" => {
                assert!(
                    open_calls.remove(&id("toolCallId")),
                    "call end without start: {event}"
                );
            }
            "TOOL_CALL_RESULT" => {
                assert!(
                    !open_calls.contains(&id("toolCallId")),
                    "result before the call ended: {event}"
                );
            }
            other => panic!("unexpected event {other}"),
        }
    }
    assert!(terminal, "the run ends with RUN_FINISHED or RUN_ERROR");
}

fn has_null(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Array(items) => items.iter().any(has_null),
        Value::Object(map) => map.values().any(has_null),
        _ => false,
    }
}

/// A run: the start, the items, then the finish with `outcome`.
fn run_items(mapper: &mut Mapper, items: &[MultiTurnStreamItem], outcome: Outcome) -> Vec<Value> {
    let mut events = vec![mapper.started()];
    for item in items {
        events.extend(mapper.on(item));
    }
    events.extend(mapper.finish(outcome));
    let json = json_of(&events);
    assert_well_formed(&json);
    json
}

const SUCCESS: Outcome = Outcome::Success {
    pending_tool_call_ids: None,
};

#[test]
fn text_only_run_streams_one_message() {
    let mut mapper = Mapper::new("thread", "run", false, HashSet::new());
    let json = run_items(
        &mut mapper,
        &[
            start(0, PartKind::Text),
            delta(0, "po", false),
            delta(0, "ng", false),
            end(0),
        ],
        SUCCESS,
    );
    assert_eq!(
        kinds(&json),
        [
            "RUN_STARTED",
            "TEXT_MESSAGE_START",
            "TEXT_MESSAGE_CONTENT",
            "TEXT_MESSAGE_CONTENT",
            "TEXT_MESSAGE_END",
            "RUN_FINISHED",
        ]
    );
    assert_eq!(json[1]["messageId"], "run-1");
    assert_eq!(json[2]["delta"], "po");
}

#[test]
fn tool_call_and_result_keep_the_turn_parent() {
    let mut mapper = Mapper::new("thread", "run", false, HashSet::new());
    let json = run_items(
        &mut mapper,
        &[
            start(0, PartKind::Text),
            delta(0, "Checking.", false),
            end(0),
            call("c1", "weather"),
            result("c1", "sunny"),
            start(1, PartKind::Text),
            delta(1, "Sunny in Lima.", false),
            end(1),
        ],
        SUCCESS,
    );
    let start = json
        .iter()
        .find(|e| e["type"] == "TOOL_CALL_START")
        .expect("a call start");
    assert_eq!(
        start["parentMessageId"], "run-1",
        "the call's parent is the turn's text"
    );
    assert_eq!(start["toolCallName"], "weather");
    let answer = json
        .iter()
        .find(|e| e["type"] == "TOOL_CALL_RESULT")
        .expect("a result");
    assert_eq!(answer["toolCallId"], "c1");
    assert_eq!(answer["content"], "sunny");
    assert_eq!(answer["role"], "tool");
}

#[test]
fn reasoning_is_dropped_unless_enabled() {
    let items = [
        start(0, PartKind::Reasoning),
        delta(0, "hmm", true),
        end(0),
        start(1, PartKind::Text),
        delta(1, "ok", false),
        end(1),
    ];

    let mut off = Mapper::new("thread", "run", false, HashSet::new());
    let quiet = run_items(&mut off, &items, SUCCESS);
    assert!(kinds(&quiet).iter().all(|k| !k.starts_with("REASONING")));

    let mut on = Mapper::new("thread", "run", true, HashSet::new());
    let loud = run_items(&mut on, &items, SUCCESS);
    let loud_kinds = kinds(&loud);
    assert!(loud_kinds.contains(&"REASONING_START"));
    assert!(loud_kinds.contains(&"REASONING_MESSAGE_CONTENT"));
    assert!(loud_kinds.contains(&"REASONING_END"));
}

#[test]
fn cancel_closes_open_message_and_reasoning_before_the_outcome() {
    let mut mapper = Mapper::new("thread", "run", true, HashSet::new());
    let mut events = vec![mapper.started()];
    events.extend(mapper.on(&start(0, PartKind::Text)));
    events.extend(mapper.on(&delta(0, "partial", false)));
    events.extend(mapper.on(&start(1, PartKind::Reasoning)));
    events.extend(mapper.on(&delta(1, "thinking", true)));
    events.extend(mapper.finish(Outcome::Cancelled));
    let json = json_of(&events);
    assert_well_formed(&json);
    let tail: Vec<&str> = kinds(&json).into_iter().rev().take(4).collect();
    assert_eq!(
        tail,
        [
            "RUN_FINISHED",
            "REASONING_END",
            "REASONING_MESSAGE_END",
            "TEXT_MESSAGE_END"
        ]
    );
    assert_eq!(json[json.len() - 1]["outcome"]["type"], "cancelled");
}

/// A backend output as Rig reports it while the batch runs.
fn output(id: &str, text: &str, index: usize) -> MultiTurnStreamItem {
    MultiTurnStreamItem::ToolResultItem {
        tool_result: ToolResult {
            call: CallId::from_wire(id),
            name: ToolName::new("weather").unwrap(),
            content: vec![ToolResultContent::Text(Text::new(text))],
            is_error: false,
        },
        index,
        count: 1,
    }
}

#[test]
fn a_frontend_stop_answers_backend_calls_and_asks_only_for_frontend_calls() {
    let frontend = HashSet::from(["confirm".to_owned()]);
    let mut mapper = Mapper::new("thread", "run", false, frontend);
    let mut events = vec![mapper.started()];
    // A backend call settled before the frontend call, a frontend call, and
    // a backend call that never got to run.
    for item in [
        call("c1", "weather"),
        output("c1", "sunny", 0),
        call("c2", "confirm"),
        call("c3", "weather"),
    ] {
        events.extend(mapper.on(&item));
    }
    let (answers, pending) = mapper.frontend_stop();
    assert_eq!(
        pending,
        ["c2"],
        "only the frontend call is left for the client"
    );
    events.extend(answers);
    events.extend(mapper.finish(Outcome::Success {
        pending_tool_call_ids: Some(pending),
    }));
    let json = json_of(&events);
    assert_well_formed(&json);
    let results: Vec<&Value> = json
        .iter()
        .filter(|e| e["type"] == "TOOL_CALL_RESULT")
        .collect();
    assert_eq!(results.len(), 2, "every backend call is answered: {json:?}");
    assert_eq!(results[0]["toolCallId"], "c1");
    assert_eq!(results[0]["content"], "sunny");
    assert_eq!(results[1]["toolCallId"], "c3");
    assert!(
        results[1]["content"]
            .as_str()
            .unwrap_or_default()
            .contains("did not run")
    );
    assert!(
        json.iter()
            .all(|e| e["toolCallId"] != "c2" || e["type"] != "TOOL_CALL_RESULT")
    );
    assert_eq!(
        json[json.len() - 1]["outcome"]["pendingToolCallIds"],
        json!(["c2"])
    );
}

#[test]
fn error_closes_open_items_then_reports() {
    let mut mapper = Mapper::new("thread", "run", false, HashSet::new());
    let mut events = vec![mapper.started()];
    events.extend(mapper.on(&start(0, PartKind::Text)));
    events.extend(mapper.on(&delta(0, "half", false)));
    events.extend(mapper.fail("provider_unavailable", "try again".to_owned()));
    let json = json_of(&events);
    assert_well_formed(&json);
    let last = &json[json.len() - 1];
    assert_eq!(last["code"], "provider_unavailable");
    assert_eq!(last["message"], "try again");
}

#[test]
fn empty_text_deltas_are_not_sent() {
    let mut mapper = Mapper::new("thread", "run", false, HashSet::new());
    let json = run_items(
        &mut mapper,
        &[start(0, PartKind::Text), delta(0, "", false), end(0)],
        SUCCESS,
    );
    assert!(kinds(&json).iter().all(|k| *k != "TEXT_MESSAGE_CONTENT"));
}

#[test]
fn json_results_are_serialized() {
    let mut mapper = Mapper::new("thread", "run", false, HashSet::new());
    let item = MultiTurnStreamItem::ToolResult {
        tool_result: ToolResult {
            call: CallId::from_wire("c9"),
            name: ToolName::new("data").unwrap(),
            content: vec![ToolResultContent::Json {
                value: json!({"ok": true}),
            }],
            is_error: false,
        },
    };
    let json = run_items(&mut mapper, &[call("c9", "data"), item], SUCCESS);
    let answer = json
        .iter()
        .find(|e| e["type"] == "TOOL_CALL_RESULT")
        .unwrap();
    assert_eq!(answer["content"], r#"{"ok":true}"#);
}

#[test]
fn max_turns_is_a_run_error_with_its_own_code() {
    let error = PromptError::MaxTurns {
        max_turns: 1,
        chat_history: Vec::new(),
        prompt: rig_core::message::Message::user("hi"),
    };
    let (code, message) = failure(&error);
    assert_eq!(code, "max_turns");
    assert!(message.contains("default_max_turns"), "{message}");
    let mut mapper = Mapper::new("thread", "run", false, HashSet::new());
    let mut events = vec![mapper.started()];
    events.extend(mapper.fail(code, message));
    let json = json_of(&events);
    assert_well_formed(&json);
    assert_eq!(json[json.len() - 1]["code"], "max_turns");
}
