//! Frontend tools: the run ends with the call pending, and the client's
//! next run carries the answer.

use anyhow::ensure;
use rig_ag_ui::AgUiServer;
use rig_agent::{Agent, AgentBuilder};
use rig_core::test_utils::{MockCompletionModel, MockStreamEvent};
use serde_json::json;

use crate::{kinds, run, run_input, spawn};

fn confirm_tool() -> serde_json::Value {
    json!([{"name": "confirm", "description": "Ask the user to approve", "parameters": {
        "type": "object", "properties": {"action": {"type": "string"}}
    }}])
}

#[tokio::test]
async fn frontend_call_ends_the_run_then_the_answer_continues_it() -> anyhow::Result<()> {
    let model = MockCompletionModel::from_stream_turns([
        vec![
            MockStreamEvent::tool_call("c1", "confirm", json!({"action": "deploy"})),
            MockStreamEvent::final_response_with_default_usage(),
        ],
        vec![
            MockStreamEvent::text("Deployed."),
            MockStreamEvent::final_response_with_default_usage(),
        ],
    ]);
    let build_model = model.clone();
    let server = AgUiServer::from_factory(move |tools| -> Agent {
        AgentBuilder::new(build_model.clone())
            .name("Helper")
            .dynamic_tools(tools)
            .default_max_turns(4)
            .build()
    });
    let url = spawn(server).await?;

    // Run 1: the model asks for the frontend tool.
    let mut first = run_input("run-1", json!([{"role": "user", "content": "deploy?"}]));
    first["tools"] = confirm_tool();
    let (_, events) = run(&url, &first).await?;
    ensure!(kinds(&events).first() == Some(&"RUN_STARTED"), "{events:?}");
    let start = events
        .iter()
        .find(|e| e["type"] == "TOOL_CALL_START")
        .expect("the call streams");
    ensure!(start["toolCallName"] == "confirm", "{events:?}");
    let call_id = start["toolCallId"].as_str().unwrap_or_default().to_owned();
    ensure!(
        !events.iter().any(|e| e["type"] == "TOOL_CALL_RESULT"),
        "the server never answers a frontend call: {events:?}"
    );
    let finished = events.last().expect("a terminal event");
    ensure!(finished["type"] == "RUN_FINISHED", "{events:?}");
    ensure!(
        finished["outcome"] == json!({"type": "success", "pendingToolCallIds": [call_id]}),
        "{events:?}"
    );

    // Run 2: the client answers, and the model continues from the answer.
    let second = json!({
        "threadId": "thread-1",
        "runId": "run-2",
        "tools": confirm_tool(),
        "messages": [
            {"role": "user", "content": "deploy?"},
            {"role": "assistant", "toolCalls": [{
                "id": call_id, "type": "function",
                "function": {"name": "confirm", "arguments": "{\"action\":\"deploy\"}"}
            }]},
            {"role": "tool", "toolCallId": call_id, "content": "approved"}
        ]
    });
    let (_, events) = run(&url, &second).await?;
    let text: String = events
        .iter()
        .filter(|e| e["type"] == "TEXT_MESSAGE_CONTENT")
        .map(|e| e["delta"].as_str().unwrap_or_default().to_owned())
        .collect();
    ensure!(text == "Deployed.", "{events:?}");
    let finished = events.last().expect("a terminal event");
    ensure!(
        finished["outcome"] == json!({"type": "success"}),
        "{events:?}"
    );

    let requests = model.requests();
    ensure!(
        requests.len() == 2,
        "two model calls, got {}",
        requests.len()
    );
    let sent = serde_json::to_string(&requests[1].chat_history)?;
    ensure!(sent.contains("approved"), "the second call sees the answer");
    Ok(())
}

/// A backend tool that answers at once.
fn weather_tool() -> rig_core::tool::DynamicTool {
    rig_core::tool::DynamicTool::new(
        rig_core::message::ToolName::new("weather").expect("a name"),
        "Weather for a city",
        json!({"type": "object"}),
        |_arguments: serde_json::Value| {
            Box::pin(async { Ok(rig_core::tool::ToolOutput::text("sunny")) })
        },
    )
}

