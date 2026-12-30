use std::fmt;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use laravel::task;

use crate::cache::{CacheControl, CacheRecorder};
use crate::middleware::BoxFuture;
use crate::mock::FakedBy;
use crate::rate_limit::RateLimiter;
use crate::{
    Authenticator, Body, Connector, CreatesDtoFromResponse, Error, IntoRequest, MiddlewarePipeline, MockClient,
    PendingRequest, Pool, Request, RequestProperties, Response, Result, sender,
};

/// Sends requests with a connector. Every [`Connector`] that implements `Clone` has these methods.
///
/// ```no_run
/// # use saloon::{Connector, Method, Request};
/// # #[derive(Clone)] struct GitHub;
/// # impl Connector for GitHub { fn resolve_base_url(&self) -> String { String::new() } }
/// # struct GetUser(&'static str);
/// # impl Request for GetUser {
/// #     fn method(&self) -> Method { Method::GET }
/// #     fn resolve_endpoint(&self) -> String { String::new() }
/// # }
/// use saloon::SendsRequests as _;
///
/// # async fn example() -> saloon::Result<()> {
/// let response = GitHub.send(GetUser("taylorotwell")).await?;
/// # Ok(()) }
/// ```
pub trait SendsRequests: Connector + Clone {
    /// Start sending a request. Set options for this send on the returned value, then await it.
    fn send<R: IntoRequest>(&self, request: R) -> SendRequest<R> {
        SendRequest {
            connector: Arc::new(self.clone()),
            request: request.into_request(),
            properties: RequestProperties::default(),
            mock_client: MockClient::current(),
            retry: RetryOptions::default(),
            cache: CacheControl::default(),
            type_of_request: PhantomData,
        }
    }

    /// Send a request right away in a task of its own, and return a [`Promise`] of its response.
    ///
    /// The promise is rejected when the response [throws](Response::throw).
    ///
    /// # Panics
    ///
    /// Panics outside an application context, as [`laravel::task::spawn`] does.
    #[track_caller]
    fn send_async<R: IntoRequest>(&self, request: R) -> Promise {
        self.send(request).spawn()
    }

    /// Send several requests at the same time. See [`Pool`].
    fn pool<I>(&self, requests: I) -> Pool<Self, I>
    where
        I: IntoIterator<Item: IntoRequest>,
    {
        Pool::new(self.clone(), requests)
    }

    /// Apply the connector's and request's defaults without sending the request, such as to inspect it.
    ///
    /// # Errors
    ///
    /// Fails when a plugin, authenticator, or `boot` method does, or when the bodies can't merge.
    fn create_pending_request<R: IntoRequest>(&self, request: R) -> Result<PendingRequest> {
        self.send(request).create_pending_request()
    }
}

impl<C: Connector + Clone> SendsRequests for C {}

type HandleRetry = Arc<dyn Fn(&Error, &mut RequestProperties) -> bool + Send + Sync>;

#[derive(Clone, Default)]
struct RetryOptions {
    tries: Option<u32>,
    interval: Option<Duration>,
    use_exponential_backoff: Option<bool>,
    throw_on_max_tries: Option<bool>,
    handle_retry: Option<HandleRetry>,
}

/// A request that is about to be sent. Await it to send it.
///
/// Its options apply to this send only, and replace the request's and connector's.
///
/// ```no_run
/// # use saloon::{Connector, Method, Request, SendsRequests as _, TokenAuthenticator};
/// # #[derive(Clone)] struct GitHub;
/// # impl Connector for GitHub { fn resolve_base_url(&self) -> String { String::new() } }
/// # struct GetUser(&'static str);
/// # impl Request for GetUser {
/// #     fn method(&self) -> Method { Method::GET }
/// #     fn resolve_endpoint(&self) -> String { String::new() }
/// # }
/// # async fn example() -> saloon::Result<()> {
/// let response = GitHub
///     .send(GetUser("taylorotwell"))
///     .authenticate(TokenAuthenticator::new("secret"))
///     .with_header("x-trace", "abc")
///     .tries(3)
///     .await?;
/// # Ok(()) }
/// ```
#[must_use = "a request isn't sent until it's awaited"]
pub struct SendRequest<R> {
    connector: Arc<dyn Connector>,
    request: Arc<dyn Request>,
    properties: RequestProperties,
    mock_client: Option<MockClient>,
    retry: RetryOptions,
    cache: CacheControl,
    type_of_request: PhantomData<fn() -> R>,
}

impl<R> SendRequest<R> {
    /// Authenticate with this authenticator instead of the request's or connector's.
    pub fn authenticate(mut self, authenticator: impl Authenticator + 'static) -> Self {
        self.properties.authenticate(authenticator);
        self
    }

