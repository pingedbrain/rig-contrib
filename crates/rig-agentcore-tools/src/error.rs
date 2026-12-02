//! Errors from the code interpreter and its tools.

/// A boxed error from the AWS SDK, kept as a source and never shown to the model.
pub(crate) type BoxError = Box<dyn std::error::Error + Send + Sync + 'static>;

/// A source error that is only a message, for a timeout or a refusal this crate detects itself.
pub(crate) fn text_error(message: &str) -> BoxError {
    Box::new(std::io::Error::other(message.to_owned()))
}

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
    /// A builder setting is outside its range. The message names the setting.
    #[error("{0}")]
    InvalidInput(String),
    /// The code did not finish within the execution timeout. The session keeps
    /// running, so its files and variables stay until the next call or the end.
    #[error("the code did not finish within {0:?}")]
    ExecutionTimeout(std::time::Duration),
}

/// What went wrong with a browser session or one of its tools.
///
/// As with [`Error`], the tools send only the `Display` text to the model. The
/// AWS or socket error behind a variant is kept as its source for the host.
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum BrowserError {
    /// The browser session could not be started.
    #[error("could not start a browser session")]
    Start(#[source] BoxError),
    /// The connection to the browser's automation stream failed or was refused.
    #[error("could not connect to the browser")]
    Connect(#[source] BoxError),
    /// The browser answered with an error, or did not answer in time.
    #[error("the browser reported an error: {0}")]
    Protocol(String),
    /// The session stopped or timed out. Its pages and cookies are gone; the
    /// next call starts a new session.
    #[error(
        "The browser session ended; its pages and cookies are gone. Navigate again to start a new session."
    )]
    SessionEnded,
    /// The session could not be stopped.
    #[error("could not stop the browser session")]
    Stop(#[source] BoxError),
    /// The session timeout is outside AWS's range of 1 to 28,800 whole seconds.
    /// Holds the rounded-up number of seconds that was rejected.
    #[error("the session timeout must be from 1 to 28800 seconds, got {0}")]
    Timeout(u64),
    /// The viewport is outside AWS's range of 800 to 1920 pixels wide and 600 to 1080 high.
    #[error("the viewport must be 800 to 1920 pixels wide and 600 to 1080 pixels high")]
    Viewport,
    /// An argument is not allowed, for example a text longer than 10,000 characters.
    #[error("{0}")]
    InvalidInput(String),
    /// The URL policy refuses the address. The message gives the reason, not the address.
    #[error("the URL is not allowed: {0}")]
    UrlNotAllowed(String),
    /// The ref was not in the latest snapshot. Holds the ref as given.
    #[error("unknown element ref {0}; take a new snapshot and use a ref from it")]
    UnknownRef(String),
    /// The element of a ref from the latest snapshot is gone from the page.
    #[error("the element is no longer on the page; take a new snapshot")]
    StaleRef,
    /// The element has no box on the screen, so it cannot be clicked.
    #[error("the element is not visible, so it cannot be clicked")]
    NotVisible,
    /// The page did not load: the browser gave this network error.
    #[error("the page did not load: {0}")]
    LoadFailed(String),
    /// There is no earlier page in the history to go back to.
    #[error("there is no earlier page in the history")]
    NoHistory,
}
