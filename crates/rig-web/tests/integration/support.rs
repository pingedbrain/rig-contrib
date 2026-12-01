//! A local HTTP server for the tests.

use std::net::SocketAddr;

use axum::Router;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

/// Starts `app` on 127.0.0.1 with a free port and returns its address.
pub async fn spawn(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test server");
    let addr = listener.local_addr().expect("local address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

fn body(content_type: &'static str, text: impl Into<String>) -> Response {
    ([(header::CONTENT_TYPE, content_type)], text.into()).into_response()
}

/// A page with navigation, a long article and a footer.
pub const ARTICLE: &str = "<!doctype html><html><head><title>Sentinel Article Title</title></head>\
<body><nav><ul><li>Menu link one</li><li>Menu link two</li></ul></nav>\
<article><h1>Sentinel Article Title</h1>\
<p>SENTINEL-ARTICLE-42. Rig agents read web pages through the tools in this crate. \
The text below is long enough for the readability pass to treat it as the main \
content of the page, so it should survive the extraction step. Each sentence adds \
a little more prose, and the paragraph keeps going until it is well past the \
character threshold that the extractor uses to decide what counts as an article. \
Plain words, plain sentences, nothing clever. The fetch tool turns this into \
Markdown and returns it to the model with a title and a status code.</p>\
<p>A second paragraph repeats the idea. It also mentions the Markdown conversion, \
so the output keeps a paragraph break here and there.</p></article>\
<footer>Footer boilerplate</footer></body></html>";

/// The routes every fetch test uses.
pub fn site() -> Router {
    Router::new()
        .route(
            "/article",
            get(|| async { body("text/html; charset=utf-8", ARTICLE) }),
        )
        .route(
            "/big",
            get(|| async { body("text/plain", "x".repeat(100_000)) }),
        )
        .route(
            "/image",
            get(|| async {
                ([(header::CONTENT_TYPE, "image/png")], vec![0u8; 16]).into_response()
            }),
        )
        .route(
            "/hop/{n}",
            get(
                |axum::extract::Path(n): axum::extract::Path<u32>| async move {
                    if n == 0 {
                        body("text/plain", "end of chain")
                    } else {
                        (
                            StatusCode::FOUND,
                            [(header::LOCATION, format!("/hop/{}", n - 1))],
                        )
                            .into_response()
                    }
                },
            ),
        )
        .route(
            "/missing",
            get(|| async {
                (StatusCode::NOT_FOUND, body("text/plain", "no such page")).into_response()
            }),
        )
        .route(
            "/redirect",
            get(
                |axum::extract::Query(q): axum::extract::Query<
                    std::collections::BTreeMap<String, String>,
                >| async move {
                    let to = q.get("to").cloned().unwrap_or_default();
                    (StatusCode::FOUND, [(header::LOCATION, to)]).into_response()
                },
            ),
        )
        .route(
            "/slow",
            get(|| async {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                body("text/plain", "late")
            }),
        )
        .route(
            "/agent",
            get(|headers: HeaderMap| async move {
                let agent = headers
                    .get(header::USER_AGENT)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                body("text/plain", agent)
            }),
        )
}
