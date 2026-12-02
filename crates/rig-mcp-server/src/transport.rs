//! Serving an [`McpServer`] over stdio or Streamable HTTP.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use rmcp::ServiceExt;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};

use crate::McpServer;
use crate::server::{BuildError, Handler};

/// Where the Streamable HTTP endpoint is mounted by [`McpServer::into_router`].
pub const MCP_PATH: &str = "/mcp";

/// The health route [`McpServer::ping_route`] serves.
const PING_PATH: &str = "/ping";

/// Why a server stopped serving.
pub type ServeError = Box<dyn std::error::Error + Send + Sync>;

/// The largest HTTP request body by default, in bytes: the limit the MCP SDK
/// already applied (4 MiB). A larger POST gets 413 Payload Too Large.
pub const DEFAULT_MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;

impl McpServer {
    /// Refuse HTTP request bodies over `bytes` with 413 Payload Too Large,
    /// before they are parsed. Defaults to [`DEFAULT_MAX_REQUEST_BYTES`].
    /// HTTP only: over stdio there is no request body to limit.
    #[must_use]
    pub fn max_request_bytes(mut self, bytes: usize) -> Self {
        self.max_request_bytes = bytes;
        self
    }

    /// Require `Authorization: Bearer <token>` on the HTTP endpoint; calls
    /// without it get HTTP 401. (Over stdio the client launched the server
    /// itself, so there is nothing to check.)
    #[must_use]
    pub fn bearer_token(mut self, token: impl Into<String>) -> Self {
        self.bearer = Some(token.into());
        self
    }

    /// Host names the HTTP endpoint answers to. Defaults to `localhost`,
    /// `127.0.0.1` and `::1` only, which protects a local server from DNS
    /// rebinding; set the public host name when deploying behind one.
    #[must_use]
    pub fn allowed_hosts(mut self, hosts: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.allowed_hosts = Some(hosts.into_iter().map(Into::into).collect());
        self
    }

    /// Serve over stdin and stdout until the client disconnects: what a
    /// local MCP client (Claude Code, Cursor, Zed) expects of a server it
    /// launches. Stdout carries the protocol, so log to stderr only.
    ///
    /// # Errors
    ///
    /// A [`BuildError`] when two tools, resources or prompts clash, or the transport's error.
    pub async fn serve_stdio(self) -> Result<(), ServeError> {
        let running = Handler::new(self)?.serve(rmcp::transport::stdio()).await?;
        running.waiting().await?;
        Ok(())
    }

    /// Serve over any MCP transport (an in-memory duplex, a socket, a custom
    /// one) until the client disconnects.
    ///
    /// # Errors
    ///
    /// A [`BuildError`] when two tools, resources or prompts clash, or the transport's error.
    pub async fn serve<T, E, A>(self, transport: T) -> Result<(), ServeError>
    where
        T: rmcp::transport::IntoTransport<rmcp::RoleServer, E, A>,
        E: std::error::Error + Send + Sync + 'static,
    {
        let running = Handler::new(self)?.serve(transport).await?;
        running.waiting().await?;
        Ok(())
    }

    /// The Streamable HTTP endpoint at [`MCP_PATH`], as an Axum router.
    ///
    /// # Errors
    ///
    /// [`BuildError::DuplicateTool`] when two tools share a name,
    /// [`BuildError::DuplicateResource`] when two resources share a URI, or
    /// [`BuildError::DuplicatePrompt`] when two prompts share a name.
    pub fn into_router(self) -> Result<axum::Router, BuildError> {
        let expected: Option<Arc<str>> = self.bearer.as_deref().map(Into::into);
        let mut config = StreamableHttpServerConfig::default()
            .with_max_request_body_bytes(self.max_request_bytes);
        if let Some(hosts) = self.allowed_hosts.clone() {
            config = config.with_allowed_hosts(hosts);
        }
        let ping = self.ping;
        let handler = Handler::new(self)?;
        let service = StreamableHttpService::new(
            move || Ok(handler.clone()),
            Arc::new(LocalSessionManager::default()),
            config,
        );
        let router = axum::Router::new()
            .nest_service(MCP_PATH, service)
            .layer(axum::middleware::from_fn_with_state(expected, guard));
        // Added after the layer, so the bearer guard does not cover it.
        Ok(if ping {
            router.route(PING_PATH, get(ping_handler))
        } else {
            router
        })
    }
}

/// Answers `GET /ping` for AgentCore Runtime's health probe. See
/// [`McpServer::ping_route`].
async fn ping_handler() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({"status": "Healthy"}))
}

/// Answers 401 to a request without the expected `Authorization` header, or
/// passes every request when no token is set.
async fn guard(State(expected): State<Option<Arc<str>>>, request: Request, next: Next) -> Response {
    let given = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    match (expected.as_deref(), given) {
        (None, _) => next.run(request).await,
        (Some(token), Some(given)) if bearer_matches(given, token) => next.run(request).await,
        _ => (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
        )
            .into_response(),
    }
}

/// Whether `given` is `Bearer <token>`. The scheme is case-insensitive, and
/// any ASCII whitespace may separate it from the token. The token is compared
/// in constant time for equal lengths; the length is not hidden.
fn bearer_matches(given: &str, token: &str) -> bool {
    let Some((scheme, value)) = given.trim().split_once(|c: char| c.is_ascii_whitespace()) else {
        return false;
    };
    scheme.eq_ignore_ascii_case("bearer") && same(value.trim(), token)
}

/// Compares in time independent of where the strings differ.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0, |acc, (x, y)| acc | (x ^ y))
            == 0
}

#[cfg(test)]
mod tests {
    use super::bearer_matches;

    #[test]
    fn the_scheme_is_case_insensitive_and_the_token_exact() {
        assert!(bearer_matches("Bearer s3cret", "s3cret"));
        assert!(bearer_matches("bearer s3cret", "s3cret"));
        assert!(bearer_matches("BEARER  s3cret ", "s3cret"));
        assert!(bearer_matches("Bearer\ts3cret", "s3cret"));
        assert!(!bearer_matches("Bearer s3cret!", "s3cret"));
        assert!(!bearer_matches("Basic s3cret", "s3cret"));
        assert!(!bearer_matches("s3cret", "s3cret"));
    }
}