    /// Add a header.
    pub fn with_header(mut self, name: impl Into<String>, value: impl ToString) -> Self {
        self.properties.headers.add(name, value);
        self
    }

    /// Add a query parameter.
    pub fn with_query(mut self, name: impl Into<String>, value: impl ToString) -> Self {
        self.properties.query.add(name, value);
        self
    }

    /// Merge a body with the request's.
    pub fn with_body(mut self, body: Body) -> Self {
        self.properties.body = Some(body);
        self
    }

    /// Wait this long before sending.
    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.properties.delay = Some(delay);
        self
    }

    /// Wait at most this long for the response.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.properties.config = self.properties.config.timeout(timeout);
        self
    }

    /// Add middleware, which runs after the request's.
    pub fn with_middleware(mut self, configure: impl FnOnce(&mut MiddlewarePipeline)) -> Self {
        configure(&mut self.properties.middleware);
        self
    }

    /// Answer the request with a mock client.
    pub fn with_mock_client(mut self, mock_client: &MockClient) -> Self {
        self.mock_client = Some(mock_client.clone());
        self
    }

    /// Try the request up to this many times. See [`Connector::tries`].
    pub fn tries(mut self, tries: u32) -> Self {
        self.retry.tries = Some(tries);
        self
    }

    /// Wait this long between tries.
    pub fn retry_interval(mut self, interval: Duration) -> Self {
        self.retry.interval = Some(interval);
        self
    }

    /// Double the interval after each try.
    pub fn use_exponential_backoff(mut self, enabled: bool) -> Self {
        self.retry.use_exponential_backoff = Some(enabled);
        self
    }

    /// Return an error, rather than the failed response, once every try failed.
    pub fn throw_on_max_tries(mut self, throw: bool) -> Self {
        self.retry.throw_on_max_tries = Some(throw);
        self
    }

    /// Try again only when the callback returns `true`. The request's and connector's
    /// [`handle_retry`](Connector::handle_retry) must also allow it.
    pub fn handle_retry(
        mut self,
        callback: impl Fn(&Error, &mut RequestProperties) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.retry.handle_retry = Some(Arc::new(callback));
        self
    }

    /// Neither read nor write the response cache.
    pub fn disable_caching(mut self) -> Self {
        self.cache = CacheControl::Disabled;
        self
    }

    /// Send the request even when its response is cached, and cache the new response.
    pub fn invalidate_cache(mut self) -> Self {
        self.cache = CacheControl::Invalidate;
        self
    }

    /// Delete the request's response from the cache, without sending the request.
    ///
    /// # Errors
    ///
    /// Fails when neither the request nor its connector is [`Cacheable`](crate::Cacheable), or when the cache does.
    pub async fn clear_cache(self) -> Result<()> {
        let mut pending = self.create_pending_request()?;
        // These pipes may change the key...
        MiddlewarePipeline::execute_first_request_pipes(&mut pending).await?;

        crate::cache::clear(&pending).await
    }

    /// Send the request right away in a task of its own, as [`SendsRequests::send_async`] does.
    ///
    /// # Panics
    ///
    /// Panics outside an application context, as [`laravel::task::spawn`] does.
    #[track_caller]
    pub fn spawn(self) -> Promise {
        Promise(task::spawn(self.erase().execute_and_throw()))
    }

    /// Apply the connector's and request's defaults without sending the request.
    ///
    /// # Errors
    ///
    /// Fails when a plugin, authenticator, or `boot` method does, or when the bodies can't merge.
    pub fn create_pending_request(&self) -> Result<PendingRequest> {
        PendingRequest::new(
            &self.connector,
            &self.request,
            self.properties.clone(),
            self.mock_client.clone(),
        )
    }

    pub(crate) fn properties_mut(&mut self) -> &mut RequestProperties {
        &mut self.properties
    }

    /// Forget the request's type, so requests of different types have the same one.
    pub(crate) fn erase(self) -> SendRequest<Arc<dyn Request>> {
        SendRequest {
            connector: self.connector,
            request: self.request,
            properties: self.properties,
            mock_client: self.mock_client,
            retry: self.retry,
            cache: self.cache,
            type_of_request: PhantomData,
        }
    }
}

impl<R: CreatesDtoFromResponse> SendRequest<R> {
    /// Send the request and create its data object.
    ///
    /// # Errors
    ///
    /// Fails when the request does, when the response failed, or when the data object can't be created.
    pub async fn dto_or_fail(self) -> Result<R::Dto> {
        self.await?.dto_or_fail::<R>()
    }
}

impl SendRequest<Arc<dyn Request>> {
    pub(crate) async fn execute_and_throw(self) -> Result<Response> {
        self.execute().await?.throw()
    }

