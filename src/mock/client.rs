use std::any::{Any, TypeId, type_name};
use std::collections::VecDeque;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use laravel::str::Str as _;
use serde_json::Value;

use super::{FakedBy, Fixture, MockResponse};
use crate::{Connector, Error, PendingRequest, Request, Response, Result};

const FIXTURE_PATH: &str = "tests/Fixtures/Saloon";

tokio::task_local! {
    static CURRENT: MockClient;
}

/// Answers requests in tests with fake responses, and records them for assertions.
///
/// It looks for a response by the request's type, then by the connector's type, then by URL, and then takes the next
/// one of the sequence. Without any, the request fails with [`Error::NoMockResponseFound`].
///
/// Pass it to one send with [`SendRequest::with_mock_client`](crate::SendRequest::with_mock_client), or to everything
/// that a test calls with [`scope`](Self::scope). Clones share their responses and recorded requests.
///
/// ```
/// # use saloon::{Connector, Method, Request};
/// # #[derive(Clone)] struct GitHub;
/// # impl Connector for GitHub { fn resolve_base_url(&self) -> String { "https://api.github.com".into() } }
/// # struct GetUser(&'static str);
/// # impl Request for GetUser {
/// #     fn method(&self) -> Method { Method::GET }
/// #     fn resolve_endpoint(&self) -> String { format!("/users/{}", self.0) }
/// # }
/// use saloon::{MockClient, MockResponse, SendsRequests as _};
/// use serde_json::json;
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> saloon::Result<()> {
/// let mock_client = MockClient::new()
///     .with_request::<GetUser>(MockResponse::make(json!({ "login": "taylorotwell" }), 200))
///     .with_url("api.github.com/repos/*", MockResponse::make("", 404));
///
/// let response = GitHub.send(GetUser("taylorotwell")).with_mock_client(&mock_client).await?;
///
/// assert_eq!(response.json_key("login")?, Some("taylorotwell".to_owned()));
/// mock_client.assert_sent::<GetUser>();
/// # Ok(()) }
/// ```
#[derive(Clone, Default)]
#[must_use = "a mock client does nothing unless requests are sent with it"]
pub struct MockClient(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    sequence: VecDeque<Mock>,
    requests: Vec<(TypeId, Mock)>,
    connectors: Vec<(TypeId, Mock)>,
    urls: Vec<(String, Mock)>,
    fixture_path: Option<PathBuf>,
    throw_on_missing_fixtures: bool,
    recorded: Vec<Response>,
}

impl MockClient {
    /// A mock client without responses.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a response to the sequence. Each request that nothing else answers takes the next one.
    pub fn with(self, mock: impl Into<Mock>) -> Self {
        self.state().sequence.push_back(mock.into());
        self
    }

    /// Answer every request of type `R`.
    pub fn with_request<R: Request>(self, mock: impl Into<Mock>) -> Self {
        self.state().requests.push((TypeId::of::<R>(), mock.into()));
        self
    }

    /// Answer every request that a connector of type `C` sends.
    pub fn with_connector<C: Connector>(self, mock: impl Into<Mock>) -> Self {
        self.state().connectors.push((TypeId::of::<C>(), mock.into()));
        self
    }

    /// Answer every request whose URL matches, without its query parameters. The pattern may leave out the start of
    /// the URL, and `*` matches any text.
    pub fn with_url(self, pattern: impl Into<String>, mock: impl Into<Mock>) -> Self {
        self.state().urls.push((pattern.into(), mock.into()));
        self
    }

    /// Keep fixtures in this directory instead of `tests/Fixtures/Saloon`.
    pub fn fixture_path(self, path: impl Into<PathBuf>) -> Self {
        self.state().fixture_path = Some(path.into());
        self
    }

    /// Fail a request whose fixture doesn't exist instead of recording it, such as in CI.
    pub fn throw_on_missing_fixtures(self) -> Self {
        self.state().throw_on_missing_fixtures = true;
        self
    }

    /// Answer every request that `future` sends without its own mock client, however deep in the code.
    ///
    /// It reaches requests that the same task sends, and those that [`SendsRequests::send_async`] and pools send for
    /// it. A task that the code spawns another way sends real requests.
    ///
    /// [`SendsRequests::send_async`]: crate::SendsRequests::send_async
    pub async fn scope<F: Future>(&self, future: F) -> F::Output {
        CURRENT.scope(self.clone(), future).await
    }

    pub(crate) fn current() -> Option<Self> {
        CURRENT.try_with(Clone::clone).ok()
    }

    /// Give the request its mock response, or return the fixture to record its real response in.
    pub(crate) async fn determine_mock_response(pending: &mut PendingRequest) -> Result<Option<FixtureRecorder>> {
        let Some(client) = pending.mock_client.clone() else {
            return Ok(None);
        };
        if pending.fake_response.is_some() {
            return Ok(None);
        }

        let response = match client.next_mock(pending)?.resolve(pending) {
            Resolved::Response(response) => response,
            Resolved::Fixture(fixture) => {
                let (directory, throws) = {
                    let state = client.state();
                    let directory = state.fixture_path.clone().unwrap_or_else(|| FIXTURE_PATH.into());
                    (directory, state.throw_on_missing_fixtures)
                };
                let fixture = fixture.in_directory(&directory);
                match fixture.mock_response().await? {
                    Some(response) => response,
                    None if throws => return Err(fixture.error("it doesn't exist")),
                    None => return Ok(Some(FixtureRecorder { fixture, client })),
                }
            }
        };
        pending.fake_response = Some((response, FakedBy::Mock));

        Ok(None)
    }

    fn next_mock(&self, pending: &PendingRequest) -> Result<Mock> {
        let request: &dyn Any = pending.request();
        let connector: &dyn Any = pending.connector();
        let mut state = self.state();

        find(&state.requests, |id| *id == request.type_id())
            .or_else(|| find(&state.connectors, |id| *id == connector.type_id()))
            .or_else(|| find(&state.urls, |pattern| matches(pattern, &pending.url)))
            .or_else(|| state.sequence.pop_front())
            .ok_or_else(|| Error::NoMockResponseFound(format!("{} {}", pending.method, pending.url)))
    }

    pub(crate) fn record(&self, response: Response) {
        self.state().recorded.push(response);
    }

    /// The responses to every request so far, in order. Each holds its [request](Response::pending_request).
    #[must_use]
    pub fn recorded_responses(&self) -> Vec<Response> {
        self.state().recorded.clone()
    }

    /// The response to the last request.
    #[must_use]
    pub fn last_response(&self) -> Option<Response> {
        self.state().recorded.last().cloned()
    }

    /// Assert that a request of type `R` was sent.
    ///
    /// # Panics
    ///
    /// Panics when none was.
    #[track_caller]
    pub fn assert_sent<R: Request>(&self) {
        self.assert_any(&ExpectedRequest::of::<R>());
    }

    /// Assert that a request was sent to a matching URL. See [`with_url`](Self::with_url).
    ///
    /// # Panics
    ///
    /// Panics when none was.
    #[track_caller]
    pub fn assert_sent_to(&self, pattern: &str) {
        self.assert_any(&ExpectedRequest::to(pattern));
    }

    /// Assert that a request of type `R` was sent for which the callback returns `true`.
    ///
    /// # Panics
    ///
    /// Panics when none was.
    #[track_caller]
    pub fn assert_sent_with<R: Request>(&self, callback: impl Fn(&R, &Response) -> bool) {
        let recorded = self.recorded_responses();
        let sent = recorded
            .iter()
            .any(|response| response.request().is_some_and(|request| callback(request, response)));
        assert!(
            sent,
            "expected a matching `{}` request to be sent; sent: {}",
            type_name::<R>(),
            describe(&recorded)
        );
    }

    /// Assert that a request of type `R` was sent and got exactly this JSON.
    ///
    /// # Panics
    ///
    /// Panics when none was.
    #[track_caller]
    pub fn assert_sent_json<R: Request>(&self, expected: &Value) {
        self.assert_sent_with(|_: &R, response| response.json::<Value>().is_ok_and(|json| json == *expected));
    }

    /// Assert that exactly these requests were sent, in order.
    ///
    /// ```
    /// # use saloon::{ExpectedRequest, Method, MockClient, Request};
    /// # struct GetUser;
    /// # impl Request for GetUser {
    /// #     fn method(&self) -> Method { Method::GET }
    /// #     fn resolve_endpoint(&self) -> String { String::new() }
    /// # }
    /// # fn check(mock_client: &MockClient) {
    /// mock_client.assert_sent_in_order(&[
    ///     ExpectedRequest::of::<GetUser>(),
    ///     ExpectedRequest::to("api.github.com/repos/*"),
    /// ]);
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when other requests were.
    #[track_caller]
    pub fn assert_sent_in_order(&self, expected: &[ExpectedRequest]) {
        let recorded = self.recorded_responses();
        let in_order = recorded.len() == expected.len()
            && expected
                .iter()
                .zip(&recorded)
                .all(|(expected, response)| expected.matches(response));
        assert!(
            in_order,
            "expected {expected:?} to be sent in order; sent: {}",
            describe(&recorded)
        );
    }

    /// Assert that no request of type `R` was sent.
    ///
    /// # Panics
    ///
    /// Panics when one was.
    #[track_caller]
    pub fn assert_not_sent<R: Request>(&self) {
        self.assert_none(&ExpectedRequest::of::<R>());
    }

    /// Assert that no request was sent to a matching URL. See [`with_url`](Self::with_url).
    ///
    /// # Panics
    ///
    /// Panics when one was.
    #[track_caller]
    pub fn assert_not_sent_to(&self, pattern: &str) {
        self.assert_none(&ExpectedRequest::to(pattern));
    }

    /// Assert that no requests were sent.
    ///
    /// # Panics
    ///
    /// Panics when any was.
    #[track_caller]
    pub fn assert_nothing_sent(&self) {
        self.assert_sent_count(0);
    }

    /// Assert how many requests were sent.
    ///
    /// # Panics
    ///
    /// Panics when another number was.
    #[track_caller]
    pub fn assert_sent_count(&self, expected: usize) {
        let recorded = self.recorded_responses();
        assert_eq!(recorded.len(), expected, "sent: {}", describe(&recorded));
    }

    /// Assert how many requests of type `R` were sent.
    ///
    /// # Panics
    ///
    /// Panics when another number was.
    #[track_caller]
    pub fn assert_sent_count_of<R: Request>(&self, expected: usize) {
        let recorded = self.recorded_responses();
        let request = ExpectedRequest::of::<R>();
        let sent = recorded.iter().filter(|response| request.matches(response)).count();
        assert_eq!(sent, expected, "{request:?}; sent: {}", describe(&recorded));
    }

    #[track_caller]
    fn assert_any(&self, expected: &ExpectedRequest) {
        let recorded = self.recorded_responses();
        assert!(
            recorded.iter().any(|response| expected.matches(response)),
            "expected {expected:?} to be sent; sent: {}",
            describe(&recorded)
        );
    }

    #[track_caller]
    fn assert_none(&self, expected: &ExpectedRequest) {
        let recorded = self.recorded_responses();
        assert!(
            !recorded.iter().any(|response| expected.matches(response)),
            "expected {expected:?} not to be sent; sent: {}",
            describe(&recorded)
        );
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl fmt::Debug for MockClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MockClient")
            .field("sent", &describe(&self.recorded_responses()))
            .finish_non_exhaustive()
    }
}

/// A request for [`MockClient::assert_sent_in_order`], by its type or its URL.
#[derive(Clone)]
pub struct ExpectedRequest(Expected);

#[derive(Clone)]
enum Expected {
    Type(TypeId, &'static str),
    Url(String),
}

impl ExpectedRequest {
    /// Any request of type `R`.
    #[must_use]
    pub fn of<R: Request>() -> Self {
        Self(Expected::Type(TypeId::of::<R>(), type_name::<R>()))
    }

    /// Any request to a matching URL. See [`MockClient::with_url`].
    pub fn to(pattern: impl Into<String>) -> Self {
        Self(Expected::Url(pattern.into()))
    }

    fn matches(&self, response: &Response) -> bool {
        let pending = response.pending_request();
        match &self.0 {
            Expected::Type(id, _) => {
                let request: &dyn Any = pending.request();
                request.type_id() == *id
            }
            Expected::Url(pattern) => matches(pattern, &pending.url),
        }
    }
}

impl fmt::Debug for ExpectedRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Expected::Type(_, name) => write!(f, "a `{name}` request"),
            Expected::Url(pattern) => write!(f, "a request to `{pattern}`"),
        }
    }
}