#[tokio::test]
async fn a_backend_call_beside_a_frontend_call_is_answered_and_only_the_frontend_call_pends()
-> anyhow::Result<()> {
    // One model turn asks for both: the backend call runs first, then the
    // frontend call stops the run.
    let model = MockCompletionModel::from_stream_turns([vec![
        MockStreamEvent::tool_call("w1", "weather", json!({"city": "Lima"})),
        MockStreamEvent::tool_call("c1", "confirm", json!({"action": "deploy"})),
        MockStreamEvent::final_response_with_default_usage(),
    ]]);
    let build_model = model.clone();
    let server = AgUiServer::from_factory(move |tools| -> Agent {
        AgentBuilder::new(build_model.clone())
            .name("Helper")
            .dynamic_tool(weather_tool())
            .dynamic_tools(tools)
            .default_max_turns(4)
            .build()
    });
    let url = spawn(server).await?;

    let mut body = run_input(
        "run-mixed",
        json!([{"role": "user", "content": "weather, then deploy"}]),
    );
    body["tools"] = confirm_tool();
    let (_, events) = run(&url, &body).await?;

    let answer = events
        .iter()
        .find(|e| e["type"] == "TOOL_CALL_RESULT" && e["toolCallId"] == "w1")
        .expect("the backend call is answered in this run");
    ensure!(answer["content"] == "sunny", "{events:?}");
    ensure!(
        !events
            .iter()
            .any(|e| e["type"] == "TOOL_CALL_RESULT" && e["toolCallId"] == "c1"),
        "the frontend call is never answered by the server: {events:?}"
    );
    let finished = events.last().expect("a terminal event");
    ensure!(
        finished["outcome"] == json!({"type": "success", "pendingToolCallIds": ["c1"]}),
        "only the frontend call is pending: {events:?}"
    );
    ensure!(
        model.request_count() == 1,
        "the run stops; no second model call"
    );
    Ok(())
}

/// Stops every run at the dispatch of `weather`, with a cancel that has
/// nothing to do with frontend tools.
struct StopAtWeather;

impl rig_agent::agent::AgentHook for StopAtWeather {
    async fn on_dispatch(
        &self,
        _ctx: &rig_agent::agent::HookContext,
        event: rig_agent::agent::DispatchEvent<'_>,
    ) -> rig_agent::agent::DispatchAction {
        match event.kind {
            rig_core::effect::EffectKind::ToolCall { name, .. } if name == "weather" => {
                rig_agent::agent::DispatchAction::Deny(rig_core::error::ErrorReport::new(
                    rig_core::error::ErrorKind::Cancelled,
                    "stopped by a test hook",
                ))
            }
            _ => rig_agent::agent::DispatchAction::Proceed,
        }
    }
}

#[tokio::test]
async fn a_cancel_from_another_hook_is_not_a_frontend_pause() -> anyhow::Result<()> {
    let model = MockCompletionModel::from_stream_turns([vec![
        MockStreamEvent::tool_call("w1", "weather", json!({"city": "Lima"})),
        MockStreamEvent::final_response_with_default_usage(),
    ]]);
    let build_model = model.clone();
    let server = AgUiServer::from_factory(move |tools| -> Agent {
        AgentBuilder::new(build_model.clone())
            .name("Helper")
            .dynamic_tool(weather_tool())
            .dynamic_tools(tools)
            .add_hook(StopAtWeather)
            .default_max_turns(4)
            .build()
    });
    let url = spawn(server).await?;

    let mut body = run_input(
        "run-cancel",
        json!([{"role": "user", "content": "weather?"}]),
    );
    body["tools"] = confirm_tool();
    let (_, events) = run(&url, &body).await?;
    let finished = events.last().expect("a terminal event");
    ensure!(
        finished["outcome"] == json!({"type": "cancelled"}),
        "a stop by another hook is cancelled, not pending: {events:?}"
    );
    ensure!(
        !events
            .iter()
            .any(|e| e["outcome"].get("pendingToolCallIds").is_some()),
        "nothing is pending: {events:?}"
    );
    Ok(())
}
