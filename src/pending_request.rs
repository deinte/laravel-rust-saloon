use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use laravel::http::{Method, client};
use url::Url;

use crate::mock::{FakedBy, MockClient, MockResponse};
use crate::{
    Authenticator, Body, Config, Connector, Error, Headers, MiddlewarePipeline, Query, Request, Result, UrlParameters,
};

/// Properties for one send, which add to the connector's and request's.
///
/// [`handle_retry`](crate::Request::handle_retry) changes them for the next try.
#[derive(Clone, Default)]
#[non_exhaustive]
pub struct RequestProperties {
    /// The headers.
    pub headers: Headers,
    /// The query parameters.
    pub query: Query,
    /// The options for sending.
    pub config: Config,
    /// The body, which merges with the request's.
    pub body: Option<Body>,
    /// How long to wait before sending.
    pub delay: Option<Duration>,
    /// The middleware, which runs after the request's.
    pub middleware: MiddlewarePipeline,
    pub(crate) authenticator: Option<Arc<dyn Authenticator>>,
}

impl RequestProperties {
    /// Use this authenticator instead of the request's and connector's.
    pub fn authenticate(&mut self, authenticator: impl Authenticator + 'static) -> &mut Self {
        self.authenticator = Some(Arc::new(authenticator));
        self
    }
}

impl fmt::Debug for RequestProperties {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestProperties")
            .field("headers", &self.headers)
            .field("query", &self.query)
            .field("config", &self.config)
            .field("body", &self.body)
            .field("delay", &self.delay)
            .field("middleware", &self.middleware)
            .field("authenticated", &self.authenticator.is_some())
            .finish()
    }
}

/// A request with its connector's and its own defaults applied, which plugins, authenticators, and middleware change
/// before it's sent.
#[non_exhaustive]
pub struct PendingRequest {
    /// The HTTP method.
    pub method: Method,
    /// The URL, with its placeholders filled in, and without [`query`](Self::query).
    pub url: String,
    /// The headers.
    pub headers: Headers,
    /// The query parameters.
    pub query: Query,
    /// The options for sending.
    pub config: Config,
    /// The body.
    pub body: Option<Body>,
    /// How long to wait before sending.
    pub delay: Option<Duration>,
    /// The middleware.
    pub middleware: MiddlewarePipeline,
    connector: Arc<dyn Connector>,
    request: Arc<dyn Request>,
    authenticator: Option<Arc<dyn Authenticator>>,
    pub(crate) mock_client: Option<MockClient>,
    pub(crate) fake_response: Option<(MockResponse, FakedBy)>,
}

impl PendingRequest {
    pub(crate) fn new(
        connector: &Arc<dyn Connector>,
        request: &Arc<dyn Request>,
        properties: RequestProperties,
        mock_client: Option<MockClient>,
    ) -> Result<Self> {
        let authenticator = properties
            .authenticator
            .or_else(|| request.default_auth().map(Arc::from))
            .or_else(|| connector.default_auth().map(Arc::from));
        let mut pending = Self {
            method: request.method(),
            url: fill(
                join(&connector.resolve_base_url(), &request.resolve_endpoint()),
                &request.url_parameters(),
            )?,
            headers: Headers::new(),
            query: Query::new(),
            config: Config::new(),
            body: None,
            delay: None,
            middleware: MiddlewarePipeline::new(),
            connector: Arc::clone(connector),
            request: Arc::clone(request),
            authenticator,
            mock_client,
            fake_response: None,
        };

        for plugin in connector.plugins().into_iter().chain(request.plugins()) {
            plugin.boot(&mut pending)?;
        }

        pending.headers.merge(connector.default_headers());
        pending.headers.merge(request.default_headers());
        pending.headers.merge(properties.headers);

        pending.query.merge(connector.default_query());
        pending.query.merge(request.default_query());
        pending.query.merge(properties.query);

        pending.config.merge(connector.default_config());
        pending.config.merge(request.default_config());
        pending.config.merge(properties.config);

        connector.middleware(&mut pending.middleware);
        request.middleware(&mut pending.middleware);
        pending.middleware.merge(properties.middleware);

        for body in [connector.default_body(), request.default_body(), properties.body]
            .into_iter()
            .flatten()
        {
            pending.body = Some(match pending.body.take() {
                Some(base) => base.merge(body)?,
                None => body,
            });
        }
        if let Some(content_type) = pending.body.as_ref().and_then(Body::content_type)
            && pending.headers.get("content-type").is_none()
        {
            pending.headers.add("content-type", content_type);
        }

        pending.delay = properties
            .delay
            .or_else(|| request.default_delay())
            .or_else(|| connector.default_delay());

        if let Some(authenticator) = pending.authenticator.clone() {
            authenticator.set(&mut pending)?;
        }

        connector.boot(&mut pending)?;
        request.boot(&mut pending)?;

        Ok(pending)
    }