/// How a [`MockClient`] answers a request: a [`MockResponse`], a [`Fixture`], or a closure that receives the
/// [`PendingRequest`] and returns either.
#[derive(Clone)]
pub struct Mock(Kind);

#[derive(Clone)]
enum Kind {
    Response(MockResponse),
    Fixture(Fixture),
    Callback(Arc<dyn Fn(&PendingRequest) -> Mock + Send + Sync>),
}

enum Resolved {
    Response(MockResponse),
    Fixture(Fixture),
}

impl Mock {
    fn resolve(self, pending: &PendingRequest) -> Resolved {
        match self.0 {
            Kind::Response(response) => Resolved::Response(response),
            Kind::Fixture(fixture) => Resolved::Fixture(fixture),
            Kind::Callback(callback) => callback(pending).resolve(pending),
        }
    }
}

impl From<MockResponse> for Mock {
    fn from(response: MockResponse) -> Self {
        Self(Kind::Response(response))
    }
}

impl From<Fixture> for Mock {
    fn from(fixture: Fixture) -> Self {
        Self(Kind::Fixture(fixture))
    }
}

impl<F, M> From<F> for Mock
where
    F: Fn(&PendingRequest) -> M + Send + Sync + 'static,
    M: Into<Mock>,
{
    fn from(callback: F) -> Self {
        Self(Kind::Callback(Arc::new(move |pending| callback(pending).into())))
    }
}

