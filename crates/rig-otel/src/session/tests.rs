use http::{HeaderMap, HeaderValue};
use opentelemetry::baggage::BaggageExt;
use opentelemetry::trace::{TraceContextExt, TracerProvider as _};
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::layer::SubscriberExt;

use super::{AGENTCORE_SESSION_HEADER, SESSION_ID, continue_trace};

const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";

/// Runs the helper on a span under a subscriber with a tracer layer, and
/// returns the trace id the span continues and the session it carries.
fn continued(headers: &HeaderMap, fallback: &str) -> (String, Option<String>) {
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(InMemorySpanExporter::default())
        .build();
    let subscriber = tracing_subscriber::registry()
        .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("rig-otel-test")));
    tracing::subscriber::with_default(subscriber, || {
        let span = tracing::info_span!("continued");
        continue_trace(&span, headers, fallback).expect("a tracer layer is installed");
        let cx = span.context();
        let trace = cx.span().span_context().trace_id().to_string();
        let session = cx.baggage().get(SESSION_ID).map(ToString::to_string);
        (trace, session)
    })
}

#[test]
fn a_valid_traceparent_is_continued() {
    let mut headers = HeaderMap::new();
    headers.insert("traceparent", HeaderValue::from_static(TRACEPARENT));
    let (trace, session) = continued(&headers, "conversation-1");
    assert_eq!(trace, TRACE);
    assert_eq!(session.as_deref(), Some("conversation-1"));
}

#[test]
fn the_agentcore_session_header_is_the_session() {
    let mut headers = HeaderMap::new();
    headers.insert(
        AGENTCORE_SESSION_HEADER,
        HeaderValue::from_static("agentcore-1"),
    );
    let (_, session) = continued(&headers, "conversation-1");
    assert_eq!(session.as_deref(), Some("agentcore-1"));
}

#[test]
fn the_fallback_session_is_used_when_the_header_is_missing_or_empty() {
    let (_, session) = continued(&HeaderMap::new(), "conversation-1");
    assert_eq!(session.as_deref(), Some("conversation-1"));

    let mut headers = HeaderMap::new();
    headers.insert(AGENTCORE_SESSION_HEADER, HeaderValue::from_static(""));
    let (_, session) = continued(&headers, "conversation-1");
    assert_eq!(session.as_deref(), Some("conversation-1"));
}

#[test]
fn an_invalid_traceparent_is_ignored() {
    let mut headers = HeaderMap::new();
    headers.insert("traceparent", HeaderValue::from_static("not-a-traceparent"));
    let (trace, session) = continued(&headers, "conversation-1");
    assert_ne!(trace, TRACE);
    assert_eq!(session.as_deref(), Some("conversation-1"));
}

#[test]
fn an_agentcore_header_that_is_not_text_is_ignored() {
    let mut headers = HeaderMap::new();
    headers.insert(
        AGENTCORE_SESSION_HEADER,
        HeaderValue::from_bytes(b"\xff\xfe").expect("opaque bytes are a valid value"),
    );
    let (_, session) = continued(&headers, "conversation-1");
    assert_eq!(session.as_deref(), Some("conversation-1"));
}
