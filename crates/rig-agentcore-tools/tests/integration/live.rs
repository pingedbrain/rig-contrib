//! Live AWS checks against the system interpreter. Each test runs one session
//! and stops it before it ends. Off unless `RIG_AGENTCORE_LIVE=1`.

use std::time::Duration;

use aws_config::BehaviorVersion;
use aws_sdk_bedrockagentcore::types::{BrowserSessionStatus, CodeInterpreterSessionStatus};
use rig_agentcore_tools::{
    Browser, BrowserError, CodeInterpreter, DEFAULT_BROWSER, DEFAULT_IDENTIFIER, Error, Language,
};

fn enabled() -> bool {
    std::env::var("RIG_AGENTCORE_LIVE").is_ok_and(|value| value == "1")
}

/// Prints the skip line and says whether the live check should run.
fn should_run() -> bool {
    if enabled() {
        return true;
    }
    println!("skipped: set RIG_AGENTCORE_LIVE=1 (and AWS credentials) to run the live AWS checks");
    false
}

#[tokio::test]
#[ignore = "live AWS: set RIG_AGENTCORE_LIVE=1 and AWS credentials"]
async fn one_session_runs_python_javascript_and_keeps_state() {
    if !should_run() {
        return;
    }
    let interpreter = CodeInterpreter::from_env()
        .await
        .session_timeout(Duration::from_secs(300));

    let primes = interpreter
        .execute(
            Language::Python,
            "print(sum(p for p in range(2, 100) if all(p % d for d in range(2, p))))",
        )
        .await
        .expect("python run");
    assert_eq!(primes.stdout.trim(), "1060", "stderr: {}", primes.stderr);
    assert!(!primes.is_error);
    assert!(!primes.truncated);

    interpreter
        .execute(Language::Python, "saved = 41")
        .await
        .expect("assignment");
    let kept = interpreter
        .execute(Language::Python, "print(saved + 1)")
        .await
        .expect("state run");
    assert_eq!(kept.stdout.trim(), "42", "state did not persist");

    let failed = interpreter
        .execute(Language::Python, "raise ValueError('expected failure')")
        .await
        .expect("failing run still returns output");
    assert!(failed.is_error, "a raised error is not flagged");

    let js = interpreter
        .execute(
            Language::JavaScript,
            "console.log([1, 2, 3].map((x) => x * 2).join(','))",
        )
        .await
        .expect("javascript run");
    assert_eq!(js.stdout.trim(), "2,4,6", "stderr: {}", js.stderr);

    let session = interpreter
        .session_id()
        .await
        .expect("a session is running before close");
    interpreter.close().await.expect("close");
    assert!(interpreter.session_id().await.is_none());

    // The session must now be stopped, not READY.
    let config = aws_config::load_defaults(BehaviorVersion::latest()).await;
    let client = aws_sdk_bedrockagentcore::Client::new(&config);
    let status = client
        .get_code_interpreter_session()
        .code_interpreter_identifier(DEFAULT_IDENTIFIER)
        .session_id(&session)
        .send()
        .await
        .expect("get the closed session")
        .status()
        .cloned();
    assert_ne!(status, Some(CodeInterpreterSessionStatus::Ready));
}

/// One 60-second session: outbound network access from inside the sandbox, then
/// what AWS returns for a call after the session has timed out. Prints both.
#[tokio::test]
#[ignore = "live AWS: set RIG_AGENTCORE_LIVE=1 and AWS credentials"]
async fn network_access_and_expiry_of_a_short_session() {
    if !should_run() {
        return;
    }
    let interpreter = CodeInterpreter::from_env()
        .await
        .session_timeout(Duration::from_secs(60));

    let network = interpreter
        .execute(
            Language::Python,
            r#"
import socket
import urllib.request
try:
    print("http", urllib.request.urlopen("https://example.com", timeout=5).status)
except Exception as error:
    print("http error", type(error).__name__, error)
try:
    print("dns", socket.gethostbyname("example.com"))
except Exception as error:
    print("dns error", type(error).__name__, error)
"#,
        )
        .await
        .expect("network run");
    println!("network stdout:\n{}", network.stdout);
    println!("network stderr:\n{}", network.stderr);

    let session = interpreter
        .session_id()
        .await
        .expect("a session is running");
    tokio::time::sleep(Duration::from_secs(75)).await;
    let expired = interpreter.execute(Language::Python, "print(1)").await;
    match &expired {
        Ok(output) => println!("after expiry: returned output {:?}", output.stdout),
        Err(error) => println!("after expiry: {error} | debug: {error:?}"),
    }
    println!(
        "slot after expiry: {:?}",
        interpreter.session_id().await.is_some()
    );

    // Stop it directly, whatever the call returned, and read the final status.
    let config = aws_config::load_defaults(BehaviorVersion::latest()).await;
    let client = aws_sdk_bedrockagentcore::Client::new(&config);
    let stop = client
        .stop_code_interpreter_session()
        .code_interpreter_identifier(DEFAULT_IDENTIFIER)
        .session_id(&session)
        .send()
        .await;
    println!(
        "direct stop: {}",
        if stop.is_ok() {
            "ok"
        } else {
            "error (session already gone)"
        }
    );
    let _ = interpreter.close().await;
    let status = client
        .get_code_interpreter_session()
        .code_interpreter_identifier(DEFAULT_IDENTIFIER)
        .session_id(&session)
        .send()
        .await
        .ok()
        .and_then(|out| out.status().cloned());
    println!("final status: {status:?}");
    assert_ne!(status, Some(CodeInterpreterSessionStatus::Ready));
    assert!(
        matches!(expired, Err(Error::SessionEnded)),
        "expected SessionEnded after the timeout, got {expired:?}"
    );
}

