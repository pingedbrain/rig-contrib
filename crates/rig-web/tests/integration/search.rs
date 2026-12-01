//! Search providers against mock servers. Each test checks the request each
//! provider sends (path, query, headers) and the mapping of its answer.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use rig_web::{Brave, SearXng, SearchError, SearchProvider, Tavily, WebError, WebSearch};
use serde_json::{Value, json};

use crate::support::spawn;

/// What a mock server saw: the last request's query and headers.
#[derive(Default, Clone)]
struct Seen(Arc<Mutex<Vec<String>>>);

impl Seen {
    fn push(&self, line: String) {
        if let Ok(mut lines) = self.0.lock() {
            lines.push(line);
        }
    }
    fn all(&self) -> String {
        self.0.lock().map(|l| l.join("\n")).unwrap_or_default()
    }
}

#[tokio::test]
async fn brave_sends_key_in_header_and_maps_results() {
    let seen = Seen::default();
    let app = Router::new()
        .route(
            "/res/v1/web/search",
            get(
                |State(seen): State<Seen>, Query(q): Query<BTreeMap<String, String>>, headers: HeaderMap| async move {
                    let token = headers
                        .get("x-subscription-token")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_owned();
                    seen.push(format!("token={token} query={q:?}"));
                    Json(json!({
                        "web": { "results": [
                            { "title": "Rust", "url": "https://www.rust-lang.org", "description": "A language" },
                            { "title": "Docs", "url": "https://doc.rust-lang.org", "description": "Docs" }
                        ]}
                    }))
                },
            ),
        )
        .with_state(seen.clone());
    let addr = spawn(app).await;
    let provider = Brave::new("test-key-brave")
        .expect("provider")
        .with_base_url(&format!("http://{addr}/res/v1/"))
        .expect("base url");
    let tool = WebSearch::new(provider);
    let out = tool.search("rust", Some(1)).await.expect("search");
    assert_eq!(out.results.len(), 1, "max_results caps the list");
    assert_eq!(out.results[0].title, "Rust");
    assert_eq!(out.results[0].snippet, "A language");
    let log = seen.all();
    assert!(log.contains("token=test-key-brave"), "{log}");
    assert!(log.contains("\"q\": \"rust\""), "{log}");
    assert!(log.contains("\"count\": \"1\""), "{log}");
}

#[tokio::test]
async fn tavily_posts_json_with_bearer_auth() {
    let seen = Seen::default();
    let app = Router::new()
        .route(
            "/search",
            post(
                |State(seen): State<Seen>, headers: HeaderMap, Json(body): Json<Value>| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_owned();
                    seen.push(format!("auth={auth} body={body}"));
                    Json(json!({ "results": [
                        { "title": "Tavily hit", "url": "https://example.com/a", "content": "snippet a" }
                    ]}))
                },
            ),
        )
        .with_state(seen.clone());
    let addr = spawn(app).await;
    let provider = Tavily::new("test-key-tavily")
        .expect("provider")
        .with_base_url(&format!("http://{addr}/"))
        .expect("base url");
    let out = WebSearch::new(provider)
        .search("rig agents", None)
        .await
        .expect("search");
    assert_eq!(out.results[0].url, "https://example.com/a");
    assert_eq!(out.results[0].snippet, "snippet a");
    let log = seen.all();
    assert!(log.contains("auth=Bearer test-key-tavily"), "{log}");
    assert!(log.contains("\"max_results\":5"), "default is five: {log}");
    assert!(log.contains("\"query\":\"rig agents\""), "{log}");
}

#[tokio::test]
async fn searxng_asks_for_json_and_caps_results() {
    let seen = Seen::default();
    let app = Router::new()
        .route(
            "/search",
            get(|State(seen): State<Seen>, Query(q): Query<BTreeMap<String, String>>| async move {
                seen.push(format!("query={q:?}"));
                let hits: Vec<Value> = (0..12)
                    .map(|i| json!({ "title": format!("t{i}"), "url": format!("https://e.test/{i}"), "content": "c" }))
                    .collect();
                Json(json!({ "results": hits }))
            }),
        )
        .with_state(seen.clone());
    let addr = spawn(app).await;
    let provider = SearXng::new(&format!("http://{addr}")).expect("provider");
    let out = WebSearch::new(provider)
        .search("searx", Some(50))
        .await
        .expect("search");
    assert_eq!(out.results.len(), 10, "the cap is ten results");
    let log = seen.all();
    assert!(log.contains("\"format\": \"json\""), "{log}");
}

#[tokio::test]
async fn provider_status_error_does_not_echo_the_body_or_key() {
    let app = Router::new().route(
        "/res/v1/web/search",
        get(|| async { (StatusCode::UNAUTHORIZED, "bad key test-key-leak-check") }),
    );
    let addr = spawn(app).await;
    let provider = Brave::new("test-key-leak-check")
        .expect("provider")
        .with_base_url(&format!("http://{addr}/res/v1/"))
        .expect("base url");
    let err = provider.search("x", 3).await.expect_err("401");
    assert!(
        matches!(err, SearchError::Status { status: 401, .. }),
        "got {err:?}"
    );
    let shown = format!("{err} {err:?}");
    assert!(!shown.contains("test-key-leak-check"), "{shown}");
    let tool_err = WebError::from(err).to_string();
    assert!(!tool_err.contains("test-key-leak-check"), "{tool_err}");
}

#[tokio::test]
async fn bad_answer_is_a_decode_error() {
    let app = Router::new().route("/search", get(|| async { "not json" }));
    let addr = spawn(app).await;
    let provider = SearXng::new(&format!("http://{addr}/")).expect("provider");
    let err = provider.search("x", 3).await.expect_err("decode");
    assert!(matches!(err, SearchError::Decode { .. }), "got {err:?}");
}

#[test]
fn debug_output_redacts_keys() {
    let tavily = Tavily::new("test-key-debug").expect("provider");
    let shown = format!("{tavily:?}");
    assert!(!shown.contains("test-key-debug"), "{shown}");
    assert!(shown.contains("<redacted>"));
    let brave = Brave::new("test-key-debug").expect("provider");
    assert!(!format!("{brave:?}").contains("test-key-debug"));
}

#[tokio::test]
async fn empty_query_is_refused_before_any_request() {
    let provider = SearXng::new("http://127.0.0.1:9/").expect("provider");
    let err = WebSearch::new(provider)
        .search("   ", None)
        .await
        .expect_err("empty");
    assert!(matches!(err, WebError::EmptyQuery), "got {err:?}");
}

#[test]
fn base_urls_with_credentials_are_refused() {
    let err = SearXng::new("http://user:hunter2@127.0.0.1:9/").expect_err("credentials");
    assert!(
        matches!(err, SearchError::BaseUrlCredentials { .. }),
        "got {err:?}"
    );
    assert!(!format!("{err}").contains("hunter2"));

    let err = Tavily::new("k")
        .expect("provider")
        .with_base_url("https://u:hunter2@example.com/")
        .expect_err("credentials");
    assert!(
        matches!(err, SearchError::BaseUrlCredentials { .. }),
        "got {err:?}"
    );
    assert!(!format!("{err:?}").contains("hunter2"));

    let err = Brave::new("k")
        .expect("provider")
        .with_base_url("https://example.com:hunter2@x/")
        .expect_err("password only");
    assert!(!format!("{err:?}").contains("hunter2"), "{err:?}");
}
