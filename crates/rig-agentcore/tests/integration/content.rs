//! Content recording on the spans. An unset app passes `false` to the agent, as
//! in 0.47.x. `record_content_from_agent` lets the agent's own setting apply, and
//! the invocation span follows the app's `record_content` only.

use futures::{SinkExt, StreamExt};
use opentelemetry_sdk::metrics::InMemoryMetricExporterBuilder;
use opentelemetry_sdk::trace::{InMemorySpanExporter, SpanData};
use rig_agent::AgentBuilder;
use rig_agentcore::AgentCoreApp;
use rig_agentcore::SESSION_HEADER;
use rig_core::test_utils::{MockCompletionModel, MockStreamEvent};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

use super::contract::serve;

const PROMPT: &str = "the secret phrase is lavender";

#[derive(Clone, Copy, Debug)]
enum Transport {
    Whole,
    Stream,
    WebSocket,
}

const ALL: [Transport; 3] = [Transport::Whole, Transport::Stream, Transport::WebSocket];

/// Serve an agent whose own setting is `agent_content` (None: unset) behind an
/// app with `app_content` (None: unset), with `from_agent` opting the unset app
/// into the agent's setting. Invoke it once over `transport` and return the spans.
async fn invoke(
    agent_content: Option<bool>,
    app_content: Option<bool>,
    from_agent: bool,
    transport: Transport,
) -> Vec<SpanData> {
    let spans = InMemorySpanExporter::default();
    let (telemetry, subscriber) = rig_otel::Telemetry::builder()
        .span_exporter(spans.clone())
        .metric_exporter(InMemoryMetricExporterBuilder::new().build())
        .logs(false)
        .build()
        .unwrap();
    crate::pin_global_default();
    let guard = tracing::subscriber::set_default(subscriber);

    let model = match transport {
        Transport::Whole => MockCompletionModel::text("ok"),
        Transport::Stream | Transport::WebSocket => MockCompletionModel::from_stream_turns([vec![
            MockStreamEvent::text("ok"),
            MockStreamEvent::final_response_with_default_usage(),
        ]]),
    };
    let mut builder = AgentBuilder::new(model).name("helper");
    if let Some(record) = agent_content {
        builder = builder.record_content_telemetry(record);
    }
    let mut app = AgentCoreApp::new(builder.build());
    if from_agent {
        app = app.record_content_from_agent();
    }
    if let Some(record) = app_content {
        app = app.record_content(record);
    }
    let url = serve(app).await;

    let reply = match transport {
        Transport::Whole | Transport::Stream => {
            let accept = match transport {
                Transport::Stream => "text/event-stream",
                _ => "application/json",
            };
            reqwest::Client::new()
                .post(format!("{url}/invocations"))
                .header("accept", accept)
                .header(SESSION_HEADER, "content-session")
                .json(&json!({"prompt": PROMPT}))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap()
        }
        Transport::WebSocket => {
            let address = url.trim_start_matches("http://");
            let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://{address}/ws"))
                .await
                .unwrap();
            let prompt = json!({"prompt": PROMPT}).to_string();
            socket.send(Message::Text(prompt.into())).await.unwrap();
            let mut frames = String::new();
            while let Some(Ok(Message::Text(text))) = socket.next().await {
                let frame: Value = serde_json::from_str(text.as_str()).unwrap();
                frames.push_str(text.as_str());
                if frame.get("message_type") != Some(&json!("agent_text")) {
                    break;
                }
            }
            frames
        }
    };
    assert!(reply.contains("ok"), "{transport:?}: {reply}");

    drop(guard);
    telemetry.force_flush().unwrap();
    spans.get_finished_spans().unwrap()
}

/// The attribute `key` of `span`, as text.
fn attribute(span: &SpanData, key: &str) -> Option<String> {
    span.attributes
        .iter()
        .find(|kv| kv.key.as_str() == key)
        .map(|kv| kv.value.to_string())
}

/// Whether any span carries `text` in an attribute: the prompt, when content
/// is recorded.
fn carries(spans: &[SpanData], text: &str) -> bool {
    spans.iter().any(|span| {
        span.attributes
            .iter()
            .any(|kv| kv.value.to_string().contains(text))
    })
}

fn invocation(spans: &[SpanData]) -> &SpanData {
    spans
        .iter()
        .find(|span| span.name.starts_with("invoke_agent"))
        .expect("invocation span")
}

#[tokio::test(flavor = "current_thread")]
async fn unset_app_gives_no_content_even_with_the_agent_on() {
    for transport in ALL {
        let spans = invoke(Some(true), None, false, transport).await;
        assert!(!carries(&spans, PROMPT), "{transport:?}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn opt_in_with_the_agent_on_records_content() {
    for transport in ALL {
        let spans = invoke(Some(true), None, true, transport).await;
        assert!(carries(&spans, PROMPT), "{transport:?}");
        // The invocation span has no agent setting to follow, so it stays off.
        assert_eq!(
            attribute(invocation(&spans), "gen_ai.task.input"),
            None,
            "{transport:?}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn opt_in_with_the_agent_off_records_nothing() {
    for transport in ALL {
        let spans = invoke(Some(false), None, true, transport).await;
        assert!(!carries(&spans, PROMPT), "{transport:?}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_app_setting_false_overrides_the_agent() {
    for transport in ALL {
        let spans = invoke(Some(true), Some(false), true, transport).await;
        assert!(!carries(&spans, PROMPT), "{transport:?}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_app_setting_true_records_content_with_the_agent_off() {
    for transport in ALL {
        let spans = invoke(Some(false), Some(true), false, transport).await;
        let span = invocation(&spans);
        assert_eq!(
            attribute(span, "gen_ai.task.input").as_deref(),
            Some(PROMPT),
            "{transport:?}"
        );
        assert_eq!(
            attribute(span, "gen_ai.task.output").as_deref(),
            Some("ok"),
            "{transport:?}"
        );
        assert!(carries(&spans, PROMPT), "{transport:?}");
    }
}
