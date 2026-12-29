use std::time::Duration;

use laravel::Application;
use laravel::task;
use saloon::{
    Connector, Error, Method, MockClient, MockResponse, Request, RequestProperties, Result, SendsRequests as _,
    TokenAuthenticator,
};

use crate::support::{Api, Get, create};

fn milliseconds<const N: usize>(durations: [u64; N]) -> [Duration; N] {
    durations.map(Duration::from_millis)
}

fn failing() -> MockClient {
    MockClient::new().with_connector::<Api>(MockResponse::make("down", 503))
}

#[laravel::test]
async fn a_request_is_tried_once_by_default() -> Result<()> {
    let mock_client = failing();

    let response = Api.send(Get("/")).with_mock_client(&mock_client).await?;

    assert_eq!(response.status(), 503);
    mock_client.assert_sent_count(1);
    Ok(())
}

#[laravel::test]
async fn it_stops_at_the_first_successful_response() -> Result<()> {
    let mock_client = MockClient::new()
        .with(MockResponse::fatal("connection refused"))
        .with(MockResponse::make("", 500))
        .with(MockResponse::make("up", 200))
        .with(MockResponse::make("unused", 200));

    let response = Api.send(Get("/")).with_mock_client(&mock_client).tries(5).await?;

    assert_eq!(response.body(), "up");
    mock_client.assert_sent_count(2); // Requests without a response aren't recorded...
    Ok(())
}

#[laravel::test]
async fn it_returns_the_last_error_after_the_last_try() {
    let mock_client = failing();

    let error = Api
        .send(Get("/"))
        .with_mock_client(&mock_client)
        .tries(3)
        .await
        .unwrap_err();

    assert_eq!(error.status().unwrap(), 503);
    mock_client.assert_sent_count(3);
}

#[laravel::test]
async fn it_may_return_the_failed_response_after_the_last_try() -> Result<()> {
    let response = Api
        .send(Get("/"))
        .with_mock_client(&failing())
        .tries(2)
        .throw_on_max_tries(false)
        .await?;
    assert_eq!(response.status(), 503);

    // Without a response there is only the error...
    let error = Api
        .send(Get("/"))
        .with_mock_client(&MockClient::new().with_connector::<Api>(MockResponse::fatal("refused")))
        .tries(2)
        .throw_on_max_tries(false)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Fatal(_)));
    Ok(())
}

#[laravel::test(app = create)]
async fn it_waits_for_the_interval_between_tries(_app: Application) {
    let sleeps = task::fake_sleep();
    let send = Api
        .send(Get("/"))
        .with_mock_client(&failing())
        .tries(4)
        .retry_interval(Duration::from_millis(100));

    send.clone().await.unwrap_err();
    assert_eq!(sleeps.slept(), milliseconds([100, 100, 100]));

    let sleeps = task::fake_sleep();
    send.use_exponential_backoff(true).await.unwrap_err();
    assert_eq!(sleeps.slept(), milliseconds([100, 200, 400]));
}

#[laravel::test]
async fn the_callback_decides_whether_to_try_again() {
    let mock_client = MockClient::new()
        .with(MockResponse::make("", 503))
        .with(MockResponse::make("", 404))
        .with(MockResponse::make("", 200));

    let error = Api
        .send(Get("/"))
        .with_mock_client(&mock_client)
        .tries(5)
        .handle_retry(|error, _| error.status().is_some_and(|status| status.is_server_error()))
        .await
        .unwrap_err();

    assert_eq!(error.status().unwrap(), 404);
    mock_client.assert_sent_count(2);
}

