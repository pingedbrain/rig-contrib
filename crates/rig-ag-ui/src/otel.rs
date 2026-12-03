//! Trace context for a run (feature `otel`): the run's span continues the
//! caller's W3C trace, and its session is the AgentCore session header if
//! present, else the AG-UI thread id.

use axum::http::HeaderMap;

/// Make `span` (before it is entered) continue the caller's trace.
pub(crate) fn continue_trace(span: &tracing::Span, headers: &HeaderMap, thread_id: &str) {
    if let Err(error) = rig_otel::continue_trace(span, headers, thread_id) {
        // No OpenTelemetry layer installed: nothing to continue.
        tracing::debug!(%error, "the run does not continue the caller's trace");
    }
}
