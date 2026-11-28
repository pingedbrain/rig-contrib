//! pass@k and pass^k over repetitions: exact values for a run with mixed
//! outcomes, and the single-repetition case, which equals the pass rate.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rig_evals::{Case, Dataset, Experiment, Report, TargetError, evaluators, target_fn};

/// Three cases. Each answers "good" for its first `passes[i]` runs and
/// "bad" after that.
fn mixed(passes: [usize; 3], repetitions: usize) -> Experiment {
    let ids = ["c0", "c1", "c2"];
    let dataset: Dataset = ids.iter().map(|id| Case::new(*id, "question")).collect();
    let calls: Arc<[AtomicUsize; 3]> = Arc::new([0_usize, 0, 0].map(AtomicUsize::new));
    Experiment::new("pass-at-k")
        .dataset(dataset)
        .target(target_fn(move |case: Case| {
            let index = ids.iter().position(|id| *id == case.id).unwrap_or(0);
            let call = calls
                .get(index)
                .map_or(0, |count| count.fetch_add(1, Ordering::SeqCst));
            let answer = if call < passes.get(index).copied().unwrap_or(0) {
                "good"
            } else {
                "bad"
            };
            async move { Ok::<_, TargetError>(answer) }
        }))
        .evaluator(evaluators::contains("good"))
        .repetitions(repetitions)
}

fn assert_close(actual: Option<f64>, expected: f64) {
    let actual = actual.expect("defined");
    assert!(
        (actual - expected).abs() < 1e-9,
        "{actual} is not {expected}"
    );
}

async fn run(passes: [usize; 3], repetitions: usize) -> Report {
    mixed(passes, repetitions).run().await.expect("runs")
}

#[tokio::test]
async fn mixed_outcomes_give_exact_pass_at_k_and_pass_hat_k() {
    // Passes per case out of 3 runs: 3, 2 and 1.
    let report = run([3, 2, 1], 3).await;
    assert_eq!(report.repetitions, 3);

    // k = 1: both are the mean pass share, (1 + 2/3 + 1/3) / 3.
    assert_close(report.pass_at_k("contains", 1), 2.0 / 3.0);
    assert_close(report.pass_hat_k("contains", 1), 2.0 / 3.0);
    // k = 2: pass@2 is (1 + 1 + 2/3) / 3 and pass^2 is (1 + 1/3 + 0) / 3.
    assert_close(report.pass_at_k("contains", 2), 8.0 / 9.0);
    assert_close(report.pass_hat_k("contains", 2), 4.0 / 9.0);
    // k = 3 (the default): pass@3 is the share of cases with any pass, and
    // pass^3 is the share with all three passed.
    assert_close(report.pass_at_k("contains", 3), 1.0);
    assert_close(report.pass_hat_k("contains", 3), 1.0 / 3.0);

    let markdown = report.to_markdown();
    assert!(
        markdown.contains(
            "| Evaluator | Pass rate | pass@k | pass^k | Min pass rate | Mean | Passed | Result |"
        ),
        "{markdown}"
    );
    assert!(
        markdown.contains("| contains | 67% | 100% | 33% | 100% | 0.67 | 6/9 | FAIL |"),
        "{markdown}"
    );

    let summary = report.summary.first().expect("one evaluator");
    assert_eq!(summary.pass_at_k, report.pass_at_k("contains", 3));
    assert_eq!(summary.pass_hat_k, report.pass_hat_k("contains", 3));
    assert_eq!(report.pass_at_k("missing", 1), None);
    assert_eq!(report.pass_at_k("contains", 0), None);
    assert_eq!(report.pass_at_k("contains", 4), None);
}

#[tokio::test]
async fn one_repetition_gives_the_pass_rate() {
    // Cases pass, fail and pass: 2 of 3.
    let report = run([1, 0, 1], 1).await;
    let rate = report.pass_rate("contains").expect("evaluator");
    assert_close(Some(rate), 2.0 / 3.0);
    let summary = report.summary.first().expect("one evaluator");
    assert_eq!(summary.pass_at_k, Some(rate));
    assert_eq!(summary.pass_hat_k, Some(rate));
    assert!(
        report
            .to_markdown()
            .contains("| Evaluator | Pass rate | Min pass rate |")
    );
}
