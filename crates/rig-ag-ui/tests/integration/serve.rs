//! A text run streams the exact events, as SSE with LF framing.

use anyhow::ensure;
use rig_ag_ui::AgUiServer;
use rig_agent::AgentBuilder;
use rig_core::test_utils::{MockCompletionModel, MockStreamEvent};
use serde_json::json;

use crate::{kinds, post, run_input, spawn, sse_events};

#[tokio::test]
async fn text_run_streams_the_exact_events() -> anyhow::Result<()> {
    let model = MockCompletionModel::from_stream_turns([vec![
        MockStreamEvent::text("po"),
        MockStreamEvent::text("ng"),
        MockStreamEvent::final_response_with_default_usage(),
    ]]);
    let agent = AgentBuilder::new(model).name("Echo").build();
    let url = spawn(AgUiServer::new(agent)).await?;

    let body = run_input("run-1", json!([{"role": "user", "content": "ping?"}]));
    let response = post(&url, &body, None).await?;
    ensure!(response.status() == 200, "status {}", response.status());
    let content_type = response.headers()["content-type"].to_str()?.to_owned();
    ensure!(
        content_type.starts_with("text/event-stream"),
        "content type {content_type}"
    );
    let text = response.text().await?;
    ensure!(!text.contains('\r'), "LF framing only");
    let events = sse_events(&text)?;
    ensure!(
        kinds(&events)
            == [
                "RUN_STARTED",
                "TEXT_MESSAGE_START",
                "TEXT_MESSAGE_CONTENT",
                "TEXT_MESSAGE_CONTENT",
                "TEXT_MESSAGE_END",
                "RUN_FINISHED",
            ],
        "{events:?}"
    );
    ensure!(events[0]["protocolVersion"] == "1.0", "{events:?}");
    ensure!(events[0]["threadId"] == "thread-1" && events[0]["runId"] == "run-1");
    ensure!(events[2]["delta"] == "po" && events[3]["delta"] == "ng");
    ensure!(
        events[5]["outcome"] == json!({"type": "success"}),
        "{events:?}"
    );
    Ok(())
}
