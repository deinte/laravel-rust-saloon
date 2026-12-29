use std::time::Duration;

use laravel::Application;
use laravel::cache::{self, Repository};
use laravel::task;
use saloon::{
    Cacheable, Connector, Error, HasRateLimits, Limit, Method, MockClient, MockResponse, PipeOrder,
    RateLimitReachedError, Request, Response, Result, SendsRequests as _,
};

use crate::support::{Get, create};

#[derive(Clone)]
struct Limited {
    limits: Vec<Limit>,
    account: &'static str,
}

fn limited(limits: impl Into<Vec<Limit>>) -> Limited {
    Limited {
        limits: limits.into(),
        account: "first",
    }
}

impl Connector for Limited {
    fn resolve_base_url(&self) -> String {
        "https://limited.test".to_owned()
    }

    fn rate_limits(&self) -> Option<&dyn HasRateLimits> {
        Some(self)
    }
}

impl HasRateLimits for Limited {
    fn resolve_limits(&self) -> Vec<Limit> {
        self.limits.clone()
    }

    fn resolve_rate_limit_store(&self) -> laravel::Result<Repository> {
        cache::manager().default_store()
    }

    fn limiter_prefix(&self) -> Option<String> {
        Some(self.account.to_owned())
    }
}

fn ok() -> MockClient {
    MockClient::new().with_connector::<Limited>(MockResponse::make("", 200))
}

async fn send(connector: &Limited, mock_client: &MockClient) -> Result<Response> {
    connector.send(Get("/")).with_mock_client(mock_client).await
}

#[track_caller]
fn reached(result: Result<Response>) -> RateLimitReachedError {
    match result {
        Err(Error::RateLimitReached(error)) => error,
        result => panic!("expected the rate limit to be reached, not {result:?}"),
    }
}

#[laravel::test(app = create)]
async fn requests_over_the_limit_fail_until_its_span_has_passed(app: Application) -> Result<()> {
    let (connector, mock_client) = (limited([Limit::allow(2).every_minute()]), ok());

    send(&connector, &mock_client).await?;
    app.travel(Duration::from_secs(20));
    send(&connector, &mock_client).await?;

    let error = reached(send(&connector, &mock_client).await);
    assert_eq!(error.limit(), "saloon_rate_limiter:first:2_every_60");
    assert!(error.retry_after() > Duration::from_secs(39) && error.retry_after() <= Duration::from_secs(40));
    mock_client.assert_sent_count(2);

    // The span starts with the first request, and refused requests don't extend it...
    app.travel(Duration::from_secs(41));
    send(&connector, &mock_client).await?;
    send(&connector, &mock_client).await?;
    reached(send(&connector, &mock_client).await);
    Ok(())
}

#[laravel::test(app = create)]
async fn a_request_must_be_within_every_limit(app: Application) -> Result<()> {
    let limits = [Limit::allow(3).every_hour(), Limit::allow(1).every_seconds(10)];
    let (connector, mock_client) = (limited(limits), ok());

    send(&connector, &mock_client).await?;
    // The hourly limit must not count the requests that the shorter one refuses...
    for _ in 0..5 {
        assert!(
            reached(send(&connector, &mock_client).await)
                .limit()
                .ends_with("1_every_10")
        );
    }
    for _ in 0..2 {
        app.travel(Duration::from_secs(11));
        send(&connector, &mock_client).await?;
    }

    app.travel(Duration::from_secs(11));
    assert!(
        reached(send(&connector, &mock_client).await)
            .limit()
            .ends_with("3_every_3600")
    );
    Ok(())
}

#[laravel::test(app = create)]
async fn a_threshold_stops_early(_app: Application) -> Result<()> {
    let limit = Limit::allow(10).every_minute().threshold(0.5);
    let (connector, mock_client) = (limited([limit]), ok());

    for _ in 0..5 {
        send(&connector, &mock_client).await?;
    }
    reached(send(&connector, &mock_client).await);
    Ok(())
}

#[laravel::test(app = create)]
async fn a_sleeping_limit_waits_instead_of_failing(_app: Application) -> Result<()> {
    let sleeps = task::fake_sleep().and_travel();
    let (connector, mock_client) = (limited([Limit::allow(1).every_seconds(30).sleep()]), ok());

    for _ in 0..3 {
        send(&connector, &mock_client).await?;
    }

    mock_client.assert_sent_count(3);
    let slept: Duration = sleeps.slept().into_iter().map(Duration::from).sum();
    assert!(
        slept > Duration::from_secs(59) && slept <= Duration::from_secs(60),
        "{slept:?}"
    );
    Ok(())
}

#[laravel::test(app = create)]
async fn concurrent_requests_do_not_overshoot(_app: Application) {
    let (connector, mock_client) = (limited([Limit::allow(4).every_minute()]), ok());

    let results = connector
        .pool((0..20).map(|_| Get("/")))
        .concurrency(20)
        .with_mock_client(&mock_client)
        .send()
        .await;

    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 4);
    mock_client.assert_sent_count(4);
}

