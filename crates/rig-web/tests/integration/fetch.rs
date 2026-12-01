//! `WebFetch` against a local server, with private networks allowed so the
//! tests can reach 127.0.0.1.

use std::time::Duration;

use rig_web::{WebError, WebFetch};
use url::Url;

use crate::support::{site, spawn};

fn local_fetch() -> rig_web::WebFetchBuilder {
    WebFetch::builder().allow_private_networks(true)
}

#[tokio::test]
async fn html_becomes_markdown_with_readability() {
    let addr = spawn(site()).await;
    let fetch = local_fetch().build().expect("client builds");
    let out = fetch
        .fetch(&format!("http://{addr}/article"))
        .await
        .expect("fetch");
    assert_eq!(out.status, 200);
    assert_eq!(out.content_type, "text/html");
    assert_eq!(out.format, "markdown");
    assert_eq!(out.title.as_deref(), Some("Sentinel Article Title"));
    assert!(
        out.content.contains("SENTINEL-ARTICLE-42"),
        "{}",
        out.content
    );
    assert!(!out.truncated);
    assert!(out.final_url.ends_with("/article"));
    assert!(out.notice.contains("Untrusted"));
}

#[tokio::test]
async fn byte_cap_stops_reading_and_marks_truncation() {
    let addr = spawn(site()).await;
    let fetch = local_fetch()
        .max_bytes(1_000)
        .build()
        .expect("client builds");
    let out = fetch
        .fetch(&format!("http://{addr}/big"))
        .await
        .expect("fetch");
    assert!(out.truncated);
    assert_eq!(out.format, "text");
    assert!(out.content.starts_with("xxxx"));
    assert!(
        out.content
            .contains("[truncated: the body is longer than 1000 bytes]")
    );
    assert!(out.content.len() < 1_200, "len {}", out.content.len());
}

#[tokio::test]
async fn output_cap_cuts_text_with_a_marker() {
    let addr = spawn(site()).await;
    let fetch = local_fetch()
        .max_output_chars(100)
        .build()
        .expect("client builds");
    let out = fetch
        .fetch(&format!("http://{addr}/big"))
        .await
        .expect("fetch");
    assert!(out.truncated);
    assert!(
        out.content
            .contains("[truncated: result is longer than 100 characters]")
    );
    assert!(out.content.chars().count() < 200);
}

#[tokio::test]
async fn content_type_outside_the_allowlist_is_refused() {
    let addr = spawn(site()).await;
    let fetch = local_fetch().build().expect("client builds");
    let err = fetch
        .fetch(&format!("http://{addr}/image"))
        .await
        .expect_err("image refused");
    match err {
        WebError::ContentType(ct) => assert_eq!(ct, "image/png"),
        other => panic!("expected ContentType, got {other:?}"),
    }
}

#[tokio::test]
async fn redirect_hop_limit_is_enforced() {
    let addr = spawn(site()).await;
    let ok = local_fetch()
        .max_redirects(2)
        .build()
        .expect("client builds");
    let out = ok
        .fetch(&format!("http://{addr}/hop/2"))
        .await
        .expect("two hops within the limit");
    assert_eq!(out.content, "end of chain");
    assert!(out.final_url.ends_with("/hop/0"));

    let strict = local_fetch()
        .max_redirects(2)
        .build()
        .expect("client builds");
    let err = strict
        .fetch(&format!("http://{addr}/hop/3"))
        .await
        .expect_err("three hops over the limit");
    assert!(matches!(err, WebError::TooManyRedirects(2)), "got {err:?}");
}

#[tokio::test]
async fn time_limit_applies_to_the_whole_fetch() {
    let addr = spawn(site()).await;
    let fetch = local_fetch()
        .timeout(Duration::from_millis(200))
        .build()
        .expect("client builds");
    let err = fetch
        .fetch(&format!("http://{addr}/slow"))
        .await
        .expect_err("slow server");
    assert!(matches!(err, WebError::Timeout), "got {err:?}");
}

#[tokio::test]
async fn user_agent_names_the_crate_and_version() {
    let addr = spawn(site()).await;
    let fetch = local_fetch().build().expect("client builds");
    let out = fetch
        .fetch(&format!("http://{addr}/agent"))
        .await
        .expect("fetch");
    assert_eq!(out.content, concat!("rig-web/", env!("CARGO_PKG_VERSION")));
}

