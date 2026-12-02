//! `AgUiServer`: the builder, the POST route, and the guards in front of it.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Request, State};
use axum::http::uri::Authority;
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::sse::{KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use rig_agent::Agent;
use rig_core::tool::DynamicTool;
use tokio::sync::Semaphore;

use crate::input::{RunAgentInput, check_version, convert};
use crate::run::{Shared, run};

/// The largest request body served. Bigger bodies get HTTP 413.
pub const DEFAULT_MAX_REQUEST_BYTES: usize = 2 * 1024 * 1024;
/// Runs served at once. A run above this gets HTTP 503 before it starts.
pub const DEFAULT_MAX_CONCURRENT_RUNS: usize = 32;
/// The time a run may take. Past it, the run is stopped and finishes as cancelled.
pub const DEFAULT_MAX_RUN_DURATION: Duration = Duration::from_secs(600);

/// A comment line is sent this often while a run waits on a model or a tool.
/// A write to a closed connection then fails, which ends the run, so a client
/// that went away releases its concurrency slot within this time.
const KEEP_ALIVE: Duration = Duration::from_secs(5);

/// Builds the agent a run uses. Called once at construction (with no tools)
/// and then once per run with the client's frontend tools as proxies.
pub(crate) type Factory = Arc<dyn Fn(Vec<DynamicTool>) -> Agent + Send + Sync>;

/// Where a run's agent comes from.
pub(crate) enum Source {
    /// One agent, shared by every run. Frontend tools are ignored.
    Fixed(Agent),
    /// A factory, called per run. `backend` holds the names of the tools the
    /// factory gives every agent, so a frontend tool cannot shadow them.
    Factory {
        build: Factory,
        backend: HashSet<String>,
    },
}

/// Serves a Rig agent over AG-UI. Build it, then serve the router it returns.
///
/// ```no_run
/// use rig_ag_ui::AgUiServer;
/// use rig_agent::AgentBuilder;
/// use rig_core::test_utils::MockCompletionModel;
///
/// # async fn serve() -> Result<(), Box<dyn std::error::Error>> {
/// let agent = AgentBuilder::new(MockCompletionModel::text("hi")).name("helper").build();
/// let app = AgUiServer::new(agent).into_router();
/// let listener = tokio::net::TcpListener::bind("127.0.0.1:3000").await?;
/// rig_ag_ui::axum::serve(listener, app).await?;
/// # Ok(())
/// # }
/// ```
pub struct AgUiServer {
    source: Source,
    bearer: Option<String>,
    allowed_hosts: Option<Vec<String>>,
    max_request_bytes: usize,
    max_concurrent_runs: usize,
    max_run_duration: Duration,
    reasoning: bool,
}

impl AgUiServer {
    /// Serve `agent` over AG-UI. Every run uses this agent. The client's
    /// `tools` are ignored, with a debug log, because the agent cannot
    /// take tools per run. Use [`from_factory`](Self::from_factory) for
    /// frontend tools.
    #[must_use]
    pub fn new(agent: Agent) -> Self {
        Self::with_source(Source::Fixed(agent))
    }

    /// Serve the agent `factory` builds for each run. The factory gets the
    /// client's frontend tools as proxies (name, description and JSON schema;
    /// the body never runs) and must attach them to the agent, for example
    /// with `AgentBuilder::dynamic_tools`. The server denies their dispatch,
    /// so the run stops and the client answers the call in its next run.
    ///
    /// A client tool with the name of a tool the factory gives every agent is
    /// ignored with a warning.
    ///
    /// The factory runs once at construction, with an empty `Vec`, to learn
    /// those names. The agent it returns is dropped after that, so keep the
    /// factory cheap and free of side effects. A tool the factory adds only
    /// when the `Vec` is non-empty is not in that set. A client tool with its
    /// name is then not ignored, and it would sit beside the backend tool.
    ///
    /// The factory runs on the request path, once per run. It must not panic:
    /// a panic there ends the connection without an answer.
    ///
    /// ```no_run
    /// use rig_ag_ui::{AgUiServer, DynamicTool};
    /// use rig_agent::{Agent, AgentBuilder};
    /// use rig_core::test_utils::MockCompletionModel;
    ///
    /// fn build(frontend: Vec<DynamicTool>) -> Agent {
    ///     AgentBuilder::new(MockCompletionModel::text("hi"))
    ///         .name("helper")
    ///         .dynamic_tools(frontend)
    ///         .build()
    /// }
    ///
    /// let app = AgUiServer::from_factory(build).into_router();
    /// # let _ = app;
    /// ```
    #[must_use]
    pub fn from_factory<F>(factory: F) -> Self
    where
        F: Fn(Vec<DynamicTool>) -> Agent + Send + Sync + 'static,
    {
        let probe = factory(Vec::new());
        let toolset = probe.tool_server_handle().toolset();
        let backend = toolset.names().map(str::to_owned).collect();
        Self::with_source(Source::Factory {
            build: Arc::new(factory),
            backend,
        })
    }

    fn with_source(source: Source) -> Self {
        Self {
            source,
            bearer: None,
            allowed_hosts: None,
            max_request_bytes: DEFAULT_MAX_REQUEST_BYTES,
            max_concurrent_runs: DEFAULT_MAX_CONCURRENT_RUNS,
            max_run_duration: DEFAULT_MAX_RUN_DURATION,
            reasoning: false,
        }
    }

    /// Require `Authorization: Bearer <token>` on every run. The scheme is
    /// matched without case, as RFC 7235 says. Without a valid token the
    /// status is 401.
    #[must_use]
    pub fn bearer_token(mut self, token: impl Into<String>) -> Self {
        self.bearer = Some(token.into());
        self
    }

    /// Refuse requests whose `Host` is not in `hosts`, with HTTP 403. This
    /// guards against DNS rebinding. Matching ignores case and brackets; an
    /// entry without a port matches any port. Off by default.
    #[must_use]
    pub fn allowed_hosts<I, H>(mut self, hosts: I) -> Self
    where
        I: IntoIterator<Item = H>,
        H: Into<String>,
    {
        self.allowed_hosts = Some(hosts.into_iter().map(Into::into).collect());
        self
    }

    /// Refuse request bodies over `bytes` with HTTP 413. Defaults to
    /// [`DEFAULT_MAX_REQUEST_BYTES`]. The one body limit covers everything a
    /// run sends: messages, frontend tools and context. The crate sets no
    /// separate limit for each.
    #[must_use]
    pub fn max_request_bytes(mut self, bytes: usize) -> Self {
        self.max_request_bytes = bytes;
        self
    }

    /// Runs at once. A run above this gets HTTP 503 with `Retry-After: 1`,
    /// before any stream opens. Defaults to [`DEFAULT_MAX_CONCURRENT_RUNS`].
    #[must_use]
    pub fn max_concurrent_runs(mut self, max: usize) -> Self {
        self.max_concurrent_runs = max;
        self
    }

    /// The time a run may take. Past it, the run stops and finishes with the
    /// cancelled outcome, after closing what it had open. Defaults to
    /// [`DEFAULT_MAX_RUN_DURATION`].
    #[must_use]
    pub fn max_run_duration(mut self, max: Duration) -> Self {
        self.max_run_duration = max;
        self
    }

    /// Stream the model's reasoning as `REASONING_*` events. Off by default:
    /// some providers return raw reasoning, which would reach end users.
    #[must_use]
    pub fn reasoning(mut self, on: bool) -> Self {
        self.reasoning = on;
        self
    }

    /// The router: `POST /` serves a run. Nest it at any path.
    pub fn into_router(self) -> axum::Router {
        let shared = Arc::new(Shared {
            source: self.source,
            max_run: self.max_run_duration,
            reasoning: self.reasoning,
        });
        let state = Arc::new(RunState {
            shared,
            slots: Arc::new(Semaphore::new(self.max_concurrent_runs.max(1))),
        });
        let expected: Option<Arc<str>> = self.bearer.map(Into::into);
        let runs = axum::Router::new()
            .route("/", axum::routing::post(run_route))
            .with_state(state)
            .route_layer(axum::middleware::from_fn_with_state(expected, guard))
            // At the body itself, so it holds whichever way the handler reads it.
            .layer(tower_http::limit::RequestBodyLimitLayer::new(
                self.max_request_bytes,
            ));
        // Outermost, so a refused request never reaches the agent.
        runs.layer(axum::middleware::from_fn_with_state(
            self.allowed_hosts.map(Arc::new),
            check_host,
        ))
    }
}

/// State shared by every run.
struct RunState {
    shared: Arc<Shared>,
    slots: Arc<Semaphore>,
}

/// One run: check the version, take a slot, convert the input, then stream.
async fn run_route(
    State(state): State<Arc<RunState>>,
    headers: HeaderMap,
    Json(input): Json<RunAgentInput>,
) -> Response {
    if let Err(reason) = check_version(input.protocol_version.as_deref()) {
        return (StatusCode::BAD_REQUEST, reason).into_response();
    }
    if !input.unknown.is_empty() {
        let members: Vec<&str> = input.unknown.keys().map(String::as_str).collect();
        tracing::warn!(?members, "unknown members of RunAgentInput are ignored");
    }
    let Ok(permit) = Arc::clone(&state.slots).try_acquire_owned() else {
        tracing::warn!("a run was refused: the server is at its concurrency limit");
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, "1")],
            "too many runs at once; retry shortly",
        )
            .into_response();
    };
    let plan = match convert(input) {
        Ok(plan) => plan,
        Err(error) => return (StatusCode::UNPROCESSABLE_ENTITY, error.to_string()).into_response(),
    };
    let span = tracing::info_span!(
        "ag_ui.run",
        "otel.kind" = "server",
        "ag_ui.thread_id" = %plan.thread_id,
        "ag_ui.run_id" = %plan.run_id,
        "ag_ui.outcome" = tracing::field::Empty,
    );
    #[cfg(feature = "otel")]
    crate::otel::continue_trace(&span, &headers, &plan.thread_id);
    #[cfg(not(feature = "otel"))]
    let _ = &headers;

    let events = run(Arc::clone(&state.shared), plan, permit, span);
    Sse::new(events)
        .keep_alive(KeepAlive::new().interval(KEEP_ALIVE))
        .into_response()
}

