//! Serving: the route table, the port, and shutdown.

use std::net::SocketAddr;

use axum::Json;
use axum::extract::{DefaultBodyLimit, State};
use axum::routing::{get, post};
use serde_json::json;

use crate::app::AgentCoreApp;
use crate::{invoke, ws};

/// The port AgentCore Runtime sends the HTTP protocol to.
pub const DEFAULT_PORT: u16 = 8080;

/// Why the app stopped serving.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ServeError {
    /// The port could not be bound.
    #[error("could not listen on {address}: {source}")]
    Bind {
        /// The address.
        address: SocketAddr,
        /// The error.
        #[source]
        source: std::io::Error,
    },
    /// Serving failed.
    #[error("serving failed: {0}")]
    Serve(#[source] std::io::Error),
}

impl AgentCoreApp {
    /// The contract's routes, `/invocations`, `/ping` and the WebSocket `/ws`,
    /// as an Axum router.
    pub fn router(self) -> axum::Router {
        let limit = self.inner.max_request_bytes;
        axum::Router::new()
            .route(
                "/invocations",
                post(invoke::invoke).layer(DefaultBodyLimit::max(limit)),
            )
            .route("/ping", get(ping))
            .route("/ws", get(ws::socket))
            .with_state(self)
    }

    /// Serve on `0.0.0.0` at `PORT` (default 8080, what AgentCore sends to)
    /// until the process gets Ctrl-C or SIGTERM. A `PORT` that is set but is
    /// not a port number logs a warning and serves on the default.
    pub async fn serve(self) -> Result<(), ServeError> {
        let listener = listen(port_from_env(std::env::var("PORT"))).await?;
        axum::serve(listener, self.router())
            .with_graceful_shutdown(shutdown())
            .await
            .map_err(ServeError::Serve)
    }
}

/// `Healthy`, or `HealthyBusy` while work is open, with the Unix time (in
/// seconds) the status last changed. The time moves only on a change, as
/// AgentCore's contract asks: a time that advanced on every ping would keep the
/// idle timeout from firing.
async fn ping(State(app): State<AgentCoreApp>) -> Json<serde_json::Value> {
    let (busy, since) = app.inner.busy.status();
    let status = if busy { "HealthyBusy" } else { "Healthy" };
    Json(json!({"status": status, "time_of_last_update": since}))
}

/// Resolves when the process is asked to stop.
async fn shutdown() {
    let interrupt = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = interrupt => {}
        () = terminate => {}
    }
}

/// The port `PORT` names, or [`DEFAULT_PORT`] when it is not set. A value
/// that is not a port number warns and also gets [`DEFAULT_PORT`].
fn port_from_env(value: Result<String, std::env::VarError>) -> u16 {
    let value = match value {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => return DEFAULT_PORT,
        Err(std::env::VarError::NotUnicode(value)) => value.to_string_lossy().into_owned(),
    };
    value.parse().unwrap_or_else(|_| {
        tracing::warn!(
            port = %value,
            "PORT is not a port number from 0 to 65535; serving on {DEFAULT_PORT} instead"
        );
        DEFAULT_PORT
    })
}

/// Listen on every interface at `port`.
async fn listen(port: u16) -> Result<tokio::net::TcpListener, ServeError> {
    let address = SocketAddr::from(([0, 0, 0, 0], port));
    tokio::net::TcpListener::bind(address)
        .await
        .map_err(|source| ServeError::Bind { address, source })
}

#[cfg(test)]
mod tests {
    use std::env::VarError;

    use super::*;

    #[test]
    fn the_port_comes_from_env_or_the_default() {
        assert_eq!(port_from_env(Ok("3200".into())), 3200);
        assert_eq!(port_from_env(Err(VarError::NotPresent)), DEFAULT_PORT);
    }

    #[test]
    fn a_bad_port_falls_back_to_the_default() {
        for bad in ["", "abc", "70000", "-1", " 8080"] {
            assert_eq!(port_from_env(Ok(bad.into())), DEFAULT_PORT, "{bad:?}");
        }
    }

    #[tokio::test]
    async fn a_busy_port_is_an_error_that_names_the_address() {
        let held = listen(0).await.unwrap();
        let port = held.local_addr().unwrap().port();
        let message = listen(port)
            .await
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            message.starts_with(&format!("could not listen on 0.0.0.0:{port}: ")),
            "{message}"
        );
    }
}