#[tokio::test]
async fn private_networks_stay_refused_without_the_switch() {
    let addr = spawn(site()).await;
    let fetch = WebFetch::new().expect("client builds");
    let err = fetch
        .fetch(&format!("http://{addr}/article"))
        .await
        .expect_err("loopback without the switch");
    assert!(matches!(err, WebError::Blocked { .. }), "got {err:?}");
}

#[test]
fn tool_definition_names_the_url_argument() {
    use rig_core::tool::Tool;
    let fetch = WebFetch::new().expect("client builds");
    assert_eq!(<WebFetch as Tool>::NAME, "web_fetch");
    let schema = fetch.parameters().to_string();
    assert!(schema.contains("\"url\""), "{schema}");
}

#[tokio::test]
async fn host_names_resolve_through_the_guard_and_keep_the_port() {
    // The name goes through the guarded resolver, which must hand back the
    // addresses with the URL's port, or the connection would miss the server.
    let addr = spawn(site()).await;
    let fetch = local_fetch().build().expect("client builds");
    let out = fetch
        .fetch(&format!("http://localhost:{}/agent", addr.port()))
        .await
        .expect("localhost with private networks allowed");
    assert_eq!(out.status, 200);
}

#[tokio::test]
async fn non_2xx_status_is_returned_not_an_error() {
    let addr = spawn(site()).await;
    let fetch = local_fetch().build().expect("client builds");
    let out = fetch
        .fetch(&format!("http://{addr}/missing"))
        .await
        .expect("a 404 is a result");
    assert_eq!(out.status, 404);
    assert_eq!(out.content, "no such page");
}

/// Starts a server, then fetches `/redirect?to=<target>` through a first hop
/// whose name the test maps to that server. The first hop is allowed without
/// vetting, so the guard runs on the hop to `target` and nowhere else. The name
/// `rebind.test` is vetted: it maps to the server's loopback address.
async fn redirect_to(target: &str) -> Result<rig_web::FetchOutput, WebError> {
    let addr = spawn(site()).await;
    let fetch = WebFetch::builder()
        .resolve_for_tests("allowed.test", addr, false)
        .resolve_for_tests("rebind.test", addr, true)
        .build()
        .expect("client builds");
    let target = target.replace("PORT", &addr.port().to_string());
    let first = Url::parse_with_params(
        &format!("http://allowed.test:{}/redirect", addr.port()),
        &[("to", target.as_str())],
    )
    .expect("first hop URL");
    fetch.fetch(first.as_str()).await
}

#[tokio::test]
async fn redirect_hops_to_blocked_targets_are_refused() {
    for target in [
        "http://127.0.0.1:PORT/agent",
        "http://169.254.169.254/latest/meta-data/",
        "http://localhost:PORT/agent",
        "http://[::1]:PORT/agent",
        "http://[fd00:ec2::254]/latest/meta-data/",
    ] {
        let err = redirect_to(target).await.expect_err(target);
        assert!(
            matches!(err, WebError::Blocked { .. }),
            "redirect to {target} should be refused, got {err:?}"
        );
    }
}

#[tokio::test]
async fn redirect_to_a_name_resolving_to_loopback_is_refused_by_the_resolver() {
    let err = redirect_to("http://rebind.test:PORT/agent")
        .await
        .expect_err("name resolving to loopback");
    assert!(matches!(err, WebError::Blocked { .. }), "got {err:?}");
}

#[tokio::test]
async fn redirect_to_an_allowed_target_is_followed() {
    // Same first hop, but the target is the server itself through its name,
    // with the name allowed unvetted: the chain completes.
    let addr = spawn(site()).await;
    let fetch = WebFetch::builder()
        .resolve_for_tests("allowed.test", addr, false)
        .resolve_for_tests("ok.test", addr, false)
        .build()
        .expect("client builds");
    let target = format!("http://ok.test:{}/agent", addr.port());
    let first = Url::parse_with_params(
        &format!("http://allowed.test:{}/redirect", addr.port()),
        &[("to", target.as_str())],
    )
    .expect("first hop URL");
    let out = fetch.fetch(first.as_str()).await.expect("allowed redirect");
    assert!(
        out.final_url.starts_with("http://ok.test"),
        "{}",
        out.final_url
    );
}
