//! The default policy refuses every unsafe URL before any request is made.

use rig_web::{WebError, WebFetch};

fn default_fetch() -> WebFetch {
    WebFetch::new().expect("client builds")
}

#[tokio::test]
async fn default_policy_refuses_internal_urls() {
    let fetch = default_fetch();
    for url in [
        "http://127.0.0.1:8080/",
        "http://localhost/",
        "http://app.localhost:8080/",
        "http://169.254.169.254/latest/meta-data/",
        "http://[::1]/",
        "http://[fd00:ec2::254]/latest/meta-data/",
        "http://[::ffff:127.0.0.1]/",
        "http://10.0.0.5/",
        "http://192.168.1.1/",
        "http://100.64.0.1/",
    ] {
        let err = fetch.fetch(url).await.expect_err(url);
        assert!(
            matches!(err, WebError::Blocked { .. }),
            "{url} should be blocked, got {err:?}"
        );
    }
}

#[tokio::test]
async fn default_policy_refuses_credentials_and_schemes() {
    let fetch = default_fetch();
    let err = fetch
        .fetch("https://user:secret@example.com/")
        .await
        .expect_err("credentials");
    assert!(matches!(err, WebError::Credentials), "got {err:?}");

    let err = fetch
        .fetch("https://user@example.com/")
        .await
        .expect_err("user name only");
    assert!(matches!(err, WebError::Credentials), "got {err:?}");

    for url in [
        "file:///etc/passwd",
        "ftp://example.com/",
        "data:text/plain,hi",
        "gopher://example.com/",
    ] {
        let err = fetch.fetch(url).await.expect_err(url);
        assert!(matches!(err, WebError::Scheme(_)), "{url}: got {err:?}");
    }

    let err = fetch.fetch("not a url").await.expect_err("parse");
    assert!(matches!(err, WebError::InvalidUrl(_)), "got {err:?}");
}

#[tokio::test]
async fn host_lists_are_checked_before_dns() {
    let deny = WebFetch::builder()
        .deny_hosts(["example.com"])
        .build()
        .expect("client builds");
    let err = deny
        .fetch("https://docs.example.com/")
        .await
        .expect_err("subdomain of a denied host");
    assert!(matches!(err, WebError::HostDenied(_)), "got {err:?}");

    let allow = WebFetch::builder()
        .allow_hosts(["docs.rs"])
        .build()
        .expect("client builds");
    let err = allow
        .fetch("https://example.org/")
        .await
        .expect_err("host not on the allow list");
    assert!(matches!(err, WebError::HostDenied(_)), "got {err:?}");
}
