//! Run a [Rig](https://github.com/0xPlaygrounds/rig) agent on AWS Bedrock
//! AgentCore Runtime.
//!
//! AgentCore runs an agent as an ARM64 container that serves its HTTP
//! protocol contract on port 8080: `POST /invocations` with a JSON body,
//! answered with JSON or server-sent events, `GET /ping`, and the WebSocket
//! `/ws`, where each text message is one JSON prompt. Each runtime
//! session (the `X-Amzn-Bedrock-AgentCore-Runtime-Session-Id` header) is one
//! conversation. [`AgentCoreApp`] serves that contract for a Rig agent:
//!
//! - the session's conversation is kept between invocations, in memory or in
//!   any [`rig_memory`] store (see [`AgentCoreApp::history_store`]);
//! - the reply streams as server-sent events when the caller asks for
//!   `text/event-stream`, and is one JSON object otherwise;
//! - each invocation runs in a span that continues the caller's trace and
//!   carries the session as `session.id` (through [`rig_otel`]), which is what
//!   AgentCore Observability and Evaluations group a session's traces by;
//! - `/ping` answers `HealthyBusy` while an invocation or background work from
//!   [`AgentCoreApp::spawn_task`] is open, so AgentCore Runtime keeps the
//!   session running until that work ends.
//!
//! - prompts and replies go on the spans only with
//!   [`AgentCoreApp::record_content`] (off by default, as in Rig). AgentCore
//!   Evaluations needs them to judge a session. The app's setting overrides
//!   the agent's own `record_content_telemetry`; with
//!   [`AgentCoreApp::record_content_from_agent`] the agent's setting applies
//!   instead when the app's is unset.
//!
//! ```no_run
//! async fn run(agent: rig_agent::Agent) -> Result<(), rig_agentcore::ServeError> {
//!     rig_agentcore::AgentCoreApp::new(agent)
//!         .record_content(true)
//!         .serve()
//!         .await
//! }
//! ```

#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(
    test,
    allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unwrap_used,
        clippy::unreachable
    )
)]

mod app;
mod busy;
mod events;
mod history;
mod invoke;
mod run;
mod serve;
mod ws;

pub use app::{
    AgentCoreApp, DEFAULT_EVENT_BUFFER, DEFAULT_HISTORY_TOKENS, DEFAULT_MAX_REQUEST_BYTES,
    DEFAULT_MAX_SESSIONS, DEFAULT_SEND_TIMEOUT, SESSION_HEADER,
};
pub use busy::BusyGuard;
/// The session stores and history windows conversations are kept with.
pub use rig_memory;
pub use serve::{DEFAULT_PORT, ServeError};

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
mod readme_doctests {}
