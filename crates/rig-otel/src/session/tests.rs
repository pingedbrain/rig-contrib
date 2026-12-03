use std::collections::BTreeMap;

use http::{HeaderMap, HeaderValue};
use opentelemetry::baggage::BaggageExt;
use opentelemetry::trace::{TraceContextExt, TracerProvider as _};
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::layer::SubscriberExt;

use super::{AGENTCORE_SESSION_HEADER, SESSION_ID, continue_trace};

const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";

/// What the helper left on a span: its trace id, and its baggage.
struct Continued {
    trace: String,
    baggage: BTreeMap<String, String>,
}

impl Continued {
    fn session(&self) -> Option<&str> {
        self.baggage.get(SESSION_ID).map(String::as_str)
    }
}

/// Runs the helper on a span under a subscriber with a tracer layer.
fn continued(headers: &HeaderMap, fallback: &str) -> Continued {
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(InMemorySpanExporter::default())
        .build();
    let subscriber = tracing_subscriber::registry()
        .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("rig-otel-test")));
    tracing::subscriber::with_default(subscriber, || {
        let span = tracing::info_span!("continued");
        continue_trace(&span, headers, fallback).expect("a tracer layer is installed");
        let cx = span.context();
        Continued {
            trace: cx.span().span_context().trace_id().to_string(),
            baggage: cx
                .baggage()
                .iter()
                .map(|(key, (value, _))| (key.as_str().to_owned(), value.to_string()))
                .collect(),
        }
    })
}

#[test]
fn a_valid_traceparent_is_continued() {
    let mut headers = HeaderMap::new();
    headers.insert("traceparent", HeaderValue::from_static(TRACEPARENT));
    let continued = continued(&headers, "conversation-1");
    assert_eq!(continued.trace, TRACE);
    assert_eq!(continued.session(), Some("conversation-1"));
}

#[test]
fn the_agentcore_session_header_is_the_session() {
    let mut headers = HeaderMap::new();
    headers.insert(
        AGENTCORE_SESSION_HEADER,
        HeaderValue::from_static("agentcore-1"),
    );
    assert_eq!(
        continued(&headers, "conversation-1").session(),
        Some("agentcore-1")
    );
}

#[test]
fn the_fallback_session_is_used_when_the_header_is_missing_or_empty() {
    let continued_missing = continued(&HeaderMap::new(), "conversation-1");
    assert_eq!(continued_missing.session(), Some("conversation-1"));

    let mut headers = HeaderMap::new();
    headers.insert(AGENTCORE_SESSION_HEADER, HeaderValue::from_static(""));
    assert_eq!(
        continued(&headers, "conversation-1").session(),
        Some("conversation-1")
    );
}

#[test]
fn an_invalid_traceparent_is_ignored() {
    let mut headers = HeaderMap::new();
    headers.insert("traceparent", HeaderValue::from_static("not-a-traceparent"));
    let continued = continued(&headers, "conversation-1");
    // A new trace: a 32-digit hex id that is not the all-zero invalid id.
    assert_eq!(continued.trace.len(), 32);
    assert!(continued.trace.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_ne!(continued.trace, "0".repeat(32));
    assert_ne!(continued.trace, TRACE);
    assert_eq!(continued.session(), Some("conversation-1"));
}

#[test]
fn an_agentcore_header_that_is_not_text_is_ignored() {
    let mut headers = HeaderMap::new();
    headers.insert(
        AGENTCORE_SESSION_HEADER,
        HeaderValue::from_bytes(b"\xff\xfe").expect("opaque bytes are a valid value"),
    );
    assert_eq!(
        continued(&headers, "conversation-1").session(),
        Some("conversation-1")
    );
}

#[test]
fn the_callers_baggage_is_kept_next_to_the_session() {
    let mut headers = HeaderMap::new();
    headers.insert("traceparent", HeaderValue::from_static(TRACEPARENT));
    headers.insert("baggage", HeaderValue::from_static("tenant=acme"));
    let continued = continued(&headers, "conversation-1");
    assert_eq!(
        continued.baggage.get("tenant").map(String::as_str),
        Some("acme")
    );
    assert_eq!(continued.session(), Some("conversation-1"));
}
