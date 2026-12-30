use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use saloon::{MockClient, MockResponse, PendingRequest, Request, RequestMiddleware, Result, SendsRequests as _};

use crate::support::{Api, Get};

/// Counts how many requests are on their way at the same time.
#[derive(Clone, Default)]
struct InFlight {
    now: Arc<AtomicUsize>,
    most: Arc<AtomicUsize>,
}

impl RequestMiddleware for InFlight {
    async fn handle(&self, _pending: &mut PendingRequest) -> Result<()> {
        let now = self.now.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(now, Ordering::SeqCst);
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        self.now.fetch_sub(1, Ordering::SeqCst);
        Ok(())
    }
}

#[derive(Clone)]
struct Counted(InFlight);

impl saloon::Connector for Counted {
    fn resolve_base_url(&self) -> String {
        "https://counted.test".to_owned()
    }

    fn middleware(&self, middleware: &mut saloon::MiddlewarePipeline) {
        middleware.request_middleware(self.0.clone());
    }
}

#[laravel::test]
async fn it_sends_at_most_the_concurrency_at_once() {
    let mock_client = MockClient::new().with_connector::<Counted>(MockResponse::make("", 200));

    for (concurrency, requests, expected) in [(3, 10, 3), (20, 4, 4), (1, 3, 1)] {
        let in_flight = InFlight::default();
        let results = Counted(in_flight.clone())
            .pool((0..requests).map(|_| Get("/")))
            .concurrency(concurrency)
            .with_mock_client(&mock_client)
            .send()
            .await;

        assert_eq!(results.len(), requests);
        assert_eq!(in_flight.most.load(Ordering::SeqCst), expected);
    }
}

#[laravel::test]
async fn results_keep_the_requests_order_and_failures_do_not_stop_the_others() {
    let mock_client = MockClient::new()
        .with_url("*/missing", MockResponse::make("", 404))
        .with_url("*/down", MockResponse::fatal("refused"))
        .with_url("*", |pending: &PendingRequest| {
            MockResponse::make(pending.url.clone(), 200)
        });
    let handled = Arc::new(Mutex::new(Vec::new()));
    let (responses, errors) = (Arc::clone(&handled), Arc::clone(&handled));

    let results = Api
        .pool([Get("/a"), Get("/missing"), Get("/down"), Get("/b")])
        .with_response_handler(move |response, index| {
            responses.lock().unwrap().push((index, response.body().into_owned()));
        })
        .with_exception_handler(move |error, index| errors.lock().unwrap().push((index, error.to_string())))
        .with_mock_client(&mock_client)
        .send()
        .await;

    let [Ok(a), Err(missing), Err(down), Ok(b)] = &results[..] else {
        panic!("unexpected results: {results:?}")
    };
    assert_eq!(
        (&*a.body(), &*b.body()),
        ("https://api.test/v1/a", "https://api.test/v1/b")
    );
    assert_eq!(missing.status().unwrap(), 404);
    assert_eq!(down.to_string(), "refused");

    let mut handled = handled.lock().unwrap().clone();
    handled.sort();
    assert_eq!(
        handled,
        [
            (0, "https://api.test/v1/a".to_owned()),
            (1, "Not Found (404) Response: ".to_owned()),
            (2, "refused".to_owned()),
            (3, "https://api.test/v1/b".to_owned()),
        ]
    );
}

#[laravel::test]
async fn requests_may_have_different_types() {
    struct Ping;
    impl Request for Ping {
        fn method(&self) -> saloon::Method {
            saloon::Method::HEAD
        }
        fn resolve_endpoint(&self) -> String {
            "/ping".to_owned()
        }
    }

    let mock_client = MockClient::new().with_connector::<Api>(MockResponse::make("", 200));
    let requests: [Arc<dyn Request>; 2] = [Arc::new(Ping), Arc::new(Get("/"))];

    let results = Api.pool(requests).with_mock_client(&mock_client).send().await;

    assert!(results.iter().all(Result::is_ok));
    mock_client.assert_sent::<Ping>();
    mock_client.assert_sent::<Get>();
}