/// The ref of the first snapshot line that contains `text`, such as `e18`.
fn ref_of(snapshot: &str, text: &str) -> Option<String> {
    snapshot
        .lines()
        .find(|line| line.contains(text))
        .and_then(|line| line.split("[ref=").nth(1))
        .and_then(|rest| rest.split(']').next())
        .map(str::to_owned)
}

/// Navigate, snapshot, click a ref, go back, and stop. Then AWS must not report READY.
#[tokio::test]
#[ignore = "live AWS: set RIG_AGENTCORE_LIVE=1 and AWS credentials"]
async fn browser_navigates_clicks_goes_back_and_stops() {
    if !should_run() {
        return;
    }
    let browser = Browser::from_env()
        .await
        .session_timeout(Duration::from_secs(300));

    let page = browser
        .navigate("https://example.com")
        .await
        .expect("navigate");
    assert_eq!(page.title, "Example Domain");
    let Some(link) = ref_of(&page.snapshot, "Learn more") else {
        let _ = browser.close().await;
        panic!("no ref for the link; snapshot was:\n{}", page.snapshot);
    };
    let session = browser.session_id().await.expect("a session is running");

    let clicked = browser.click(&link).await.expect("click the link");
    assert_ne!(
        clicked.url, "https://example.com/",
        "the click did not navigate"
    );
    println!("after click: {} | {}", clicked.url, clicked.title);

    let back = browser.back().await.expect("back");
    assert_eq!(back.url, "https://example.com/");

    // A stale ref from before the navigation must be refused by the browser tools, not sent.
    assert!(matches!(
        browser.click("e99999").await,
        Err(BrowserError::UnknownRef(_))
    ));

    browser.close().await.expect("close");
    assert!(browser.session_id().await.is_none());

    let config = aws_config::load_defaults(BehaviorVersion::latest()).await;
    let client = aws_sdk_bedrockagentcore::Client::new(&config);
    let status = client
        .get_browser_session()
        .browser_identifier(DEFAULT_BROWSER)
        .session_id(&session)
        .send()
        .await
        .ok()
        .and_then(|out| out.status().cloned());
    println!("final status: {status:?}");
    assert_ne!(status, Some(BrowserSessionStatus::Ready));
}

/// A 60-second session: a call after its timeout must say the session ended.
#[tokio::test]
#[ignore = "live AWS: set RIG_AGENTCORE_LIVE=1 and AWS credentials"]
async fn browser_session_expiry_is_reported() {
    if !should_run() {
        return;
    }
    let browser = Browser::from_env()
        .await
        .session_timeout(Duration::from_secs(60));
    browser
        .navigate("https://example.com")
        .await
        .expect("navigate");
    let session = browser.session_id().await.expect("a session is running");
    tokio::time::sleep(Duration::from_secs(75)).await;
    let expired = browser.snapshot().await;
    println!("after expiry: {expired:?}");
    let _ = browser.close().await;

    let config = aws_config::load_defaults(BehaviorVersion::latest()).await;
    let client = aws_sdk_bedrockagentcore::Client::new(&config);
    let status = client
        .get_browser_session()
        .browser_identifier(DEFAULT_BROWSER)
        .session_id(&session)
        .send()
        .await
        .ok()
        .and_then(|out| out.status().cloned());
    println!("final status: {status:?}");
    assert_ne!(status, Some(BrowserSessionStatus::Ready));
    assert!(
        matches!(expired, Err(BrowserError::SessionEnded)),
        "expected SessionEnded after the timeout, got {expired:?}"
    );
}