#[laravel::test]
async fn retries_may_be_limited_to_idempotent_methods() {
    struct Write(Method);
    impl Request for Write {
        fn method(&self) -> Method {
            self.0.clone()
        }
        fn resolve_endpoint(&self) -> String {
            "/".to_owned()
        }
        fn handle_retry(&self, error: &Error, _properties: &mut RequestProperties) -> bool {
            error
                .pending_request()
                .is_some_and(|pending| pending.method.is_idempotent())
        }
    }

    for (method, tries) in [(Method::PUT, 3), (Method::POST, 1)] {
        let mock_client = failing();
        let send = Api.send(Write(method)).with_mock_client(&mock_client).tries(3);
        send.await.unwrap_err();
        mock_client.assert_sent_count(tries);
    }

    // The method is also known when no response arrived...
    for (method, is_retried) in [(Method::PUT, true), (Method::POST, false)] {
        let mock_client = MockClient::new()
            .with(MockResponse::fatal("refused"))
            .with(MockResponse::make("", 200));
        let sent = Api.send(Write(method)).with_mock_client(&mock_client).tries(2).await;
        assert_eq!(sent.is_ok(), is_retried);
    }
}

#[laravel::test]
async fn only_failed_requests_are_tried_again() {
    let mock_client = MockClient::new();

    let error = Api
        .send(Get("/"))
        .with_mock_client(&mock_client)
        .tries(3)
        .handle_retry(|_, _| panic!("a missing mock response can't be retried"))
        .await
        .unwrap_err();

    assert!(matches!(error, Error::NoMockResponseFound(_)));
}

/// A connector with retries, whose token is only accepted after it's refreshed.
#[derive(Clone)]
struct Retrying;

impl Connector for Retrying {
    fn resolve_base_url(&self) -> String {
        "https://retrying.test".to_owned()
    }

    fn tries(&self) -> Option<u32> {
        Some(2)
    }

    fn retry_interval(&self) -> Option<Duration> {
        Some(Duration::from_millis(50))
    }

    fn use_exponential_backoff(&self) -> Option<bool> {
        Some(true)
    }

    fn throw_on_max_tries(&self) -> Option<bool> {
        Some(false)
    }

    fn handle_retry(&self, error: &Error, properties: &mut RequestProperties) -> bool {
        if error.status().is_some_and(|status| status == 401) {
            properties.authenticate(TokenAuthenticator::new("refreshed"));
        }
        true
    }
}

struct Persistent;

impl Request for Persistent {
    fn method(&self) -> Method {
        Method::GET
    }

    fn resolve_endpoint(&self) -> String {
        "/".to_owned()
    }

    fn tries(&self) -> Option<u32> {
        Some(3)
    }
}

#[laravel::test(app = create)]
async fn the_requests_settings_replace_its_connectors(_app: Application) -> Result<()> {
    let sleeps = task::fake_sleep();
    let mock_client = MockClient::new().with_connector::<Retrying>(MockResponse::make("", 500));

    assert_eq!(
        Retrying.send(Get("/")).with_mock_client(&mock_client).await?.status(),
        500
    );
    mock_client.assert_sent_count_of::<Get>(2);

    Retrying.send(Persistent).with_mock_client(&mock_client).await?;
    mock_client.assert_sent_count_of::<Persistent>(3);

    Retrying
        .send(Persistent)
        .with_mock_client(&mock_client)
        .tries(1)
        .await?;
    mock_client.assert_sent_count_of::<Persistent>(4);

    assert_eq!(sleeps.slept(), milliseconds([50, 50, 100]));
    Ok(())
}

#[laravel::test(app = create)]
async fn handle_retry_may_change_the_next_try(_app: Application) -> Result<()> {
    let _sleeps = task::fake_sleep();
    let mock_client = MockClient::new()
        .with(MockResponse::make("", 401))
        .with(MockResponse::make("", 200));

    let response = Retrying
        .send(Get("/"))
        .authenticate(TokenAuthenticator::new("stale"))
        .with_mock_client(&mock_client)
        .await?;

    assert!(response.ok());
    let tokens: Vec<_> = mock_client
        .recorded_responses()
        .iter()
        .map(|response| {
            response
                .pending_request()
                .headers
                .get("authorization")
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(tokens, ["Bearer stale", "Bearer refreshed"]);
    Ok(())
}