/// Answers 403 when `Host` is not one of the allowed hosts, or passes every
/// request when no list is set.
async fn check_host(
    State(allowed): State<Option<Arc<Vec<String>>>>,
    request: Request,
    next: Next,
) -> Response {
    let Some(allowed) = allowed else {
        return next.run(request).await;
    };
    let given = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    if host_allowed(&allowed, given) {
        next.run(request).await
    } else {
        (StatusCode::FORBIDDEN, "Host not allowed").into_response()
    }
}

/// Matches a `Host` value against the list: the host compares without case
/// or brackets, and an entry without a port matches any port.
fn host_allowed(allowed: &[String], given: Option<&str>) -> bool {
    let Some(given) = given.and_then(|value| Authority::try_from(value.trim()).ok()) else {
        return false;
    };
    let host = normalize_host(given.host());
    let port = given.port_u16();
    allowed.iter().any(|entry| {
        let entry = entry.trim();
        let (entry_host, entry_port) = match Authority::try_from(entry) {
            Ok(authority) => (normalize_host(authority.host()), authority.port_u16()),
            Err(_) => (normalize_host(entry), None),
        };
        entry_host == host && entry_port.is_none_or(|entry_port| port == Some(entry_port))
    })
}

fn normalize_host(host: &str) -> String {
    host.trim_matches(['[', ']']).to_ascii_lowercase()
}

/// Answers 401 to a run without the expected `Authorization` header, or
/// passes every run when no token is set.
async fn guard(State(expected): State<Option<Arc<str>>>, request: Request, next: Next) -> Response {
    let given = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    match (expected.as_deref(), given) {
        (None, _) => next.run(request).await,
        (Some(expected), Some(given)) if bearer_matches(given, expected) => next.run(request).await,
        _ => (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
        )
            .into_response(),
    }
}

/// Whether `given` is `Bearer <token>` with `token` as expected. The scheme
/// is compared without case. The scheme and token are separated by
/// whitespace; spaces around the token are ignored. The token is compared in
/// constant time for equal lengths; the length is not hidden.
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
