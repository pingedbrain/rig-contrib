//! `POST /invocations`: the whole answer as one JSON object, or the reply as
//! server-sent events when the caller accepts `text/event-stream`.

use std::convert::Infallible;
use std::time::Duration;

use axum::Json;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, post};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::OwnedSemaphorePermit;
use tracing::Instrument;

use crate::app::AgentCoreApp;
use crate::busy::BusyGuard;
use crate::events::spawn_events;
use crate::history::local_id;
use crate::run::{
    BUSY, LOAD_FAILED, RUN_FAILED, Run, Stop, agent_failed, deadline_of, finish, log_timeout,
    prepare, session_header, start_run, timeout_text, within,
};

/// The `POST /invocations` route, with the body limit `limit` bytes.
pub(crate) fn route(limit: usize) -> MethodRouter<AgentCoreApp> {
    post(invoke).layer(DefaultBodyLimit::max(limit))
}

/// The `/invocations` body: AgentCore passes the caller's payload as is.
#[derive(Deserialize)]
struct Invocation {
    prompt: String,
}

async fn invoke(
    State(app): State<AgentCoreApp>,
    headers: HeaderMap,
    body: Result<Json<Invocation>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let invocation = match body {
        Ok(Json(invocation)) => invocation,
        Err(rejection) => {
            if rejection.into_response().status() == StatusCode::PAYLOAD_TOO_LARGE {
                return error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    &format!(
                        "the request body is larger than {} bytes",
                        app.inner.max_request_bytes
                    ),
                );
            }
            return error(
                StatusCode::BAD_REQUEST,
                "the body must be a JSON object with a \"prompt\" string",
            );
        }
    };
    let streams = headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|accept| accept.contains("text/event-stream"));
    let session = session_header(&headers).unwrap_or_else(local_id);
    let Some(run) = start_run(&app, &headers, session, invocation.prompt) else {
        return error(StatusCode::TOO_MANY_REQUESTS, BUSY);
    };
    if streams {
        stream(app, run)
    } else {
        let span = run.span.clone();
        whole(app, run.session, run.prompt, run.slot, run.busy)
            .instrument(span)
            .await
    }
}

/// The whole answer: the run is awaited, then answered as one object.
/// Failures answer with a status, not an event.
async fn whole(
    app: AgentCoreApp,
    session: String,
    prompt: String,
    _slot: Option<OwnedSemaphorePermit>,
    _busy: BusyGuard,
) -> Response {
    let inner = &app.inner;
    let deadline = deadline_of(inner.max_run);
    let request = match prepare(inner, &session, prompt, deadline).await {
        Ok(request) => request,
        Err(Stop::Load) => return error(StatusCode::INTERNAL_SERVER_ERROR, LOAD_FAILED),
        Err(Stop::Timeout) => return timed_out(inner.max_run),
    };
    match within(deadline, request.run()).await {
        Err(_) => {
            log_timeout(inner.max_run);
            timed_out(inner.max_run)
        }
        Ok(Ok(response)) => {
            let answer = finish(inner, &session, response).await;
            Json(json!({"response": answer, "status": "success"})).into_response()
        }
        Ok(Err(failure)) => {
            agent_failed(inner, &failure);
            error(StatusCode::INTERNAL_SERVER_ERROR, RUN_FAILED)
        }
    }
}

fn timed_out(max: Option<Duration>) -> Response {
    error(StatusCode::GATEWAY_TIMEOUT, &timeout_text(max))
}

/// Stream the reply as server-sent events, one JSON object per event.
fn stream(app: AgentCoreApp, run: Run) -> Response {
    let body = futures::stream::unfold(spawn_events(app, run, false), |mut receiver| async move {
        let data = receiver.recv().await?;
        Some((
            Ok::<_, Infallible>(Event::default().data(data.to_string())),
            receiver,
        ))
    });
    Sse::new(body).into_response()
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message, "status": "error"}))).into_response()
}
