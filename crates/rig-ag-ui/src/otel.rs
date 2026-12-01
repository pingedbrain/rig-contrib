//! Trace context for a run (feature `otel`): the run's span continues the
//! caller's W3C trace, and its session is the AgentCore session header if
//! present, else the AG-UI thread id.

use axum::http::{HeaderMap, HeaderName, HeaderValue};

/// The header AWS Bedrock AgentCore Runtime passes its session id in.
const AGENTCORE_SESSION: &str = "x-amzn-bedrock-agentcore-runtime-session-id";

/// Make `span` (before it is entered) continue the caller's trace.
pub(crate) fn continue_trace(span: &tracing::Span, headers: &HeaderMap, thread_id: &str) {
    let mut copied = HeaderMap::new();
    for (name, value) in headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::try_from(name.as_str()),
            HeaderValue::from_bytes(value.as_bytes()),
        ) {
            copied.append(name, value);
        }
    }
    let session = headers
        .get(AGENTCORE_SESSION)
        .and_then(|value| value.to_str().ok())
        .filter(|id| !id.is_empty())
        .unwrap_or(thread_id);
    if let Err(error) = rig_otel::set_session(span, session, Some(rig_otel::extract(&copied))) {
        // No OpenTelemetry layer installed: nothing to continue.
        tracing::debug!(%error, "the run does not continue the caller's trace");
    }
}
