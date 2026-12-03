//! The session slot the code interpreter and the browser share: the running
//! session behind a lock, the stop that closes it, and the stop that runs when
//! the last clone is dropped.

use std::future::Future;
use std::time::Duration;

use aws_sdk_bedrockagentcore::error::{ProvideErrorMetadata, SdkError};
use tokio::sync::Mutex;

/// A running session as a tool records it.
pub(crate) trait SessionRecord {
    /// The id AWS gave the session.
    fn session_id(&self) -> &str;
}

/// The id of the session in `slot`, or `None` when it is empty. Waits for a
/// call in progress to finish.
pub(crate) async fn current_session_id<A: SessionRecord>(
    slot: &Mutex<Option<A>>,
) -> Option<String> {
    slot.lock()
        .await
        .as_ref()
        .map(|active| active.session_id().to_owned())
}

/// Stops the session in `slot`. `call` makes the AWS stop call for the session
/// and must finish within `timeout`. The session stays in the slot when the
/// call times out or AWS refuses it, so a later close can try again. A session
/// AWS reports as gone counts as stopped. `timed_out` and `refused` build the
/// tool's own errors.
pub(crate) async fn stop_slot<A, T, E, R, Fut, Error>(
    slot: &mut Option<A>,
    timeout: Duration,
    call: impl FnOnce(&A) -> Fut,
    timed_out: impl FnOnce() -> Error,
    refused: impl FnOnce(SdkError<E, R>) -> Error,
) -> Result<(), Error>
where
    E: ProvideErrorMetadata,
    Fut: Future<Output = Result<T, SdkError<E, R>>>,
{
    let Some(active) = slot.take() else {
        return Ok(());
    };
    let call = call(&active);
    let stopped = match tokio::time::timeout(timeout, call).await {
        Ok(stopped) => stopped,
        Err(_) => {
            *slot = Some(active);
            return Err(timed_out());
        }
    };
    match stopped {
        Ok(_) => Ok(()),
        Err(error) if is_session_gone(&error) => Ok(()),
        Err(error) => {
            *slot = Some(active);
            Err(refused(error))
        }
    }
}

/// Runs `stop` on the current Tokio runtime, when there is one. Without a
/// runtime the session timeout ends the session.
pub(crate) fn spawn_stop(stop: impl Future<Output = ()> + Send + 'static) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    handle.spawn(stop);
}

/// Whether AWS says the session is gone. Three answers mean that: a missing
/// resource; a validation error saying the session "is not active", which is
/// what AWS returns for a session that timed out (seen on 2026-12-01 in
/// us-east-1); and a conflict saying the session is "already terminated", which
/// AWS returns when a stop arrives after the session ended (seen on 2026-12-01).
pub(crate) fn is_session_gone<E, R>(error: &SdkError<E, R>) -> bool
where
    E: ProvideErrorMetadata,
{
    let Some(service) = error.as_service_error() else {
        return false;
    };
    match service.code() {
        Some("ResourceNotFoundException") => true,
        Some("ValidationException") => service
            .message()
            .is_some_and(|message| message.contains("is not active")),
        Some("ConflictException") => service
            .message()
            .is_some_and(|message| message.contains("already terminated")),
        _ => false,
    }
}
