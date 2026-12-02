//! Error types for the fetch and search tools.

use rig_core::tool::{ToolErrorKind, ToolExecutionError};

use crate::guard::BlockedRange;

/// An error from [`WebFetch`](crate::WebFetch) or [`WebSearch`](crate::WebSearch).
///
/// Messages never contain API keys. They name the URL host or the policy
/// that refused a request, and they do not include page content.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum WebError {
    /// The URL could not be parsed or has no host.
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    /// The URL uses a scheme other than `http` or `https`.
    #[error("scheme `{0}` is not allowed; use http or https")]
    Scheme(String),
    /// The URL carries a user name or password.
    #[error("URLs with a user name or password are refused")]
    Credentials,
    /// The search query is empty or only spaces.
    #[error("the search query is empty")]
    EmptyQuery,
    /// The host is on the deny list, or is not on the allow list.
    #[error("host `{0}` is refused by the host policy")]
    HostDenied(String),
    /// The host, or an address it resolves to, is in a range the SSRF guard blocks.
    #[error("`{host}` is refused: it is or resolves to a {range} address", range = .range.name())]
    Blocked {
        /// The host or IP literal that was refused.
        host: String,
        /// The blocked range the address falls in.
        range: BlockedRange,
    },
    /// The host name did not resolve to any address.
    #[error("DNS lookup for `{0}` returned no addresses")]
    Dns(String),
    /// A redirect had no usable `Location` header.
    #[error("redirect without a usable Location header")]
    BadRedirect,
    /// The redirect chain was longer than the configured limit.
    #[error("too many redirects (limit {0})")]
    TooManyRedirects(usize),
    /// The response has a content type that is not on the allow list.
    #[error("content type `{0}` is not allowed")]
    ContentType(String),
    /// The request did not finish in time.
    #[error("request timed out")]
    Timeout,
    /// The HTTP request failed on the network or in the protocol.
    #[error("HTTP request failed: {0}")]
    Http(#[source] reqwest::Error),
    /// The HTTP client could not be built from the configuration.
    #[error("could not build the HTTP client: {0}")]
    Client(#[source] reqwest::Error),
    /// The HTML extraction or Markdown conversion failed, or its task did not finish.
    #[error("HTML extraction failed")]
    Extract,
    /// A search provider failed.
    #[error(transparent)]
    Search(#[from] SearchError),
}

impl WebError {
    /// Maps the error to the kind Rig reports to the model.
    pub(crate) fn kind(&self) -> ToolErrorKind {
        match self {
            Self::InvalidUrl(_) | Self::Scheme(_) | Self::Credentials | Self::EmptyQuery => {
                ToolErrorKind::InvalidArgs
            }
            Self::HostDenied(_) | Self::Blocked { .. } => ToolErrorKind::PermissionDenied,
            Self::Dns(_) | Self::Http(_) | Self::BadRedirect => ToolErrorKind::Network,
            Self::Timeout => ToolErrorKind::Timeout,
            Self::Search(_) => ToolErrorKind::Provider,
            Self::TooManyRedirects(_) | Self::ContentType(_) | Self::Extract | Self::Client(_) => {
                ToolErrorKind::Other
            }
        }
    }

    /// The error Rig shows the model. Policy refusals are marked as refusals.
    pub(crate) fn into_tool_error(self) -> ToolExecutionError {
        let kind = self.kind();
        let message = self.to_string();
        match kind {
            ToolErrorKind::PermissionDenied => ToolExecutionError::refused(message),
            _ => ToolExecutionError::new(kind, message),
        }
    }
}

/// An error from a search provider.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SearchError {
    /// The provider's API key or base URL is not set in the environment.
    #[error("environment variable {0} is not set")]
    MissingKey(&'static str),
    /// The provider's base URL is not a valid http or https URL.
    #[error("invalid base URL for {provider}")]
    InvalidBaseUrl {
        /// The provider name.
        provider: &'static str,
    },
    /// The base URL carries a user name or password. Keys go in headers, never
    /// in the URL, so such a URL is refused.
    #[error("the base URL for {provider} must not contain a user name or password")]
    BaseUrlCredentials {
        /// The provider name.
        provider: &'static str,
    },
    /// The request to the provider failed.
    #[error("{provider} request failed: {source}")]
    Request {
        /// The provider name.
        provider: &'static str,
        /// The transport error. Its text holds no key: keys go in headers.
        #[source]
        source: reqwest::Error,
    },
    /// The provider answered with an error status. The body is not echoed.
    #[error("{provider} answered with HTTP status {status}")]
    Status {
        /// The provider name.
        provider: &'static str,
        /// The HTTP status code.
        status: u16,
    },
    /// The provider's answer did not have the expected shape.
    #[error("{provider} answer could not be read")]
    Decode {
        /// The provider name.
        provider: &'static str,
    },
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use rig_core::tool::ToolErrorKind;

    use super::{SearchError, WebError};
    use crate::guard::BlockedRange;

    fn reqwest_error() -> reqwest::Error {
        reqwest::Client::new()
            .get("http://[::1")
            .build()
            .expect_err("a malformed URL fails to build")
    }

    #[test]
    fn every_variant_maps_to_the_kind_the_model_sees() {
        let cases = [
            (WebError::InvalidUrl("x".into()), ToolErrorKind::InvalidArgs),
            (WebError::Scheme("ftp".into()), ToolErrorKind::InvalidArgs),
            (WebError::Credentials, ToolErrorKind::InvalidArgs),
            (WebError::EmptyQuery, ToolErrorKind::InvalidArgs),
            (
                WebError::HostDenied("h".into()),
                ToolErrorKind::PermissionDenied,
            ),
            (
                WebError::Blocked {
                    host: "h".into(),
                    range: BlockedRange::Loopback,
                },
                ToolErrorKind::PermissionDenied,
            ),
            (WebError::Dns("h".into()), ToolErrorKind::Network),
            (WebError::Http(reqwest_error()), ToolErrorKind::Network),
            (WebError::BadRedirect, ToolErrorKind::Network),
            (WebError::Client(reqwest_error()), ToolErrorKind::Other),
            (WebError::TooManyRedirects(5), ToolErrorKind::Other),
            (
                WebError::ContentType("image/png".into()),
                ToolErrorKind::Other,
            ),
            (WebError::Timeout, ToolErrorKind::Timeout),
            (WebError::Extract, ToolErrorKind::Other),
            (
                WebError::Search(SearchError::MissingKey("TAVILY_API_KEY")),
                ToolErrorKind::Provider,
            ),
            (
                WebError::Search(SearchError::InvalidBaseUrl {
                    provider: "SearXNG",
                }),
                ToolErrorKind::Provider,
            ),
            (
                WebError::Search(SearchError::BaseUrlCredentials {
                    provider: "SearXNG",
                }),
                ToolErrorKind::Provider,
            ),
            (
                WebError::Search(SearchError::Request {
                    provider: "Tavily",
                    source: reqwest_error(),
                }),
                ToolErrorKind::Provider,
            ),
            (
                WebError::Search(SearchError::Status {
                    provider: "Tavily",
                    status: 500,
                }),
                ToolErrorKind::Provider,
            ),
            (
                WebError::Search(SearchError::Decode { provider: "Brave" }),
                ToolErrorKind::Provider,
            ),
        ];
        for (error, expected) in cases {
            let shown = error.to_string();
            assert_eq!(error.into_tool_error().kind(), expected, "{shown}");
        }
    }
}
