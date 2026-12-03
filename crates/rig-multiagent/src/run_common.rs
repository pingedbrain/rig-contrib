//! The plumbing that a graph run and a swarm run share: the span a run is
//! recorded on, loading and saving its checkpoint, and the store of a nested
//! run. What differs between the two stays in `graph.rs` and `swarm.rs`.

use std::future::Future;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use tracing::Instrument;

use crate::checkpoint::{CheckpointError, Checkpoints, Saving};
use crate::node::NodeIo;

/// Run `run` inside `span`, then record how it ended on the span.
pub(crate) async fn instrumented<T, E>(
    span: tracing::Span,
    run: impl Future<Output = Result<T, E>>,
    record: fn(&tracing::Span, &Result<T, E>),
) -> Result<T, E> {
    let outcome = run.instrument(span.clone()).await;
    record(&span, &outcome);
    outcome
}

/// Where a run saves its progress: the run id, in the graph's or swarm's
/// store. A run without a run id, or a graph or swarm without a store, saves
/// nothing.
pub(crate) fn saving_for(
    checkpoints: Option<&Checkpoints>,
    run_id: Option<&str>,
) -> Option<Saving> {
    run_id
        .zip(checkpoints.cloned())
        .map(|(id, checkpoints)| Saving::new(checkpoints, id))
}

/// Where a graph or swarm that runs as a node of another run saves: in its
/// own store when it has one, else in the outer run's store under `kind`.
pub(crate) fn nested_saving(
    io: &NodeIo<'_>,
    own: Option<&Checkpoints>,
    kind: &'static str,
) -> Option<Saving> {
    io.saving().map(|saving| {
        let checkpoints = own
            .cloned()
            .unwrap_or_else(|| saving.checkpoints.with_kind(kind));
        Saving::new(checkpoints, saving.run_id.clone())
    })
}

/// The checkpoint of the run `saving` is for, if the run has one and it was
/// saved. A checkpoint that cannot be read is an error.
pub(crate) async fn load_saved<T: DeserializeOwned>(
    saving: Option<&Saving>,
) -> Result<Option<T>, CheckpointError> {
    match saving {
        Some(saving) => saving.checkpoints.load(&saving.run_id).await,
        None => Ok(None),
    }
}

/// Save a checkpoint whose failure the run survives. The failure is logged at
/// `warn` with its kind only, never with the error text, and the run goes on.
pub(crate) async fn save_or_warn<T: Serialize>(
    checkpoints: &Checkpoints,
    id: &str,
    state: &T,
    message: &'static str,
) {
    if checkpoints.save(id, state).await.is_err() {
        tracing::warn!(kind = "checkpoint", "{message}");
    }
}

/// A duration in milliseconds, saturating at `u64::MAX`.
pub(crate) fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
