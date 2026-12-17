//! Limits: body size, concurrent runs, and the run's time limit.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

use anyhow::{Context as _, ensure};
use rig_ag_ui::AgUiServer;
use rig_agent::{Agent, AgentBuilder};
use rig_core::message::ToolName;
use rig_core::test_utils::{MockCompletionModel, MockStreamEvent};
use rig_core::tool::{DynamicTool, ToolExecutionError, ToolOutput};
use rig_core::wasm_compat::WasmBoxedFuture;
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::{kinds, post, run_input, spawn, sse_events};

/// Bounds each request in these tests, so a hung server fails the test
/// instead of hanging `cargo test`.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);

#[tokio::test]
async fn a_body_over_the_limit_is_413() -> anyhow::Result<()> {
    let agent = AgentBuilder::new(MockCompletionModel::from_stream_turns(Vec::<
        Vec<MockStreamEvent>,
    >::new()))
    .name("Helper")
    .build();
    let url = spawn(AgUiServer::new(agent).max_request_bytes(64)).await?;
    let big = "x".repeat(500);
    let body = run_input("run-1", json!([{"role": "user", "content": big}]));
    let response = post(&url, &body, None).await?;
    ensure!(response.status() == 413, "got {}", response.status());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_over_the_concurrency_limit_is_503_with_retry_after() -> anyhow::Result<()> {
    // The factory is called once at construction with no tools, then once per
    // run. The run's factory call happens inside its stream, after the run
    // took its slot. The per-run call tells the test the slot is held, then
    // blocks until the test releases it. Dropping the sender also releases
    // it, so a failing test cannot leave the server blocked.
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let held = Arc::new(Notify::new());
    let held_signal = Arc::clone(&held);
    let (release, released) = mpsc::channel::<()>();
    // The receiver is Send but not Sync, and the factory must be Sync. The
    // mutex makes it shareable; only the one per-run call ever locks it.
    let released = Mutex::new(released);
    let model = MockCompletionModel::from_stream_turns([vec![
        MockStreamEvent::text("hi"),
        MockStreamEvent::final_response_with_default_usage(),
    ]]);
    let server = AgUiServer::from_factory(move |_tools| -> Agent {
        if counter.fetch_add(1, Ordering::SeqCst) > 0 {
            held_signal.notify_one();
            // Blocking a runtime worker here could starve the second request on
            // a two-worker runtime; block_in_place lets the runtime move the
            // worker's other tasks to another thread while this one waits.
            // block_in_place panics on a current-thread runtime, which is why
            // this test uses the multi_thread flavor above.
            tokio::task::block_in_place(|| {
                let released = released.lock().unwrap_or_else(PoisonError::into_inner);
                let _ = released.recv();
            });
        }
        AgentBuilder::new(model.clone()).name("Helper").build()
    })
    .max_concurrent_runs(1);
    let url = spawn(server).await?;

    let body = run_input("run-1", json!([{"role": "user", "content": "hi"}]));
    // The first run is sent in the background. It holds the only slot until
    // the test releases it, so the second run must find the limit reached.
    // The response is returned to the test, not dropped in the task. Dropping
    // it closes the connection, and the server then cancels the run before
    // its stream is polled, so the factory never signals and the test hangs.
    let first_url = url.clone();
    let first = tokio::spawn(async move { post(&first_url, &body, None).await });
    tokio::time::timeout(Duration::from_secs(30), held.notified())
        .await
        .context("the first run never reached the factory")?;

    let second = tokio::time::timeout(
        RESPONSE_TIMEOUT,
        post(
            &url,
            &run_input("run-2", json!([{"role": "user", "content": "hi"}])),
            None,
        ),
    )
    .await
    .context("the second run got no response")??;
    ensure!(second.status() == 503, "got {}", second.status());
    ensure!(second.headers()["retry-after"] == "1", "Retry-After: 1");

    drop(release);
    let first = tokio::time::timeout(RESPONSE_TIMEOUT, first)
        .await
        .context("the first run got no response")???;
    ensure!(first.status() == 200, "the first run was served");
    Ok(())
}

/// A backend tool that takes longer than the run is allowed.
fn slow(_arguments: Value) -> WasmBoxedFuture<'static, Result<ToolOutput, ToolExecutionError>> {
    Box::pin(async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        Ok(ToolOutput::text("late"))
    })
}

#[tokio::test]
async fn a_run_past_its_time_limit_finishes_as_cancelled() -> anyhow::Result<()> {
    let model = MockCompletionModel::from_stream_turns([vec![
        MockStreamEvent::text("Looking."),
        MockStreamEvent::tool_call("c1", "slow", json!({})),
        MockStreamEvent::final_response_with_default_usage(),
    ]]);
    let tool = DynamicTool::new(
        ToolName::new("slow").expect("a name"),
        "Takes too long",
        json!({"type": "object"}),
        slow,
    );
    let agent = AgentBuilder::new(model)
        .name("Helper")
        .dynamic_tool(tool)
        .default_max_turns(4)
        .build();
    let url = spawn(AgUiServer::new(agent).max_run_duration(Duration::from_millis(300))).await?;

    let body = run_input("run-1", json!([{"role": "user", "content": "go"}]));
    let response = post(&url, &body, None).await?;
    ensure!(response.status() == 200, "the run started");
    let events = sse_events(&response.text().await?)?;
    let last = events.last().expect("a terminal event");
    ensure!(last["type"] == "RUN_FINISHED", "{events:?}");
    ensure!(
        last["outcome"] == json!({"type": "cancelled"}),
        "{events:?}"
    );
    ensure!(
        kinds(&events).contains(&"TEXT_MESSAGE_END"),
        "the open text message is closed: {events:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_client_that_disconnects_releases_its_slot() -> anyhow::Result<()> {
    // Run 1 waits on a slow backend tool and then its client goes away. Run 2
    // must get a slot once the server notices, within the keep-alive interval.
    let model = MockCompletionModel::from_stream_turns([
        vec![
            MockStreamEvent::tool_call("c1", "slow", json!({})),
            MockStreamEvent::final_response_with_default_usage(),
        ],
        vec![
            MockStreamEvent::text("ok"),
            MockStreamEvent::final_response_with_default_usage(),
        ],
    ]);
    let tool = DynamicTool::new(
        ToolName::new("slow").expect("a name"),
        "Takes a long time",
        json!({"type": "object"}),
        slow,
    );
    let agent = AgentBuilder::new(model)
        .name("Helper")
        .dynamic_tool(tool)
        .default_max_turns(4)
        .build();
    let url = spawn(AgUiServer::new(agent).max_concurrent_runs(1)).await?;

    let client = reqwest::Client::new();
    let body = run_input("run-1", json!([{"role": "user", "content": "go"}]));
    let first = client.post(format!("{url}/")).json(&body).send().await?;
    ensure!(first.status() == 200, "the first run starts");
    drop(first);
    drop(client);

    let mut served = false;
    for _ in 0..40 {
        let second = tokio::time::timeout(
            RESPONSE_TIMEOUT,
            post(
                &url,
                &run_input("run-2", json!([{"role": "user", "content": "hi"}])),
                None,
            ),
        )
        .await
        .context("a run after the disconnect got no response")??;
        if second.status() == 200 {
            served = true;
            break;
        }
        ensure!(
            second.status() == 503,
            "only a full server answers 503, got {}",
            second.status()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    ensure!(served, "the slot of the disconnected run was not released");
    Ok(())
}
