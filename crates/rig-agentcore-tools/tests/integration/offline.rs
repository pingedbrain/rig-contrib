//! Checks that need no AWS: the tool definitions and the errors raised before any call.

use std::time::Duration;

use aws_config::{BehaviorVersion, Region, SdkConfig};
use rig_agentcore_tools::{CodeInterpreter, Error, ExecuteCode, ExecuteCommand, Language};
use rig_core::tool::Tool;

fn config() -> SdkConfig {
    SdkConfig::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new("us-east-1"))
        .build()
}

#[test]
fn execute_code_schema_lists_the_three_languages() {
    let tool = ExecuteCode::new(CodeInterpreter::new(&config()));
    assert_eq!(<ExecuteCode as Tool>::NAME, "execute_code");
    let schema = tool.parameters().to_string();
    for language in ["python", "javascript", "typescript"] {
        assert!(schema.contains(language), "schema lacks {language}");
    }
    assert!(schema.contains("\"code\""));
}

#[test]
fn execute_command_schema_takes_a_command() {
    let tool = ExecuteCommand::new(CodeInterpreter::new(&config()));
    assert_eq!(<ExecuteCommand as Tool>::NAME, "execute_command");
    assert!(tool.parameters().to_string().contains("\"command\""));
}

#[tokio::test]
async fn a_timeout_above_aws_limit_fails_before_any_call() {
    let interpreter = CodeInterpreter::new(&config()).session_timeout(Duration::from_secs(28_801));
    let error = interpreter
        .execute(Language::Python, "print(1)")
        .await
        .expect_err("the timeout does not fit");
    assert!(matches!(error, Error::Timeout(_)), "got {error:?}");
    assert!(interpreter.session_id().await.is_none());
    // Closing with no session is a no-op, with no AWS call.
    interpreter.close().await.expect("close without a session");
}

#[tokio::test]
async fn a_zero_timeout_fails_before_any_call() {
    let interpreter = CodeInterpreter::new(&config()).session_timeout(Duration::ZERO);
    let error = interpreter
        .execute_command("ls")
        .await
        .expect_err("zero is below AWS's minimum");
    assert!(matches!(error, Error::Timeout(0)), "got {error:?}");
}
