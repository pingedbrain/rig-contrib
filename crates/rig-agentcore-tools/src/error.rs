//! Errors from the code interpreter and its tools.

/// A boxed error from the AWS SDK, kept as a source and never shown to the model.
pub(crate) type BoxError = Box<dyn std::error::Error + Send + Sync + 'static>;

/// What went wrong with a code interpreter session.
///
/// The tools send only the `Display` text to the model. The AWS error behind a
/// variant is available through [`std::error::Error::source`] for the host.
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The session could not be started.
    #[error("could not start a code interpreter session")]
    Start(#[source] BoxError),
    /// The code or command could not be sent to the session.
    #[error("could not send the request to the code interpreter session")]
    Invoke(#[source] BoxError),
    /// Reading the session's answer failed.
    #[error("could not read the code interpreter result")]
    Stream(#[source] BoxError),
    /// The session stopped or timed out. The next call starts a new one, and
    /// files and variables from the old session are gone.
    #[error("the code interpreter session has ended; the next call starts a new session")]
    SessionEnded,
    /// The answer ended without a result.
    #[error("the code interpreter returned no result")]
    NoResult,
    /// The session could not be stopped.
    #[error("could not stop the code interpreter session")]
    Stop(#[source] BoxError),
    /// The session timeout is outside AWS's range of 1 to 28,800 whole seconds.
    /// Holds the rounded-up number of seconds that was rejected.
    #[error("the session timeout must be from 1 to 28800 seconds, got {0}")]
    Timeout(u64),
}