impl fmt::Debug for Mock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Kind::Response(response) => response.fmt(f),
            Kind::Fixture(fixture) => fixture.fmt(f),
            Kind::Callback(_) => f.write_str("Mock(callback)"),
        }
    }
}

/// Saves the response of a request whose fixture doesn't exist yet.
pub(crate) struct FixtureRecorder {
    fixture: Fixture,
    client: MockClient,
}

impl FixtureRecorder {
    pub(crate) async fn record(&self, response: &Response) -> Result<()> {
        self.fixture.store(response).await?;
        self.client.record(response.clone());

        Ok(())
    }
}

fn find<K>(mocks: &[(K, Mock)], matches: impl Fn(&K) -> bool) -> Option<Mock> {
    mocks.iter().find(|(key, _)| matches(key)).map(|(_, mock)| mock.clone())
}

fn matches(pattern: &str, url: &str) -> bool {
    url.resembles(&format!("*{}", pattern.trim_start_matches('*')))
}

fn describe(responses: &[Response]) -> String {
    if responses.is_empty() {
        return "none".to_owned();
    }

    responses
        .iter()
        .map(|response| {
            let pending = response.pending_request();
            format!("{} {}", pending.method, pending.url)
        })
        .collect::<Vec<_>>()
        .join(", ")
}
