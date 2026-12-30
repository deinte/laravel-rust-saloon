use std::collections::HashSet;
use std::fmt;
use std::future::ready;
use std::pin::Pin;
use std::sync::Arc;

use crate::{Error, FatalRequestError, PendingRequest, Response, Result};

pub(crate) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Asynchronous middleware that runs before a request is sent.
///
/// For middleware that doesn't wait for anything, pass a closure to [`MiddlewarePipeline::on_request`].
///
/// ```
/// use saloon::{PendingRequest, RequestMiddleware, Result};
///
/// struct AddToken;
///
/// impl RequestMiddleware for AddToken {
///     async fn handle(&self, pending: &mut PendingRequest) -> Result<()> {
///         let token: Option<String> = laravel::cache::get("api-token").await?;
///         pending.headers.add("x-token", token.unwrap_or_default());
///         Ok(())
///     }
/// }
/// ```
pub trait RequestMiddleware: Send + Sync + 'static {
    /// Inspect or change the request.
    ///
    /// # Errors
    ///
    /// An error stops the request, and the caller receives it.
    fn handle(&self, pending: &mut PendingRequest) -> impl Future<Output = Result<()>> + Send;
}

/// Asynchronous middleware that runs after a response arrives.
///
/// For middleware that doesn't wait for anything, pass a closure to [`MiddlewarePipeline::on_response`].
pub trait ResponseMiddleware: Send + Sync + 'static {
    /// Inspect or replace the response.
    ///
    /// # Errors
    ///
    /// The caller receives the error instead of the response.
    fn handle(&self, response: Response) -> impl Future<Output = Result<Response>> + Send;
}

trait DynRequestMiddleware: Send + Sync {
    fn handle<'a>(&'a self, pending: &'a mut PendingRequest) -> BoxFuture<'a, Result<()>>;
}

impl<M: RequestMiddleware> DynRequestMiddleware for M {
    fn handle<'a>(&'a self, pending: &'a mut PendingRequest) -> BoxFuture<'a, Result<()>> {
        Box::pin(RequestMiddleware::handle(self, pending))
    }
}

trait DynResponseMiddleware: Send + Sync {
    fn handle(&self, response: Response) -> BoxFuture<'_, Result<Response>>;
}

impl<M: ResponseMiddleware> DynResponseMiddleware for M {
    fn handle(&self, response: Response) -> BoxFuture<'_, Result<Response>> {
        Box::pin(ResponseMiddleware::handle(self, response))
    }
}

struct Closure<F>(F);

impl<F: Fn(&mut PendingRequest) -> Result<()> + Send + Sync + 'static> RequestMiddleware for Closure<F> {
    fn handle(&self, pending: &mut PendingRequest) -> impl Future<Output = Result<()>> + Send {
        ready((self.0)(pending))
    }
}

impl<F: Fn(Response) -> Result<Response> + Send + Sync + 'static> ResponseMiddleware for Closure<F> {
    fn handle(&self, response: Response) -> impl Future<Output = Result<Response>> + Send {
        ready((self.0)(response))
    }
}

/// Where a pipe runs in its pipeline. Pipes without an order run in between, in the order they were added.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipeOrder {
    /// Before the pipes without an order. In the request pipeline, this is also before the response cache is read and
    /// the rate limits are counted, so what these pipes change is part of the cache key.
    First,
    /// After the pipes without an order.
    Last,
}

/// The middleware of a connector, request, or single send, in three pipelines: request, response, and fatal.
///
/// The connector's pipes run before the request's.
///
/// ```
/// use saloon::{MiddlewarePipeline, PipeOrder};
///
/// let mut middleware = MiddlewarePipeline::new();
/// middleware
///     .on_request(|pending| {
///         pending.headers.add("x-trace", "abc");
///         Ok(())
///     })
///     .name("trace")
///     .order(PipeOrder::First);
/// middleware.on_response(|response| response.throw());
/// ```
#[derive(Clone, Default)]
pub struct MiddlewarePipeline {
    request: Pipeline<dyn DynRequestMiddleware>,
    response: Pipeline<dyn DynResponseMiddleware>,
    fatal: Pipeline<dyn Fn(&FatalRequestError) + Send + Sync>,
}

