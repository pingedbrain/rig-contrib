//! Refusals every HTTP server here must give. Each helper sends one POST with a
//! small JSON body to `url` + `path` and asserts the status. The server must be
//! configured with the guard under test; the helper does not configure it.

use anyhow::ensure;
use reqwest::{Client, StatusCode};

async fn post_status(
    url: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: String,
) -> anyhow::Result<StatusCode> {
    let mut request = Client::new()
        .post(format!("{url}{path}"))
        .header("content-type", "application/json")
        .body(body);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    Ok(request.send().await?.status())
}

/// With a bearer token configured, a request with no token and one with a wrong
/// token both get 401.
pub async fn assert_bearer_guard(url: &str, path: &str, token: &str) -> anyhow::Result<()> {
    let status = post_status(url, path, &[], "{}".into()).await?;
    ensure!(status == StatusCode::UNAUTHORIZED, "no token: {status}");
    let wrong = format!("Bearer {token}-wrong");
    let status = post_status(url, path, &[("authorization", &wrong)], "{}".into()).await?;
    ensure!(status == StatusCode::UNAUTHORIZED, "wrong token: {status}");
    Ok(())
}

/// With an allowlist that does not list `host`, a request with that `Host`
/// header gets 403.
pub async fn assert_host_guard(url: &str, path: &str, host: &str) -> anyhow::Result<()> {
    let status = post_status(url, path, &[("host", host)], "{}".into()).await?;
    ensure!(status == StatusCode::FORBIDDEN, "host {host}: {status}");
    Ok(())
}

/// A body of more than `limit` bytes gets 413.
pub async fn assert_body_limit(url: &str, path: &str, limit: usize) -> anyhow::Result<()> {
    let body = format!("\"{}\"", "x".repeat(limit + 1));
    let status = post_status(url, path, &[], body).await?;
    ensure!(
        status == StatusCode::PAYLOAD_TOO_LARGE,
        "{limit} bytes: {status}"
    );
    Ok(())
}
