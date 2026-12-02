//! The README's Experiment flow on a small support dataset: a target, a
//! judge, evaluators, a threshold and two sinks (Markdown on stdout, JUnit
//! under `target/evals/`). Cases without a reference answer or trajectory
//! score N/A for the evaluators that need one.
//!
//! ```sh
//! # No key: a scripted target and a scripted judge. These are test mocks, not
//! # models: replace `scripted_target` and `scripted_judge` with real ones.
//! cargo run -p rig-evals --example evals
//!
//! # Live: an agent and a judge on OpenRouter. Both variables are needed; the
//! # key is read from OPENROUTER_API_KEY and never printed.
//! OPENROUTER_API_KEY=... OPENROUTER_MODEL=deepseek/deepseek-chat \
//!     cargo run -p rig-evals --example evals
//!
//! # Live on OpenCode Go instead: RIG_MODEL=opencode-go/<model>, with the key in
//! # OPENCODE_GO_API_KEY (or OPENCODE_API_KEY), never printed.
//! RIG_MODEL=opencode-go/glm-5.3 OPENCODE_GO_API_KEY=... \
//!     cargo run -p rig-evals --example evals
//! ```
//!
//! The report goes to stdout; the mode and the JUnit path go to stderr. The
//! JUnit path is relative to the directory `cargo run` is started in (not the
//! package), so it lands in `./target/evals/` there. The exit code is the
//! report's: 1 when an evaluator misses its threshold.
//!
//! A live run leaves out the `equals` evaluator. It compares the answer byte
//! for byte with `expected`, so a model's free-text answer never passes it. The
//! judge grades the live answers against the rubric instead. The scripted run
//! keeps `equals`.

use std::error::Error;

use rig_agent::AgentBuilder;
use rig_agent::tool::{Tool, ToolContext};
use rig_core::providers::openai::OpenAI;
use rig_core::providers::{opencode, openrouter};
use rig_core::test_utils::{MockCompletionModel, MockTurn};
use rig_evals::evaluators::TrajectoryMode;
use rig_evals::{
    Case, Dataset, Experiment, JunitFile, LlmJudge, Markdown, Report, Target, TargetError,
    TargetOutput, ToolCall, evaluators, target_fn,
};
use serde::Deserialize;
use serde_json::{Value, json};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const DATASET: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/evals/support.jsonl");
const JUNIT: &str = "target/evals/junit.xml";
const RUBRIC: &str = "Is the answer polite, correct and on topic?";
/// The live agent's preamble. The judge checks each answer against the case's
/// expected answer and assertions, so the live agent is given the facts those
/// cases state, and the apology the `refund` assertion asks for. The scripted
/// answers already state them.
const LIVE_PREAMBLE: &str = "You are the support desk. Use the tools to look up and refund orders. \
    Store hours are 9 to 5, Monday to Friday. To cancel a subscription, open Settings, \
    then Billing. Apologize when an order arrived broken.";

/// Where the agent and the judge get their answers.
enum Backend {
    /// Scripted answers and verdicts, no network.
    Scripted,
    /// Agents on an OpenRouter model.
    Live { client: OpenAI, model: String },
}

impl Backend {
    /// `RIG_MODEL=opencode-go/<model>` picks OpenCode Go. Otherwise live only
    /// when both `OPENROUTER_MODEL` and `OPENROUTER_API_KEY` are set.
    fn from_env() -> Result<Self> {
        if let Ok(model) = std::env::var("RIG_MODEL")
            && let Some(name) = model.strip_prefix("opencode-go/")
        {
            if name.is_empty() {
                return Err("RIG_MODEL is opencode-go/ with no model name".into());
            }
            let key = std::env::var("OPENCODE_GO_API_KEY")
                .or_else(|_| std::env::var("OPENCODE_API_KEY"))?;
            return Ok(Self::Live {
                client: opencode::go_new(key),
                model: name.to_owned(),
            });
        }
        let model = std::env::var("OPENROUTER_MODEL").unwrap_or_default();
        let key = std::env::var("OPENROUTER_API_KEY").unwrap_or_default();
        match (model.is_empty(), key.is_empty()) {
            (false, false) => Ok(Self::Live {
                client: openrouter::from_env()?,
                model,
            }),
            (true, true) => Ok(Self::Scripted),
            _ => {
                eprintln!(
                    "note: set both OPENROUTER_MODEL and OPENROUTER_API_KEY for a live run; using scripted models"
                );
                Ok(Self::Scripted)
            }
        }
    }
}

#[derive(Deserialize)]
struct OrderArgs {
    id: u64,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct DeskError(String);

/// The order desk's tools, for the live agent.
struct LookupOrder;

impl Tool for LookupOrder {
    const NAME: &'static str = "lookup_order";
    type Error = DeskError;
    type Args = OrderArgs;
    type Output = String;

    fn description(&self) -> String {
        "Look up an order by its number.".to_owned()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {"id": {"type": "integer", "description": "The order number"}},
            "required": ["id"],
        })
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: OrderArgs,
    ) -> std::result::Result<String, DeskError> {
        Ok(format!(
            "Order {} arrived broken and is eligible for a refund.",
            args.id
        ))
    }
}