#[laravel::test(app = create)]
async fn a_429_stops_requests_for_as_long_as_it_asks(app: Application) -> Result<()> {
    let connector = limited([]);
    let mock_client = MockClient::new()
        .with(MockResponse::make("", 429).with_header("Retry-After", "120"))
        .with(MockResponse::make("", 429))
        .with(MockResponse::make("", 200));

    let error = reached(send(&connector, &mock_client).await);
    assert_eq!(error.retry_after(), Duration::from_secs(120));
    app.travel(Duration::from_secs(119));
    reached(send(&connector, &mock_client).await);
    mock_client.assert_sent_count(1);

    // Without the header it's a minute...
    app.travel(Duration::from_secs(2));
    assert_eq!(
        reached(send(&connector, &mock_client).await).retry_after(),
        Duration::from_secs(60)
    );
    app.travel(Duration::from_secs(61));
    send(&connector, &mock_client).await?;
    Ok(())
}

#[laravel::test(app = create)]
async fn retry_after_may_be_a_date(app: Application) {
    app.travel_to("2027-01-01T00:00:00Z".parse::<laravel::time::Timestamp>().unwrap());
    let mock_client =
        MockClient::new().with(MockResponse::make("", 429).with_header("Retry-After", "Fri, 01 Jan 2027 00:05:00 GMT"));

    let error = reached(send(&limited([]), &mock_client).await);

    assert_eq!(error.retry_after(), Duration::from_secs(300));
}

#[laravel::test(app = create)]
async fn limits_count_for_each_prefix_and_name(_app: Application) -> Result<()> {
    let mock_client = ok();
    let limit = || Limit::allow(1).every_minute();
    let first = limited([limit()]);
    let second = Limited {
        account: "second",
        ..first.clone()
    };

    send(&first, &mock_client).await?;
    send(&second, &mock_client).await?;
    reached(send(&first, &mock_client).await);

    let duplicated = send(&limited([limit(), limit()]), &mock_client).await;
    assert!(matches!(duplicated, Err(Error::Limit(message)) if message.contains("1_every_60")));
    send(&limited([limit().name("reads"), limit().name("writes")]), &mock_client).await?;
    Ok(())
}

#[laravel::test(app = create)]
async fn a_request_refused_by_its_own_limit_does_not_use_up_its_connectors(_app: Application) -> Result<()> {
    struct Export;
    impl Request for Export {
        fn method(&self) -> Method {
            Method::GET
        }
        fn resolve_endpoint(&self) -> String {
            "/export".to_owned()
        }
        fn rate_limits(&self) -> Option<&dyn HasRateLimits> {
            Some(self)
        }
    }
    impl HasRateLimits for Export {
        fn resolve_limits(&self) -> Vec<Limit> {
            vec![Limit::allow(1).every_hour()]
        }
        fn resolve_rate_limit_store(&self) -> laravel::Result<Repository> {
            cache::manager().default_store()
        }
    }

    let (connector, mock_client) = (limited([Limit::allow(2).every_minute()]), ok());

    connector.send(Export).with_mock_client(&mock_client).await?;
    for _ in 0..5 {
        let refused = connector.send(Export).with_mock_client(&mock_client).await;
        assert!(reached(refused).limit().contains("Export:1_every_3600"));
    }
    send(&connector, &mock_client).await?;
    reached(send(&connector, &mock_client).await);
    Ok(())
}

#[laravel::test(app = create)]
async fn mocked_responses_count_and_cached_ones_do_not(_app: Application) -> Result<()> {
    struct Cached;
    impl Request for Cached {
        fn method(&self) -> Method {
            Method::GET
        }
        fn resolve_endpoint(&self) -> String {
            "/cached".to_owned()
        }
        fn caching(&self) -> Option<&dyn Cacheable> {
            Some(self)
        }
    }
    impl Cacheable for Cached {
        fn resolve_cache_driver(&self) -> laravel::Result<Repository> {
            cache::manager().default_store()
        }
        fn cache_expiry_in_seconds(&self) -> u64 {
            60
        }
    }

    let (connector, mock_client) = (limited([Limit::allow(2).every_minute()]), ok());
    let send_cached = || connector.send(Cached).with_mock_client(&mock_client);

    assert!(send_cached().await?.is_mocked());
    for _ in 0..3 {
        assert!(send_cached().await?.is_cached());
    }

    // A response from middleware counts as a mocked one, wherever the middleware runs...
    connector
        .send(Get("/"))
        .with_middleware(|middleware| {
            middleware
                .on_request(|pending| {
                    pending.set_fake_response(MockResponse::make("", 200));
                    Ok(())
                })
                .order(PipeOrder::First);
        })
        .await?;

    reached(send(&connector, &mock_client).await);
    // Even now, a cached response needs no room in the limit...
    assert!(send_cached().await?.is_cached());
    Ok(())
}
