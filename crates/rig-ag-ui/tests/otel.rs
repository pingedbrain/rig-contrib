//! With the `otel` feature, a run continues the caller's W3C trace, and its
//! session is the AG-UI thread id. This is its own test binary: the tracing
//! callsites of the other tests would otherwise hide the run span.
#![cfg(feature = "otel")]
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use anyhow::{Context as _, ensure};
use opentelemetry_sdk::metrics::InMemoryMetricExporter;
use opentelemetry_sdk::trace::{InMemorySpanExporter, SpanData};
use rig_ag_ui::AgUiServer;
use rig_agent::AgentBuilder;
use rig_core::test_utils::{MockCompletionModel, MockStreamEvent};
use rig_otel::{SESSION_ID, Telemetry};
use serde_json::json;

/// Serves `server` on a free loopback port and returns its base URL.
async fn spawn(server: AgUiServer) -> anyhow::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let app = server.into_router();
    tokio::spawn(async move { rig_ag_ui::axum::serve(listener, app).await });
    Ok(url)
}

/// A `RunAgentInput` with one user message.
fn run_input(run: &str, messages: serde_json::Value) -> serde_json::Value {
    json!({"threadId": "thread-1", "runId": run, "messages": messages})
}

/// The trace the caller starts, in W3C `traceparent` form.
const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

/// Telemetry exported to memory, for the current thread.
struct Capture {
    telemetry: Telemetry,
    spans: InMemorySpanExporter,
    _guard: tracing::subscriber::DefaultGuard,
}

impl Capture {
    fn start() -> anyhow::Result<Self> {
        let spans = InMemorySpanExporter::default();
        let (telemetry, subscriber) = Telemetry::builder()
            .span_exporter(spans.clone())
            .metric_exporter(InMemoryMetricExporter::default())
            .logs(false)
            .build()?;
        Ok(Self {
            telemetry,
            spans,
            _guard: tracing::subscriber::set_default(subscriber),
        })
    }

    /// The finished spans, once the caller has read the whole response. The
    /// run's span drops when the run's stream finishes, which happens before
    /// the body reports end-of-stream to the client. So after a full read the
    /// span has ended, and a single flush exports it; no polling is needed.
    fn spans_after_response(&self, name: &str) -> anyhow::Result<Vec<SpanData>> {
        self.telemetry.force_flush()?;
        let spans = self.spans.get_finished_spans()?;
        if spans.iter().any(|span| span.name == name) {
            return Ok(spans);
        }
        let finished: Vec<_> = spans.iter().map(|span| span.name.to_string()).collect();
        anyhow::bail!("no `{name}` span ended; finished: {finished:?}")
    }
}

fn session(span: &SpanData) -> Option<String> {
    span.attributes
        .iter()
        .find(|kv| kv.key.as_str() == SESSION_ID)
        .map(|kv| kv.value.as_str().into_owned())
}

#[tokio::test(flavor = "current_thread")]
async fn a_run_continues_the_callers_trace_in_the_thread_session() -> anyhow::Result<()> {
    let capture = Capture::start()?;
    let model = MockCompletionModel::from_stream_turns([vec![
        MockStreamEvent::text("pong"),
        MockStreamEvent::final_response_with_default_usage(),
    ]]);
    let agent = AgentBuilder::new(model).name("Echo").build();
    let url = spawn(AgUiServer::new(agent)).await?;

    let mut body = run_input("run-otel", json!([{"role": "user", "content": "ping"}]));
    body["threadId"] = json!("thread-otel");
    let mut request = reqwest::Client::new().post(format!("{url}/")).json(&body);
    request = request.header("traceparent", TRACEPARENT);
    let response = request.send().await?;
    ensure!(response.status() == 200, "status {}", response.status());
    response.text().await?;

    let spans = capture.spans_after_response("ag_ui.run")?;
    let run = spans
        .iter()
        .find(|span| span.name == "ag_ui.run")
        .context("no ag_ui.run span")?;
    ensure!(
        run.span_context.trace_id().to_string() == TRACE,
        "the run continues the caller's trace: {}",
        run.span_context.trace_id()
    );
    ensure!(
        session(run).as_deref() == Some("thread-otel"),
        "the session is the thread: {:?}",
        run.attributes
    );
    Ok(())
}
