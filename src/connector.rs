use std::any::{Any, type_name};
use std::time::Duration;

use laravel::http::client::Client;

use crate::{
    Authenticator, Body, BoxError, Cacheable, Config, Error, HasRateLimits, Headers, MiddlewarePipeline,
    PendingRequest, Plugin, Query, RequestProperties, Response, Result,
};

/// An API: its base URL, and the defaults that every request to it shares.
///
/// Only [`resolve_base_url`](Self::resolve_base_url) is required. A connector that derives `Clone` sends requests with
/// the methods of [`SendsRequests`](crate::SendsRequests).
///
/// ```
/// use saloon::{Authenticator, Connector, Headers, TokenAuthenticator};
///
/// #[derive(Clone)]
/// struct GitHub { token: String }
///
/// impl Connector for GitHub {
///     fn resolve_base_url(&self) -> String {
///         "https://api.github.com".to_owned()
///     }
///
///     fn default_headers(&self) -> Headers {
///         Headers::from([("Accept", "application/vnd.github+json")])
///     }
///
///     fn default_auth(&self) -> Option<Box<dyn Authenticator>> {
///         Some(Box::new(TokenAuthenticator::new(&self.token)))
///     }
/// }
/// ```
pub trait Connector: Any + Send + Sync {
    /// The URL that every endpoint is relative to.
    fn resolve_base_url(&self) -> String;

    /// Headers for every request.
    fn default_headers(&self) -> Headers {
        Headers::new()
    }

    /// Query parameters for every request.
    fn default_query(&self) -> Query {
        Query::new()
    }

    /// A body that merges with each request's body, which must be of the same type.
    fn default_body(&self) -> Option<Body> {
        None
    }

    /// Options for sending every request.
    fn default_config(&self) -> Config {
        Config::new()
    }

    /// The authenticator of requests without their own.
    fn default_auth(&self) -> Option<Box<dyn Authenticator>> {
        None
    }

    /// How long to wait before sending each request.
    fn default_delay(&self) -> Option<Duration> {
        None
    }

    /// The Laravel HTTP client that sends the requests, or `None` for the application's.
    ///
    /// Return a clone of a client that the connector holds, so its requests share connections:
    ///
    /// ```
    /// use std::time::Duration;
    /// use laravel::http::client::Client;
    /// use saloon::Connector;
    ///
    /// #[derive(Clone)]
    /// struct GitHub { client: Client }
    ///
    /// impl GitHub {
    ///     fn new() -> Self {
    ///         Self { client: Client::new().connect_timeout(Duration::from_secs(3)) }
    ///     }
    /// }
    ///
    /// impl Connector for GitHub {
    ///     fn resolve_base_url(&self) -> String {
    ///         "https://api.github.com".to_owned()
    ///     }
    ///
    ///     fn sender(&self) -> Option<Client> {
    ///         Some(self.client.clone())
    ///     }
    /// }
    /// ```
    fn sender(&self) -> Option<Client> {
        None
    }

    /// The plugins for every request.
    fn plugins(&self) -> Vec<Box<dyn Plugin>> {
        Vec::new()
    }

    /// Add middleware for every request.
    fn middleware(&self, middleware: &mut MiddlewarePipeline) {
        let _ = middleware;
    }

    /// Change each request after its defaults and authentication are applied.
    ///
    /// # Errors
    ///
    /// An error stops the request, and the caller receives it.
    fn boot(&self, pending: &mut PendingRequest) -> Result<()> {
        let _ = pending;
        Ok(())
    }

    /// How many times to try each request. A request that is tried more than once returns an error for a failed
    /// response, unless [`throw_on_max_tries`](Self::throw_on_max_tries) says otherwise.
    fn tries(&self) -> Option<u32> {
        None
    }

    /// How long to wait between tries.
    fn retry_interval(&self) -> Option<Duration> {
        None
    }

    /// Whether to double the interval after each try.
    fn use_exponential_backoff(&self) -> Option<bool> {
        None
    }

    /// Whether to return an error, rather than the failed response, once every try failed. Defaults to `true`.
    fn throw_on_max_tries(&self) -> Option<bool> {
        None
    }

    /// Whether to try again after this error, which is an [`Error::Fatal`] or an [`Error::Request`].
    ///
    /// Changes to `properties` apply to the next tries, such as another authenticator. The request, its connector,
    /// and the caller must all allow the retry.
    fn handle_retry(&self, error: &Error, properties: &mut RequestProperties) -> bool {
        let _ = (error, properties);
        true
    }

    /// Whether a response failed, or `None` to decide by its status.
    fn has_request_failed(&self, response: &Response) -> Option<bool> {
        let _ = response;
        None
    }

    /// The error for a failed response, or `None` for a [`RequestError`](crate::RequestError) with the status and body.
    fn get_request_exception(&self, response: &Response) -> Option<BoxError> {
        let _ = response;
        None
    }

    /// Whether [`Response::throw`] returns an error for this response.
    fn should_throw_request_exception(&self, response: &Response) -> bool {
        response.failed()
    }

    /// Cache the responses of every request, by returning `Some(self)` from a connector that implements [`Cacheable`].
    fn caching(&self) -> Option<&dyn Cacheable> {
        None
    }

    /// Limit how many requests are sent, by returning `Some(self)` from a connector that implements
    /// [`HasRateLimits`].
    fn rate_limits(&self) -> Option<&dyn HasRateLimits> {
        None
    }

    /// The connector's type name, which identifies it in rate limits.
    fn class_name(&self) -> &'static str {
        type_name::<Self>()
    }
}

/// A connector without a base URL, for a request whose endpoint is a whole URL.
#[derive(Debug, Clone, Copy)]
pub struct NullConnector;

impl Connector for NullConnector {
    fn resolve_base_url(&self) -> String {
        String::new()
    }
}
