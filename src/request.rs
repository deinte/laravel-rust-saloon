use std::any::{Any, type_name};
use std::sync::Arc;
use std::time::Duration;

use laravel::http::Method;

use crate::{
    Authenticator, Body, BoxError, Cacheable, Config, Error, HasRateLimits, Headers, MiddlewarePipeline, NullConnector,
    PendingRequest, Plugin, Query, RequestProperties, Response, Result, SendRequest, SendsRequests as _, UrlParameters,
};

/// One endpoint of an API: its method, its path, and the data it sends.
///
/// Only [`method`](Self::method) and [`resolve_endpoint`](Self::resolve_endpoint) are required. The request's headers,
/// query, body, and other options add to its [`Connector`](crate::Connector)'s, and replace those with the same name.
///
/// ```
/// use saloon::{Body, Method, Request};
/// use serde_json::json;
///
/// struct CreateServer { name: String }
///
/// impl Request for CreateServer {
///     fn method(&self) -> Method {
///         Method::POST
///     }
///
///     fn resolve_endpoint(&self) -> String {
///         "/servers".to_owned()
///     }
///
///     fn default_body(&self) -> Option<Body> {
///         Some(Body::json(json!({ "name": self.name })))
///     }
/// }
/// ```
pub trait Request: Any + Send + Sync {
    /// The HTTP method.
    fn method(&self) -> Method;

    /// The path, relative to the connector's base URL, or a whole URL to use instead of it.
    ///
    /// The path is sent as it is. For a segment that comes from user input, use a `{name}` placeholder and give its
    /// value in [`url_parameters`](Self::url_parameters).
    fn resolve_endpoint(&self) -> String;

    /// Values for the `{name}` placeholders in the endpoint and the connector's base URL.
    ///
    /// Laravel's client fills them in, as its
    /// [`url_parameters`](laravel::http::client::PendingRequest::url_parameters) describes. Each value is encoded as
    /// one path segment, so it can't change the path. A `{+name}` placeholder keeps the slashes in its value. The
    /// request fails with [`Error::Invalid`] when a placeholder has no value, or when a segment is empty, `.`, or `..`.
    ///
    /// Without any values, braces in the URL are left alone.
    ///
    /// ```
    /// use saloon::{Method, Request, UrlParameters};
    ///
    /// struct SubmitSitemap { site: String, sitemap: String }
    ///
    /// impl Request for SubmitSitemap {
    ///     fn method(&self) -> Method {
    ///         Method::PUT
    ///     }
    ///
    ///     fn resolve_endpoint(&self) -> String {
    ///         "/sites/{site}/sitemaps/{sitemap}".to_owned()
    ///     }
    ///
    ///     fn url_parameters(&self) -> UrlParameters {
    ///         UrlParameters::from([("site", &self.site), ("sitemap", &self.sitemap)])
    ///     }
    /// }
    /// ```
    fn url_parameters(&self) -> UrlParameters {
        UrlParameters::new()
    }

    /// The request's headers.
    fn default_headers(&self) -> Headers {
        Headers::new()
    }

    /// The request's query parameters.
    fn default_query(&self) -> Query {
        Query::new()
    }

    /// The request's body.
    fn default_body(&self) -> Option<Body> {
        None
    }

    /// Options for sending the request.
    fn default_config(&self) -> Config {
        Config::new()
    }

    /// The request's authenticator, which replaces its connector's.
    fn default_auth(&self) -> Option<Box<dyn Authenticator>> {
        None
    }

    /// How long to wait before sending the request.
    fn default_delay(&self) -> Option<Duration> {
        None
    }

    /// The request's plugins.
    fn plugins(&self) -> Vec<Box<dyn Plugin>> {
        Vec::new()
    }

    /// Add middleware, which runs after the connector's.
    fn middleware(&self, middleware: &mut MiddlewarePipeline) {
        let _ = middleware;
    }

    /// Change the request after its defaults and authentication are applied.
    ///
    /// # Errors
    ///
    /// An error stops the request, and the caller receives it.
    fn boot(&self, pending: &mut PendingRequest) -> Result<()> {
        let _ = pending;
        Ok(())
    }

    /// How many times to try the request. See [`Connector::tries`](crate::Connector::tries).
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

    /// Whether to try again after this error. See [`Connector::handle_retry`](crate::Connector::handle_retry).
    fn handle_retry(&self, error: &Error, properties: &mut RequestProperties) -> bool {
        let _ = (error, properties);
        true
    }

    /// Whether a response failed, or `None` to decide by its status.
    fn has_request_failed(&self, response: &Response) -> Option<bool> {
        let _ = response;
        None
    }

    /// The error for a failed response, or `None` for its connector's.
    fn get_request_exception(&self, response: &Response) -> Option<BoxError> {
        let _ = response;
        None
    }

    /// Whether [`Response::throw`] returns an error for this response.
    fn should_throw_request_exception(&self, response: &Response) -> bool {
        response.failed()
    }

    /// Cache the response, by returning `Some(self)` from a request that implements [`Cacheable`].
    fn caching(&self) -> Option<&dyn Cacheable> {
        None
    }

    /// Limit how many of these requests are sent, by returning `Some(self)` from a request that implements
    /// [`HasRateLimits`].
    fn rate_limits(&self) -> Option<&dyn HasRateLimits> {
        None
    }

    /// The request's type name, which identifies it in cache keys, rate limits, and errors.
    fn class_name(&self) -> &'static str {
        type_name::<Self>()
    }
}

/// A request that turns its response into a data object.
///
/// ```
/// use saloon::{CreatesDtoFromResponse, Method, Request, Response, Result};
///
/// #[derive(serde::Deserialize)]
/// struct User { login: String }
///
/// struct GetUser(String);
///
/// impl Request for GetUser {
///     fn method(&self) -> Method { Method::GET }
///     fn resolve_endpoint(&self) -> String { format!("/users/{}", self.0) }
/// }
///
/// impl CreatesDtoFromResponse for GetUser {
///     type Dto = User;
///
///     fn create_dto_from_response(&self, response: &Response) -> Result<User> {
///         response.json()
///     }
/// }
/// ```
pub trait CreatesDtoFromResponse: Request {
    /// The data object.
    type Dto;

    /// Create the data object.
    ///
    /// # Errors
    ///
    /// Fails when the response doesn't hold the expected data.
    fn create_dto_from_response(&self, response: &Response) -> Result<Self::Dto>;
}

/// A request that needs no connector, because its endpoint is a whole URL.
///
/// ```no_run
/// use saloon::{Method, Request, SoloRequest};
///
/// struct GetStatus;
///
/// impl Request for GetStatus {
///     fn method(&self) -> Method { Method::GET }
///     fn resolve_endpoint(&self) -> String { "https://status.example.com/api".to_owned() }
/// }
///
/// impl SoloRequest for GetStatus {}
///
/// # async fn example() -> saloon::Result<()> {
/// let response = GetStatus.send().await?;
/// # Ok(()) }
/// ```
pub trait SoloRequest: Request + Sized {
    /// Send the request.
    fn send(self) -> SendRequest<Self> {
        NullConnector.send(self)
    }
}

/// What a connector can send: any [`Request`], or an `Arc<dyn Request>` for requests of different types in one list.
pub trait IntoRequest {
    /// Share the request, so its response can refer to it.
    fn into_request(self) -> Arc<dyn Request>;
}

impl<R: Request> IntoRequest for R {
    fn into_request(self) -> Arc<dyn Request> {
        Arc::new(self)
    }
}

impl IntoRequest for Arc<dyn Request> {
    fn into_request(self) -> Arc<dyn Request> {
        self
    }
}
