//! A backend tool: the call and its result stream, and the answer follows.

use anyhow::ensure;
use rig_ag_ui::AgUiServer;
use rig_agent::AgentBuilder;
use rig_core::message::ToolName;
use rig_core::test_utils::{MockCompletionModel, MockStreamEvent};
use rig_core::tool::{DynamicTool, ToolExecutionError, ToolOutput};
use rig_core::wasm_compat::WasmBoxedFuture;
use serde_json::{Value, json};

use crate::{kinds, run, run_input, spawn};

/// The body of the backend tool: it answers at once.
fn weather(_arguments: Value) -> WasmBoxedFuture<'static, Result<ToolOutput, ToolExecutionError>> {
    Box::pin(async { Ok(ToolOutput::text("sunny")) })
}

fn tool() -> DynamicTool {
    DynamicTool::new(
        ToolName::new("weather").expect("a name"),
        "Weather for a city",
        json!({"type": "object", "properties": {"city": {"type": "string"}}}),
        weather,
    )
}

#[tokio::test]
async fn backend_tool_call_and_result_stream_then_the_answer() -> anyhow::Result<()> {
    let model = MockCompletionModel::from_stream_turns([
        vec![
            MockStreamEvent::text("Checking."),
            MockStreamEvent::tool_call("c1", "weather", json!({"city": "Lima"})),
            MockStreamEvent::final_response_with_default_usage(),
        ],
        vec![
            MockStreamEvent::text("Sunny in Lima."),
            MockStreamEvent::final_response_with_default_usage(),
        ],
    ]);
    let agent = AgentBuilder::new(model)
        .name("Helper")
        .dynamic_tool(tool())
        .default_max_turns(4)
        .build();
    let url = spawn(AgUiServer::new(agent)).await?;

    let body = run_input(
        "run-1",
        json!([{"role": "user", "content": "weather in Lima?"}]),
    );
    let (_, events) = run(&url, &body).await?;
    let kinds = kinds(&events);
    ensure!(
        kinds.starts_with(&[
            "RUN_STARTED",
            "TEXT_MESSAGE_START",
            "TEXT_MESSAGE_CONTENT",
            "TEXT_MESSAGE_END",
            "TOOL_CALL_START",
            "TOOL_CALL_ARGS",
            "TOOL_CALL_END",
        ]),
        "{kinds:?}"
    );
    let text_id = &events[1]["messageId"];
    let call = events
        .iter()
        .find(|e| e["type"] == "TOOL_CALL_START")
        .expect("a call");
    ensure!(call["toolCallName"] == "weather", "{events:?}");
    ensure!(
        call["parentMessageId"] == *text_id,
        "the call's parent is the turn's text: {events:?}"
    );

    let result = events
        .iter()
        .find(|e| e["type"] == "TOOL_CALL_RESULT")
        .expect("a result");
    ensure!(result["toolCallId"] == call["toolCallId"], "{events:?}");
    ensure!(
        result["content"] == "sunny" && result["role"] == "tool",
        "{events:?}"
    );

    let answer = events
        .iter()
        .filter(|e| e["type"] == "TEXT_MESSAGE_CONTENT")
        .map(|e| e["delta"].as_str().unwrap_or_default().to_owned())
        .collect::<String>();
    ensure!(answer.contains("Sunny in Lima."), "{events:?}");
    ensure!(kinds.last() == Some(&"RUN_FINISHED"), "{kinds:?}");
    ensure!(
        events.last().unwrap()["outcome"] == json!({"type": "success"}),
        "{events:?}"
    );
    Ok(())
}
