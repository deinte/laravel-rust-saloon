use std::fmt;
use std::num::NonZeroUsize;

use laravel::stream::{self, StreamExt};

use crate::{Error, IntoRequest, MockClient, Response, Result, SendsRequests};

type ResponseHandler = Box<dyn Fn(&Response, usize) + Send + Sync>;
type ExceptionHandler = Box<dyn Fn(&Error, usize) + Send + Sync>;

const DEFAULT_CONCURRENCY: NonZeroUsize = NonZeroUsize::new(5).unwrap();

/// Sends several requests with one connector, a few at a time.
///
/// The requests may come from any iterator, which the pool only advances when it's ready to send another one. For
/// requests of different types, pass `Arc<dyn Request>` values.
///
/// ```no_run
/// # use saloon::{Connector, Method, Request, SendsRequests as _};
/// # #[derive(Clone)] struct GitHub;
/// # impl Connector for GitHub { fn resolve_base_url(&self) -> String { String::new() } }
/// # struct GetUser(&'static str);
/// # impl Request for GetUser {
/// #     fn method(&self) -> Method { Method::GET }
/// #     fn resolve_endpoint(&self) -> String { String::new() }
/// # }
/// # async fn example() {
/// let results = GitHub
///     .pool(["taylorotwell", "sammyjo20"].map(GetUser))
///     .concurrency(10)
///     .with_exception_handler(|error, index| eprintln!("Request {index} failed: {error}"))
///     .send()
///     .await;
/// # }
/// ```
#[must_use = "a pool sends nothing until `send` is awaited"]
pub struct Pool<C, I> {
    connector: C,
    requests: I,
    concurrency: NonZeroUsize,
    response_handler: Option<ResponseHandler>,
    exception_handler: Option<ExceptionHandler>,
    mock_client: Option<MockClient>,
}

impl<C, I> Pool<C, I>
where
    C: SendsRequests,
    I: IntoIterator<Item: IntoRequest>,
{
    pub(crate) fn new(connector: C, requests: I) -> Self {
        Self {
            connector,
            requests,
            concurrency: DEFAULT_CONCURRENCY,
            response_handler: None,
            exception_handler: None,
            mock_client: None,
        }
    }

    /// Send at most this many requests at the same time. The default is 5.
    ///
    /// # Panics
    ///
    /// Panics when `concurrency` is zero.
    #[track_caller]
    pub fn concurrency(mut self, concurrency: usize) -> Self {
        self.concurrency = NonZeroUsize::new(concurrency).expect("a pool must send at least one request at a time");
        self
    }

    /// Call this with each response and its request's position as soon as the response arrives.
    pub fn with_response_handler(mut self, handler: impl Fn(&Response, usize) + Send + Sync + 'static) -> Self {
        self.response_handler = Some(Box::new(handler));
        self
    }

    /// Call this with each error and its request's position as soon as the request fails.
    pub fn with_exception_handler(mut self, handler: impl Fn(&Error, usize) + Send + Sync + 'static) -> Self {
        self.exception_handler = Some(Box::new(handler));
        self
    }

    /// Answer the requests with a mock client.
    pub fn with_mock_client(mut self, mock_client: &MockClient) -> Self {
        self.mock_client = Some(mock_client.clone());
        self
    }

    /// Send the requests, and return their results in the requests' order.
    ///
    /// A failed request doesn't stop the others. A response that [throws](Response::throw) is an error.
    pub async fn send(self) -> Vec<Result<Response>> {
        let sends = self.requests.into_iter().enumerate().map(|(index, request)| {
            let mut send = self.connector.send(request);
            if let Some(mock_client) = &self.mock_client {
                send = send.with_mock_client(mock_client);
            }
            let send = send.erase();

            async move { (index, send.execute_and_throw().await) }
        });

        let mut sending = stream::iter(sends).buffer_unordered(self.concurrency.get());
        let mut results = Vec::new();
        while let Some((index, result)) = sending.next().await {
            match (&result, &self.response_handler, &self.exception_handler) {
                (Ok(response), Some(handler), _) => handler(response, index),
                (Err(error), _, Some(handler)) => handler(error, index),
                _ => {}
            }
            results.push((index, result));
        }
        results.sort_unstable_by_key(|(index, _)| *index);

        results.into_iter().map(|(_, result)| result).collect()
    }
}

impl<C, I> fmt::Debug for Pool<C, I> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pool")
            .field("concurrency", &self.concurrency)
            .finish_non_exhaustive()
    }
}