    async fn execute(mut self) -> Result<Response> {
        let (request, connector) = (Arc::clone(&self.request), Arc::clone(&self.connector));
        let tries = self
            .retry
            .tries
            .or_else(|| request.tries())
            .or_else(|| connector.tries())
            .unwrap_or(1);
        let throw_on_max_tries = self
            .retry
            .throw_on_max_tries
            .or_else(|| request.throw_on_max_tries())
            .or_else(|| connector.throw_on_max_tries())
            .unwrap_or(true);

        let mut attempt = 1;
        loop {
            let sent = match self.attempt().await {
                Ok(response) if tries > 1 => response.throw(),
                sent => sent,
            };
            let error = match sent {
                Err(error @ (Error::Fatal(_) | Error::Request(_))) => error,
                sent => return sent,
            };
            if let Error::Fatal(error) = &error {
                error.pending_request().middleware.execute_fatal_pipeline(error)?;
            }

            if attempt >= tries || !self.allows_retry(&error) {
                return match error {
                    Error::Request(error) if !throw_on_max_tries => Ok(error.into_response()),
                    error => Err(error),
                };
            }
            wait(self.retry_delay(attempt)).await;
            attempt += 1;
        }
    }

    fn allows_retry(&mut self, error: &Error) -> bool {
        let properties = &mut self.properties;

        self.retry
            .handle_retry
            .as_ref()
            .is_none_or(|handle_retry| handle_retry(error, properties))
            && self.request.handle_retry(error, properties)
            && self.connector.handle_retry(error, properties)
    }

    /// How long to wait after a failed attempt, counted from 1.
    fn retry_delay(&self, attempt: u32) -> Duration {
        let interval = self
            .retry
            .interval
            .or_else(|| self.request.retry_interval())
            .or_else(|| self.connector.retry_interval())
            .unwrap_or_default();
        let use_exponential_backoff = self
            .retry
            .use_exponential_backoff
            .or_else(|| self.request.use_exponential_backoff())
            .or_else(|| self.connector.use_exponential_backoff())
            .unwrap_or(false);

        if use_exponential_backoff {
            interval.saturating_mul(2_u32.saturating_pow(attempt - 1))
        } else {
            interval
        }
    }

    async fn attempt(&self) -> Result<Response> {
        let mut pending = self.create_pending_request()?;
        MiddlewarePipeline::execute_first_request_pipes(&mut pending).await?;

        let cache_recorder = CacheRecorder::for_request(&mut pending, self.cache).await?;
        // A cached response doesn't use up the API's limit, but Saloon counts a mocked one as if it were real...
        let rate_limiter = match pending.fake_response {
            Some((_, FakedBy::Cache)) => RateLimiter::default(),
            _ => RateLimiter::for_request(&pending)?,
        };
        rate_limiter.reserve().await?;
        let fixture = MockClient::determine_mock_response(&mut pending).await?;
        MiddlewarePipeline::execute_remaining_request_pipes(&mut pending).await?;
        wait(pending.delay.unwrap_or_default()).await;

        let response = sender::send(pending).await?;

        if let Some(fixture) = fixture {
            fixture.record(&response).await?;
        }
        if let Some(cache_recorder) = cache_recorder {
            cache_recorder.record(&response).await?;
        }
        rate_limiter.handle_response(&response).await?;

        let pending = response.shared_pending_request();
        pending.middleware.execute_response_pipeline(response).await
    }
}

async fn wait(duration: Duration) {
    if !duration.is_zero() {
        task::sleep(duration).await;
    }
}

impl<R> IntoFuture for SendRequest<R> {
    type Output = Result<Response>;
    type IntoFuture = BoxFuture<'static, Result<Response>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.erase().execute())
    }
}

impl<R> Clone for SendRequest<R> {
    fn clone(&self) -> Self {
        Self {
            connector: Arc::clone(&self.connector),
            request: Arc::clone(&self.request),
            properties: self.properties.clone(),
            mock_client: self.mock_client.clone(),
            retry: self.retry.clone(),
            cache: self.cache,
            type_of_request: PhantomData,
        }
    }
}

impl<R> fmt::Debug for SendRequest<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SendRequest")
            .field("connector", &self.connector.class_name())
            .field("request", &self.request.class_name())
            .field("properties", &self.properties)
            .finish_non_exhaustive()
    }
}

/// The response of a request that is already on its way, from [`SendsRequests::send_async`]. Await it for the response.
///
/// Dropping the promise doesn't cancel the request.
#[derive(Debug)]
#[must_use = "a failed request goes unnoticed unless its promise is awaited"]
pub struct Promise(tokio::task::JoinHandle<Result<Response>>);

impl Future for Promise {
    type Output = Result<Response>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx).map(|joined| match joined {
            Ok(result) => result,
            Err(error) => match error.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                Err(error) => Err(Error::other(error)),
            },
        })
    }
}