    /// The connector.
    #[must_use]
    pub fn connector(&self) -> &dyn Connector {
        &*self.connector
    }

    /// The request.
    #[must_use]
    pub fn request(&self) -> &dyn Request {
        &*self.request
    }

    /// The authenticator, if the request has one.
    #[must_use]
    pub fn authenticator(&self) -> Option<&dyn Authenticator> {
        self.authenticator.as_deref()
    }

    /// Apply another authenticator's credentials, such as from middleware.
    ///
    /// # Errors
    ///
    /// Fails when the authenticator does.
    pub fn authenticate(&mut self, authenticator: impl Authenticator + 'static) -> Result<()> {
        let authenticator: Arc<dyn Authenticator> = Arc::new(authenticator);
        self.authenticator = Some(Arc::clone(&authenticator));

        authenticator.set(self)
    }

    /// Answer the request with this response instead of sending it.
    pub fn set_fake_response(&mut self, response: MockResponse) {
        self.fake_response = Some((response, FakedBy::Mock));
    }

    /// The whole URL, with the query parameters. They replace parameters with the same name in the endpoint.
    ///
    /// # Errors
    ///
    /// Fails when the URL isn't valid.
    pub fn uri(&self) -> Result<Url> {
        let mut uri = Url::parse(&self.url)?;
        if self.query.is_empty() {
            return Ok(uri);
        }

        let mut query = Query::new();
        for (name, value) in uri.query_pairs() {
            query.append(name, value);
        }
        query.merge(self.query.clone());
        uri.query_pairs_mut().clear().extend_pairs(query.iter());

        Ok(uri)
    }
}

impl fmt::Debug for PendingRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingRequest")
            .field("connector", &self.connector.class_name())
            .field("request", &self.request.class_name())
            .field("method", &self.method)
            .field("headers", &self.headers)
            .field("query", &self.query)
            .field("config", &self.config)
            .field("body", &self.body)
            .field("delay", &self.delay)
            .field("middleware", &self.middleware)
            .finish_non_exhaustive()
    }
}

/// Join a base URL and an endpoint with one slash. An endpoint that is a whole URL replaces the base URL.
pub(crate) fn join(base_url: &str, endpoint: &str) -> String {
    if endpoint.starts_with("https://") || endpoint.starts_with("http://") {
        return endpoint.to_owned();
    }

    let base_url = base_url.trim_end_matches(['/', ' ']);
    match endpoint.trim_start_matches(['/', ' ']) {
        "" if endpoint.is_empty() => base_url.to_owned(),
        endpoint => format!("{base_url}/{endpoint}"),
    }
}

/// Fill a URL's placeholders with Laravel's client, which only expands them as part of a request.
fn fill(url: String, parameters: &UrlParameters) -> Result<String> {
    if parameters.is_empty() {
        return Ok(url);
    }
    let http = client::PendingRequest::new()
        .get(url)
        .url_parameters(parameters.iter().collect::<Vec<_>>());

    Ok(http.url().map_err(Error::Invalid)?.into())
}
