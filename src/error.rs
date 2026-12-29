use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use laravel::http::{StatusCode, client};

use crate::{PendingRequest, Response};

/// Any error, as other crates return it.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// A result whose error is an [`Error`] unless another is given.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Why a request failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// No response arrived, such as when the host can't be reached or the request timed out.
    #[error(transparent)]
    Fatal(Box<FatalRequestError>),
    /// The response failed, as [`Response::throw`] decides.
    #[error(transparent)]
    Request(Box<RequestError>),
    /// Laravel's client refused to send the request, such as for an invalid header or a URL placeholder without a value.
    #[error(transparent)]
    Invalid(client::Error),
    /// The base URL and endpoint don't make a valid URL.
    #[error("the request's URL isn't valid: {0}")]
    Url(#[from] url::ParseError),
    /// The body can't be sent.
    #[error("{0}")]
    Body(String),
    /// The response's body can't be decoded.
    #[error("the response's body can't be decoded: {0}")]
    Decode(#[from] serde_json::Error),
    /// The [`RequiresAuth`](crate::RequiresAuth) plugin found no authenticator.
    #[error("the `{0}` request requires authentication")]
    MissingAuthenticator(&'static str),
    /// Two pipes of a middleware pipeline have the same name.
    #[error("the `{0}` pipe already exists on the pipeline")]
    DuplicatePipeName(String),
    /// A rate limit doesn't allow the request.
    #[error(transparent)]
    RateLimitReached(#[from] RateLimitReachedError),
    /// A connector's or request's rate limits aren't valid.
    #[error("{0}")]
    Limit(String),
    /// The paginator can't continue.
    #[error("{0}")]
    Pagination(String),
    /// The OAuth2 configuration, state, or token isn't valid.
    #[error("{0}")]
    OAuth(String),
    /// The mock client has no response for the request.
    #[error("no mock response was found for the request {0}")]
    NoMockResponseFound(String),
    /// A fixture is missing or can't be used.
    #[error("the fixture `{name}` can't be used: {reason}")]
    Fixture {
        /// The fixture's name.
        name: String,
        /// What is wrong with it.
        reason: String,
    },
    /// Another error, such as one from the cache or from middleware.
    #[error(transparent)]
    Other(BoxError),
}

impl Error {
    /// Wrap an error from your own middleware or plugin.
    pub fn other(error: impl Into<BoxError>) -> Self {
        Self::Other(error.into())
    }

    /// The response of a request that failed with one.
    #[must_use]
    pub fn response(&self) -> Option<&Response> {
        match self {
            Self::Request(error) => Some(error.response()),
            _ => None,
        }
    }

    /// The request that was sent, when it failed with a response or without one.
    #[must_use]
    pub fn pending_request(&self) -> Option<&PendingRequest> {
        match self {
            Self::Fatal(error) => Some(error.pending_request()),
            Self::Request(error) => Some(error.response().pending_request()),
            _ => None,
        }
    }

    /// The status of a request that failed with a response.
    #[must_use]
    pub fn status(&self) -> Option<StatusCode> {
        self.response().map(Response::status)
    }
}

impl From<laravel::Error> for Error {
    fn from(error: laravel::Error) -> Self {
        Self::other(error)
    }
}

/// A request that got no response. Saloon PHP calls it `FatalRequestException`.
#[derive(Debug)]
pub struct FatalRequestError {
    source: BoxError,
    pending_request: Arc<PendingRequest>,
}

impl FatalRequestError {
    pub(crate) fn new(source: impl Into<BoxError>, pending_request: Arc<PendingRequest>) -> Self {
        Self {
            source: source.into(),
            pending_request,
        }
    }

    /// The request that failed.
    #[must_use]
    pub fn pending_request(&self) -> &PendingRequest {
        &self.pending_request
    }
}

impl fmt::Display for FatalRequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.source.fmt(f)
    }
}

impl std::error::Error for FatalRequestError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&*self.source)
    }
}

impl From<FatalRequestError> for Error {
    fn from(error: FatalRequestError) -> Self {
        Self::Fatal(Box::new(error))
    }
}

/// The longest part of a response's body that an error message shows, in characters.
const MAX_BODY_LENGTH: usize = 2_000;

/// A response that failed. Saloon PHP calls it `RequestException`.
///
/// Its [`source`](std::error::Error::source) is the error from
/// [`get_request_exception`](crate::Request::get_request_exception), if the request or connector returned one.
#[derive(Debug)]
pub struct RequestError {
    response: Response,
    source: Option<BoxError>,
}

impl RequestError {
    pub(crate) fn new(response: Response, source: Option<BoxError>) -> Self {
        Self { response, source }
    }

    /// The response that failed.
    #[must_use]
    pub fn response(&self) -> &Response {
        &self.response
    }

    /// The response that failed, by value.
    #[must_use]
    pub fn into_response(self) -> Response {
        self.response
    }

    /// The response's status.
    #[must_use]
    pub fn status(&self) -> StatusCode {
        self.response.status()
    }
}

impl fmt::Display for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(source) = &self.source {
            return source.fmt(f);
        }
        let status = self.status();
        let reason = status.canonical_reason().unwrap_or("Unknown Status");
        let body: String = self.response.body().chars().take(MAX_BODY_LENGTH).collect();

        write!(f, "{reason} ({}) Response: {body}", status.as_u16())
    }
}

impl std::error::Error for RequestError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|source| source as _)
    }
}

impl From<RequestError> for Error {
    fn from(error: RequestError) -> Self {
        Self::Request(Box::new(error))
    }
}

/// A rate limit that doesn't allow another request yet. Saloon PHP calls it `RateLimitReachedException`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Request Rate Limit Reached (Name: {limit})")]
pub struct RateLimitReachedError {
    limit: String,
    retry_after: Duration,
}

impl RateLimitReachedError {
    pub(crate) fn new(limit: String, retry_after: Duration) -> Self {
        Self { limit, retry_after }
    }

    /// The name of the limit.
    #[must_use]
    pub fn limit(&self) -> &str {
        &self.limit
    }

    /// How long until the limit allows another request.
    #[must_use]
    pub fn retry_after(&self) -> Duration {
        self.retry_after
    }
}
