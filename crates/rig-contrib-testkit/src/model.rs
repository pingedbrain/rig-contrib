//! Scripted mock model turns, for `rig_core::test_utils::MockCompletionModel`.

use rig_core::test_utils::{MockCompletionModel, MockStreamEvent};

/// One assistant turn that streams `chunks` as text, then finishes.
pub fn text_turn(chunks: &[&str]) -> Vec<MockStreamEvent> {
    chunks
        .iter()
        .map(|chunk| MockStreamEvent::text(*chunk))
        .chain([MockStreamEvent::final_response_with_default_usage()])
        .collect()
}

/// A mock model with one scripted turn per entry of `turns`; each turn streams
/// its chunks as text.
pub fn scripted_model(turns: &[&[&str]]) -> MockCompletionModel {
    MockCompletionModel::from_stream_turns(turns.iter().map(|chunks| text_turn(chunks)))
}
