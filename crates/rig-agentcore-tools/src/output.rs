//! The result of one run, mapped from the streamed answer of AgentCore.

use aws_sdk_bedrockagentcore::types::CodeInterpreterResult;
use serde::Serialize;

/// What one run printed and how it ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ExecutionOutput {
    /// Standard output. Cut to `max_output_chars` characters, with a marker.
    pub stdout: String,
    /// Standard error, cut the same way as `stdout`.
    pub stderr: String,
    /// The exit code of the run, when AgentCore reports one.
    pub exit_code: Option<i32>,
    /// True when AgentCore flagged the run as failed, or the exit code is not zero.
    pub is_error: bool,
    /// True when `stdout` or `stderr` was cut.
    pub truncated: bool,
}

/// Maps the results of one invocation to one output.
///
/// Output from several results is joined in order. When a result has no
/// structured stdout, its text blocks are used instead.
pub(crate) fn from_results(results: &[CodeInterpreterResult], max_chars: usize) -> ExecutionOutput {
    let mut stdout = String::new();
    let mut stderr = String::new();
    let mut exit_code = None;
    let mut flagged = false;
    for result in results {
        let structured = result.structured_content();
        match structured.and_then(|content| content.stdout()) {
            Some(text) => stdout.push_str(text),
            None => {
                for text in result.content().iter().filter_map(|block| block.text()) {
                    stdout.push_str(text);
                }
            }
        }
        if let Some(text) = structured.and_then(|content| content.stderr()) {
            stderr.push_str(text);
        }
        if let Some(code) = structured.and_then(|content| content.exit_code()) {
            exit_code = Some(code);
        }
        flagged |= result.is_error().unwrap_or(false);
    }
    let (stdout, cut_stdout) = truncate(stdout, max_chars);
    let (stderr, cut_stderr) = truncate(stderr, max_chars);
    ExecutionOutput {
        stdout,
        stderr,
        is_error: flagged || exit_code.is_some_and(|code| code != 0),
        exit_code,
        truncated: cut_stdout || cut_stderr,
    }
}

/// Keeps the first `max_chars` characters and adds a marker when cutting.
/// The cut is always on a character boundary.
fn truncate(mut text: String, max_chars: usize) -> (String, bool) {
    match text.char_indices().nth(max_chars) {
        None => (text, false),
        Some((cut, _)) => {
            text.truncate(cut);
            text.push_str(&format!(
                "\n[truncated: output longer than {max_chars} characters]"
            ));
            (text, true)
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use aws_sdk_bedrockagentcore::types::{
        CodeInterpreterResult, ContentBlock, ContentBlockType, ToolResultStructuredContent,
    };

    use super::{ExecutionOutput, from_results};

    fn structured(stdout: &str, stderr: &str, exit_code: i32) -> CodeInterpreterResult {
        CodeInterpreterResult::builder()
            .content(text_block(""))
            .structured_content(
                ToolResultStructuredContent::builder()
                    .stdout(stdout)
                    .stderr(stderr)
                    .exit_code(exit_code)
                    .build(),
            )
            .build()
            .expect("result")
    }

    fn text_block(text: &str) -> ContentBlock {
        ContentBlock::builder()
            .r#type(ContentBlockType::Text)
            .text(text)
            .build()
            .expect("block")
    }

    fn text_only(text: &str) -> CodeInterpreterResult {
        CodeInterpreterResult::builder()
            .content(text_block(text))
            .build()
            .expect("result")
    }

    #[test]
    fn maps_structured_stdout_stderr_and_exit_code() {
        let out = from_results(&[structured("3\n", "warn\n", 0)], 100);
        assert_eq!(
            out,
            ExecutionOutput {
                stdout: "3\n".into(),
                stderr: "warn\n".into(),
                exit_code: Some(0),
                is_error: false,
                truncated: false,
            }
        );
    }

    #[test]
    fn falls_back_to_text_blocks_for_stdout() {
        let out = from_results(&[text_only("hello")], 100);
        assert_eq!(out.stdout, "hello");
        assert_eq!(out.exit_code, None);
        assert!(!out.is_error);
    }

    #[test]
    fn nonzero_exit_is_an_error() {
        let out = from_results(&[structured("", "boom", 1)], 100);
        assert!(out.is_error);
        assert_eq!(out.exit_code, Some(1));
    }

    #[test]
    fn joins_results_in_order() {
        let out = from_results(&[structured("a", "", 0), structured("b", "", 0)], 100);
        assert_eq!(out.stdout, "ab");
    }

    #[test]
    fn cuts_on_a_character_boundary_with_a_marker() {
        let long = "é".repeat(20);
        let out = from_results(&[structured(&long, "", 0)], 5);
        assert!(out.truncated);
        assert!(out.stdout.starts_with("ééééé\n[truncated"));
        assert!(out.stderr.is_empty());
    }

    #[test]
    fn short_output_is_not_marked() {
        let out = from_results(&[structured("abc", "de", 0)], 3);
        assert!(!out.truncated);
        assert_eq!(out.stdout, "abc");
    }
}
