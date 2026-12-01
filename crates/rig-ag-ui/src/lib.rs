//! Rig agents over the AG-UI protocol, version 1.0: serve a Rig
//! [`Agent`](rig_agent::Agent) to CopilotKit and other AG-UI clients with
//! [`AgUiServer`].
//!
//! The server takes one `POST` per run. The client sends its whole
//! conversation, and the run streams back as server-sent events: text,
//! tool calls and results, reasoning when enabled, and a terminal
//! `RUN_FINISHED` or `RUN_ERROR`. Events follow the ordering rules of the
//! protocol, which the official TypeScript client checks in CI.
//!
//! Frontend tools (tools the browser runs) work with
//! [`AgUiServer::from_factory`]: the run ends with the calls pending, and
//! the client's next run carries their results. Plain
//! [`AgUiServer::new`] serves one fixed agent and ignores the client's tools.
//!
//! ```no_run
//! use rig_ag_ui::AgUiServer;
//! use rig_agent::AgentBuilder;
//! use rig_core::providers::openai::{self, OpenAI};
//!
//! async fn serve() -> Result<(), Box<dyn std::error::Error>> {
//!     let model = OpenAI::from_env()?.completion(openai::GPT_5_4_MINI);
//!     let agent = AgentBuilder::new(model).name("helper").build();
//!     let app = AgUiServer::new(agent).into_router();
//!     let listener = tokio::net::TcpListener::bind("localhost:3000").await?;
//!     rig_ag_ui::axum::serve(listener, app).await?;
//!     Ok(())
//! }
//! ```
//!
//! `examples/ag_ui_serve.rs` runs this with a model from the environment, and
//! `examples/ag_ui_echo_server.rs` runs a keyless agent for tests.
//!
//! Browser clients call the server from another origin, so they need CORS.
//! The crate adds none: layer a `tower_http::cors::CorsLayer` on the router.
//! Clients on the server side (CopilotKit's runtime, for one) need none.
//!
//! Chat history lives with the client, as the protocol says: each run carries
//! the whole conversation, so the server keeps no history. An agent built with
//! `AgentBuilder::memory` does not load or save that store for these runs.

#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(
    test,
    allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unwrap_used,
        clippy::unreachable,
        clippy::indexing_slicing
    )
)]

// The server stack (axum, tokio) runs on native targets only.
#[cfg(target_family = "wasm")]
compile_error!(
    "rig-ag-ui is native-only: it serves agents over HTTP with axum. \
     Build it for a native target."
);

#[cfg(not(target_family = "wasm"))]
mod input;
#[cfg(all(feature = "otel", not(target_family = "wasm")))]
mod otel;
#[cfg(not(target_family = "wasm"))]
mod run;
#[cfg(not(target_family = "wasm"))]
mod server;
#[cfg(not(target_family = "wasm"))]
mod wire;

#[cfg(not(target_family = "wasm"))]
pub use server::{
    AgUiServer, DEFAULT_MAX_CONCURRENT_RUNS, DEFAULT_MAX_REQUEST_BYTES, DEFAULT_MAX_RUN_DURATION,
};

/// The Axum version the router is built with, for `axum::serve`.
#[cfg(not(target_family = "wasm"))]
pub use axum;
/// The tool type a factory receives the frontend tools as.
#[cfg(not(target_family = "wasm"))]
pub use rig_core::tool::DynamicTool;

/// The AG-UI version this crate speaks, declared on `RUN_STARTED`.
pub const PROTOCOL_VERSION: &str = "1.0";

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
mod readme_doctests {}
