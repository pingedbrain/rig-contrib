//! The events this crate sends, as AG-UI 1.0 spells them. Private: the
//! public surface is the server, not the protocol types.

use serde::Serialize;

/// One event on the stream. Each serializes to one JSON object, sent as one
/// SSE `data:` line. Optional fields are left out when unset, never `null`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "SCREAMING_SNAKE_CASE",
    rename_all_fields = "camelCase"
)]
pub(crate) enum Event {
    RunStarted {
        thread_id: String,
        run_id: String,
        protocol_version: &'static str,
    },
    RunFinished {
        thread_id: String,
        run_id: String,
        outcome: Outcome,
    },
    RunError {
        message: String,
        code: &'static str,
    },
    TextMessageStart {
        message_id: String,
        role: &'static str,
    },
    TextMessageContent {
        message_id: String,
        delta: String,
    },
    TextMessageEnd {
        message_id: String,
    },
    ToolCallStart {
        tool_call_id: String,
        tool_call_name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        parent_message_id: Option<String>,
    },
    ToolCallArgs {
        tool_call_id: String,
        delta: String,
    },
    ToolCallEnd {
        tool_call_id: String,
    },
    ToolCallResult {
        message_id: String,
        tool_call_id: String,
        content: String,
        role: &'static str,
    },
    ReasoningStart {
        message_id: String,
    },
    ReasoningMessageStart {
        message_id: String,
        role: &'static str,
    },
    ReasoningMessageContent {
        message_id: String,
        delta: String,
    },
    ReasoningMessageEnd {
        message_id: String,
    },
    ReasoningEnd {
        message_id: String,
    },
}

/// How a run ended, as `RUN_FINISHED` reports it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum Outcome {
    /// The run answered. `pending_tool_call_ids` lists the frontend calls
    /// the client must still answer; omitted when there are none.
    Success {
        #[serde(skip_serializing_if = "Option::is_none")]
        pending_tool_call_ids: Option<Vec<String>>,
    },
    /// The run was stopped on purpose, for example by its time limit.
    Cancelled,
}

impl Event {
    /// The JSON text of this event, for one SSE `data:` line.
    pub(crate) fn to_json(&self) -> String {
        // Every field is a string, a number or a list of strings, so this
        // cannot fail; the fallback keeps the crate free of panics.
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_fields_are_omitted_not_null() {
        let json = Event::ToolCallStart {
            tool_call_id: "c1".into(),
            tool_call_name: "weather".into(),
            parent_message_id: None,
        }
        .to_json();
        assert_eq!(
            json,
            r#"{"type":"TOOL_CALL_START","toolCallId":"c1","toolCallName":"weather"}"#
        );
        let finished = Event::RunFinished {
            thread_id: "t".into(),
            run_id: "r".into(),
            outcome: Outcome::Success {
                pending_tool_call_ids: None,
            },
        }
        .to_json();
        assert_eq!(
            finished,
            r#"{"type":"RUN_FINISHED","threadId":"t","runId":"r","outcome":{"type":"success"}}"#
        );
    }
}
