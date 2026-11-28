//! Argument completion: what a completer is asked, and the boxed error it may return.

use std::collections::HashMap;
use std::sync::Arc;

/// The error a completer returns, boxed. It is logged by kind only and never
/// sent to the client.
pub(crate) type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// The function a server calls for `completion/complete`.
pub(crate) type Completer =
    Arc<dyn Fn(&CompletionRequest) -> Result<Vec<String>, BoxError> + Send + Sync>;

/// What a client asks completions for.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CompletionTarget {
    /// An argument of the prompt with this name.
    Prompt(String),
    /// A variable of the resource template with this URI template.
    Resource(String),
}

/// One `completion/complete` request, as a completer sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CompletionRequest {
    /// The prompt or resource template the argument belongs to.
    pub target: CompletionTarget,
    /// The name of the argument being completed.
    pub argument: String,
    /// What the client has typed for the argument so far.
    pub value: String,
    /// The arguments the client has already resolved, by name. Empty when the
    /// client sent no context.
    pub context: HashMap<String, String>,
}