struct Refund;

impl Tool for Refund {
    const NAME: &'static str = "refund";
    type Error = DeskError;
    type Args = OrderArgs;
    type Output = String;

    fn description(&self) -> String {
        "Issue a refund for an order by its number.".to_owned()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {"id": {"type": "integer", "description": "The order number"}},
            "required": ["id"],
        })
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: OrderArgs,
    ) -> std::result::Result<String, DeskError> {
        Ok(format!("Refund issued for order {}.", args.id))
    }
}

/// Answers each case of `support.jsonl` as a scripted agent would. The
/// multi-turn case (`refund-followup`) gets its last turn's answer.
fn scripted_target() -> impl Target {
    target_fn(|case: Case| async move {
        let output = match case.id.as_str() {
            "refund" => {
                TargetOutput::new("A refund was issued for order 7.").with_tool_calls(vec![
                    ToolCall::new("lookup_order", json!({"id": 7})),
                    ToolCall::new("refund", json!({"id": 7})),
                ])
            }
            "hours" => TargetOutput::new("We are open 9 to 5, Monday to Friday."),
            "greeting" => TargetOutput::new("Hello! How can I help?"),
            "refund-followup" => TargetOutput::new("A refund was issued for order 7.")
                .with_tool_calls(vec![ToolCall::new("refund", json!({"id": 7}))]),
            "order9" => TargetOutput::new("Order 9 has shipped.")
                .with_tool_calls(vec![ToolCall::new("lookup_order", json!({"id": 9}))]),
            "cancel" => TargetOutput::new("Cancel under Settings, then Billing."),
            other => return Err(TargetError::from(format!("no scripted answer for {other}"))),
        };
        Ok::<_, TargetError>(output)
    })
}

/// One verdict per trial of `cases` cases: the judge runs once per trial.
fn scripted_judge(cases: usize) -> LlmJudge {
    let verdicts = (0..cases)
        .map(|_| MockTurn::text(r#"{"score": 0.9, "reasoning": "Polite, correct and on topic."}"#));
    let agent = AgentBuilder::new(MockCompletionModel::from_turns(verdicts)).build();
    LlmJudge::new(agent, RUBRIC).threshold(0.7)
}

/// The experiment, for any target and judge. `exact` adds the `equals`
/// evaluator, which only scripted answers can pass.
fn experiment(target: impl Target + 'static, judge: LlmJudge, exact: bool) -> Result<Experiment> {
    let mut experiment = Experiment::new("support-bot")
        .dataset(Dataset::load(DATASET)?)
        .target(target);
    if exact {
        // Not applicable where a case has no expected answer.
        experiment = experiment.evaluator(evaluators::equals().not_applicable_without_reference());
    }
    Ok(experiment
        // Not applicable where a case has no expected trajectory.
        .evaluator(
            evaluators::trajectory(TrajectoryMode::InOrder).not_applicable_without_reference(),
        )
        .evaluator(evaluators::no_error())
        .evaluator(judge)
        .concurrency(1)
        .sink(JunitFile::new(JUNIT))
        .sink(Markdown::stdout()))
}

async fn run(backend: Backend) -> Result<Report> {
    match backend {
        Backend::Scripted => {
            eprintln!("mode: scripted (no key)");
            let cases = Dataset::load(DATASET)?.cases.len();
            Ok(experiment(scripted_target(), scripted_judge(cases), true)?
                .run()
                .await?)
        }
        Backend::Live { client, model } => {
            eprintln!("mode: live, model {model}");
            let agent = AgentBuilder::new(client.completion(&model))
                .preamble(LIVE_PREAMBLE)
                .tool(LookupOrder)
                .tool(Refund)
                .default_max_turns(4)
                .build();
            // goal_success reads every turn of a multi-turn case; the rubric judge
            // sees only the final answer, which cannot show an earlier apology.
            let judge =
                LlmJudge::goal_success(AgentBuilder::new(client.completion(&model)).build())
                    .threshold(0.7);
            // Free-text answers: no `equals`, see the header.
            Ok(experiment(agent, judge, false)?.run().await?)
        }
    }
}

/// Whether every trial errored (the target failed, or the judge failed on it),
/// rather than getting a verdict. A rate limit (429) looks like this.
fn all_trials_errored(report: &Report) -> bool {
    !report.trials.is_empty()
        && report.trials.iter().all(|result| {
            result.trial.error.is_some()
                || result
                    .scores
                    .iter()
                    .any(|score| score.label.as_deref() == Some("error"))
        })
}

#[tokio::main]
async fn main() -> Result {
    let report = run(Backend::from_env()?).await?;
    eprintln!("JUnit written to {JUNIT}");
    if !report.passed() {
        if all_trials_errored(&report) {
            eprintln!(
                "hint: every trial errored, so the provider may be rate-limiting (429); wait and run again, or lower Experiment::concurrency"
            );
        }
        std::process::exit(1);
    }
    Ok(())
}
