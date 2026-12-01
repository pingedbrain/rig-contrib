//! Live AWS checks against the system interpreter. Each test runs one session
//! and stops it before it ends. Off unless `RIG_AGENTCORE_LIVE=1`.

use std::time::Duration;

use aws_config::BehaviorVersion;
use aws_sdk_bedrockagentcore::types::CodeInterpreterSessionStatus;
use rig_agentcore_tools::{CodeInterpreter, DEFAULT_IDENTIFIER, Language};

fn enabled() -> bool {
    std::env::var("RIG_AGENTCORE_LIVE").is_ok_and(|value| value == "1")
}

#[tokio::test]
#[ignore = "live AWS: set RIG_AGENTCORE_LIVE=1 and AWS credentials"]
async fn one_session_runs_python_javascript_and_keeps_state() {
    if !enabled() {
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