impl MiddlewarePipeline {
    /// An empty pipeline.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Run a closure before the request is sent.
    pub fn on_request(
        &mut self,
        callback: impl Fn(&mut PendingRequest) -> Result<()> + Send + Sync + 'static,
    ) -> PipeOptions<'_> {
        self.request_middleware(Closure(callback))
    }

    /// Run asynchronous middleware before the request is sent.
    pub fn request_middleware(&mut self, middleware: impl RequestMiddleware) -> PipeOptions<'_> {
        self.request.pipe(Arc::new(middleware))
    }

    /// Run a closure on the response, which returns the response to continue with.
    pub fn on_response(
        &mut self,
        callback: impl Fn(Response) -> Result<Response> + Send + Sync + 'static,
    ) -> PipeOptions<'_> {
        self.response_middleware(Closure(callback))
    }

    /// Run asynchronous middleware on the response.
    pub fn response_middleware(&mut self, middleware: impl ResponseMiddleware) -> PipeOptions<'_> {
        self.response.pipe(Arc::new(middleware))
    }

    /// Run a closure when no response arrives, such as to report that a service is down.
    pub fn on_fatal_exception(
        &mut self,
        callback: impl Fn(&FatalRequestError) + Send + Sync + 'static,
    ) -> PipeOptions<'_> {
        self.fatal.pipe(Arc::new(callback))
    }

    /// Add the pipes of another pipeline after this one's.
    pub fn merge(&mut self, other: Self) -> &mut Self {
        self.request.pipes.extend(other.request.pipes);
        self.response.pipes.extend(other.response.pipes);
        self.fatal.pipes.extend(other.fatal.pipes);
        self
    }

    /// Run the request pipes that are ordered [`PipeOrder::First`].
    pub(crate) async fn execute_first_request_pipes(pending: &mut PendingRequest) -> Result<()> {
        pending.middleware.request.ensure_unique_names()?;
        for middleware in pending.middleware.request.ordered(Some(PipeOrder::First)) {
            middleware.handle(pending).await?;
        }

        Ok(())
    }

    /// Run the request pipes after the [first](Self::execute_first_request_pipes) ones.
    pub(crate) async fn execute_remaining_request_pipes(pending: &mut PendingRequest) -> Result<()> {
        let request = &pending.middleware.request;
        let pipes = [request.ordered(None), request.ordered(Some(PipeOrder::Last))];
        for middleware in pipes.into_iter().flatten() {
            middleware.handle(pending).await?;
        }

        Ok(())
    }

    pub(crate) async fn execute_response_pipeline(&self, mut response: Response) -> Result<Response> {
        for middleware in self.response.sorted()? {
            response = middleware.handle(response).await?;
        }

        Ok(response)
    }

    pub(crate) fn execute_fatal_pipeline(&self, error: &FatalRequestError) -> Result<()> {
        for callback in self.fatal.sorted()? {
            callback(error);
        }

        Ok(())
    }
}

impl fmt::Debug for MiddlewarePipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MiddlewarePipeline")
            .field("request", &self.request.pipes.len())
            .field("response", &self.response.pipes.len())
            .field("fatal", &self.fatal.pipes.len())
            .finish()
    }
}

/// Names and orders the pipe that was just added.
#[derive(Debug)]
pub struct PipeOptions<'a> {
    name: &'a mut Option<String>,
    order: &'a mut Option<PipeOrder>,
}

impl PipeOptions<'_> {
    /// Name the pipe. Sending fails with [`Error::DuplicatePipeName`] when two pipes of a pipeline share a name.
    #[expect(clippy::return_self_not_must_use, reason = "the pipe is already named")]
    pub fn name(self, name: impl Into<String>) -> Self {
        *self.name = Some(name.into());
        self
    }

    /// Run the pipe before or after the pipes without an order.
    #[expect(
        clippy::must_use_candidate,
        clippy::return_self_not_must_use,
        reason = "the pipe is already ordered"
    )]
    pub fn order(self, order: PipeOrder) -> Self {
        *self.order = Some(order);
        self
    }
}

struct Pipe<T: ?Sized> {
    callable: Arc<T>,
    name: Option<String>,
    order: Option<PipeOrder>,
}

struct Pipeline<T: ?Sized> {
    pipes: Vec<Pipe<T>>,
}

impl<T: ?Sized> Pipeline<T> {
    fn pipe(&mut self, callable: Arc<T>) -> PipeOptions<'_> {
        let pipe = self.pipes.push_mut(Pipe {
            callable,
            name: None,
            order: None,
        });

        PipeOptions {
            name: &mut pipe.name,
            order: &mut pipe.order,
        }
    }

    fn sorted(&self) -> Result<Vec<Arc<T>>> {
        self.ensure_unique_names()?;

        Ok([Some(PipeOrder::First), None, Some(PipeOrder::Last)]
            .into_iter()
            .flat_map(|order| self.ordered(order))
            .collect())
    }

    fn ordered(&self, order: Option<PipeOrder>) -> Vec<Arc<T>> {
        self.pipes
            .iter()
            .filter(|pipe| pipe.order == order)
            .map(|pipe| Arc::clone(&pipe.callable))
            .collect()
    }

    fn ensure_unique_names(&self) -> Result<()> {
        let mut names = HashSet::new();
        if let Some(name) = self
            .pipes
            .iter()
            .filter_map(|pipe| pipe.name.as_ref())
            .find(|name| !names.insert(*name))
        {
            return Err(Error::DuplicatePipeName(name.clone()));
        }

        Ok(())
    }
}

// Derived implementations would require `T` itself to implement the trait...
impl<T: ?Sized> Clone for Pipe<T> {
    fn clone(&self) -> Self {
        Self {
            callable: Arc::clone(&self.callable),
            name: self.name.clone(),
            order: self.order,
        }
    }
}

impl<T: ?Sized> Clone for Pipeline<T> {
    fn clone(&self) -> Self {
        Self {
            pipes: self.pipes.clone(),
        }
    }
}

impl<T: ?Sized> Default for Pipeline<T> {
    fn default() -> Self {
        Self { pipes: Vec::new() }
    }
}
