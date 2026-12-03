//! Sessions: one `session.id` on every span of a conversation.

use opentelemetry::baggage::BaggageExt;
use opentelemetry::trace::Span as _;
use opentelemetry::{Context, KeyValue};
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{Span, SpanData, SpanProcessor};
use tracing_opentelemetry::{OpenTelemetrySpanExt, SetParentError};

use crate::extract;

/// The attribute, and baggage entry, a session id travels as.
pub const SESSION_ID: &str = "session.id";

/// The HTTP header AWS Bedrock AgentCore Runtime passes its session id in.
pub const AGENTCORE_SESSION_HEADER: &str = "x-amzn-bedrock-agentcore-runtime-session-id";

/// Make `span` (before anything runs in it) the start of session `id` in
/// this process: it and every span under it get the `session.id` attribute,
/// and calls made under it carry the session to other processes, in the
/// `baggage` header [`inject`](crate::inject) writes.
///
/// `parent` is what the span continues: the context [`extract`](crate::extract)
/// read from an incoming request, or `None` to start a new trace.
pub fn set_session(
    span: &tracing::Span,
    id: impl Into<String>,
    parent: Option<Context>,
) -> Result<(), SetParentError> {
    let parent = parent.unwrap_or_default();
    // Keep the baggage the caller sent; only the session is this process's.
    let mut entries: Vec<KeyValue> = parent
        .baggage()
        .iter()
        .filter(|(key, _)| key.as_str() != SESSION_ID)
        .map(|(key, (value, _))| KeyValue::new(key.clone(), value.clone()))
        .collect();
    entries.push(KeyValue::new(SESSION_ID, id.into()));
    let cx = parent.with_baggage(entries);
    span.set_parent(cx)
}

/// Make `span` (before anything runs in it) continue the trace the caller
/// sent in `headers`, in the session AgentCore names in
/// [`AGENTCORE_SESSION_HEADER`]. When that header is missing, empty or not
/// ASCII text, the session is `fallback_session`. A missing or invalid
/// `traceparent` starts a new trace; the session is set either way.
///
/// Returns an error, and changes nothing, when no OpenTelemetry layer is
/// installed.
///
/// ```no_run
/// # fn handle(headers: &http::HeaderMap) {
/// // The span is the one the request handler runs in; it continues the caller's trace.
/// let span = tracing::info_span!("handle");
/// let _ = rig_otel::continue_trace(&span, headers, "conversation-1");
/// # }
/// ```
pub fn continue_trace(
    span: &tracing::Span,
    headers: &http::HeaderMap,
    fallback_session: &str,
) -> Result<(), SetParentError> {
    let session = headers
        .get(AGENTCORE_SESSION_HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|id| !id.is_empty())
        .unwrap_or(fallback_session);
    set_session(span, session, Some(extract(headers)))
}

/// The outer span of one agent run, named and tagged the way GenAI backends
/// read an agent run: `invoke_agent <name>`, with `gen_ai.operation.name`
/// `invoke_agent` and `gen_ai.agent.name`.
///
/// Use it where a `conversation` span would go, and pass it to
/// [`set_session`]. Rig adopts an enabled outer span as the run's span, and
/// creates no `invoke_agent` span of its own, so any other outer span leaves
/// the run without one. Rig records the run's prompt, answer and usage only
/// on a span it creates, so they are not on this one.
pub fn agent_span(name: &str) -> tracing::Span {
    tracing::info_span!(
        "invoke_agent",
        otel.name = %format!("invoke_agent {name}"),
        gen_ai.operation.name = "invoke_agent",
        gen_ai.agent.name = name,
    )
}

/// Copies the session in a span's context into its attributes, as each span
/// starts.
#[derive(Debug)]
pub(crate) struct SessionSpanProcessor;

impl SpanProcessor for SessionSpanProcessor {
    fn on_start(&self, span: &mut Span, cx: &Context) {
        if let Some(id) = cx.baggage().get(SESSION_ID) {
            span.set_attribute(KeyValue::new(SESSION_ID, id.clone()));
        }
    }

    fn on_end(&self, _span: SpanData) {}

    fn force_flush(&self) -> OTelSdkResult {
        Ok(())
    }

    fn shutdown_with_timeout(&self, _timeout: std::time::Duration) -> OTelSdkResult {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
