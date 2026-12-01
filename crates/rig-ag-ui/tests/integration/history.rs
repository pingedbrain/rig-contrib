//! Client-owned history: the whole conversation reaches the model, context
//! arrives as documents, and an empty run calls no model.

use anyhow::ensure;
use rig_ag_ui::AgUiServer;
use rig_agent::AgentBuilder;
use rig_core::test_utils::{MockCompletionModel, MockStreamEvent, sent_documents};
use serde_json::json;

use crate::{kinds, run, run_input, spawn};

fn text_turn(text: &str) -> Vec<MockStreamEvent> {
    vec![
        MockStreamEvent::text(text),
        MockStreamEvent::final_response_with_default_usage(),
    ]
}

#[tokio::test]
async fn earlier_messages_reach_the_model_as_history() -> anyhow::Result<()> {
    let model = MockCompletionModel::from_stream_turns([text_turn("Tomorrow too.")]);
    let agent = AgentBuilder::new(model.clone()).name("Helper").build();
    let url = spawn(AgUiServer::new(agent)).await?;

    let body = run_input(
        "run-2",
        json!([
            {"role": "user", "content": "weather?"},
            {"role": "assistant", "content": "Let me check."},
            {"role": "user", "content": "and tomorrow?"}
        ]),
    );
    let (_, events) = run(&url, &body).await?;
    ensure!(kinds(&events).last() == Some(&"RUN_FINISHED"), "{events:?}");

    let requests = model.requests();
    ensure!(
        requests.len() == 1,
        "one model call, got {}",
        requests.len()
    );
    let sent = serde_json::to_string(&requests[0].chat_history)?;
    ensure!(
        sent.contains("weather?")
            && sent.contains("Let me check.")
            && sent.contains("and tomorrow?"),
        "{sent}"
    );
    Ok(())
}

#[tokio::test]
async fn context_arrives_as_documents() -> anyhow::Result<()> {
    let model = MockCompletionModel::from_stream_turns([text_turn("Hola.")]);
    let agent = AgentBuilder::new(model.clone()).name("Helper").build();
    let url = spawn(AgUiServer::new(agent)).await?;

    let mut body = run_input("run-3", json!([{"role": "user", "content": "hi"}]));
    body["context"] = json!([{"description": "locale", "value": "es-PE"}]);
    run(&url, &body).await?;

    let requests = model.requests();
    ensure!(requests.len() == 1, "one model call");
    let documents = sent_documents(&requests[0]);
    ensure!(
        documents
            .iter()
            .any(|(id, text)| id == "locale" && text == "es-PE"),
        "{documents:?}"
    );
    Ok(())
}

#[tokio::test]
async fn empty_run_finishes_without_a_model_call() -> anyhow::Result<()> {
    let model = MockCompletionModel::from_stream_turns([text_turn("never")]);
    let agent = AgentBuilder::new(model.clone()).name("Helper").build();
    let url = spawn(AgUiServer::new(agent)).await?;

    let (_, events) = run(&url, &run_input("run-4", json!([]))).await?;
    ensure!(
        kinds(&events) == ["RUN_STARTED", "RUN_FINISHED"],
        "{events:?}"
    );
    ensure!(model.request_count() == 0, "no model call for an empty run");
    Ok(())
}
