use std::sync::{Arc, Mutex};

use saloon::{
    Connector, Error, Method, MiddlewarePipeline, MockClient, MockResponse, PendingRequest, PipeOrder, Request,
    RequestMiddleware, Response, ResponseMiddleware, Result, SendsRequests as _,
};

use crate::support::{Api, Get};

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<&'static str>>>);

impl Log {
    fn push(&self, entry: &'static str) {
        self.0.lock().unwrap().push(entry);
    }

    fn entries(&self) -> Vec<&'static str> {
        self.0.lock().unwrap().clone()
    }

    fn pipe<T>(&self, entry: &'static str) -> impl Fn(T) -> Result<T> + Send + Sync + 'static {
        let log = self.clone();
        move |value| {
            log.push(entry);
            Ok(value)
        }
    }

    fn request_pipe(&self, entry: &'static str) -> impl Fn(&mut PendingRequest) -> Result<()> + Send + Sync + 'static {
        let log = self.clone();
        move |_| {
            log.push(entry);
            Ok(())
        }
    }
}

#[derive(Clone)]
struct Logged(Log);

impl Connector for Logged {
    fn resolve_base_url(&self) -> String {
        "https://logged.test".to_owned()
    }

    fn middleware(&self, middleware: &mut MiddlewarePipeline) {
        middleware.on_request(self.0.request_pipe("connector"));
        middleware.on_response(self.0.pipe("connector response"));
    }
}

struct LoggedRequest(Log);

impl Request for LoggedRequest {
    fn method(&self) -> Method {
        Method::GET
    }

    fn resolve_endpoint(&self) -> String {
        "/".to_owned()
    }

    fn middleware(&self, middleware: &mut MiddlewarePipeline) {
        middleware
            .on_request(self.0.request_pipe("last"))
            .order(PipeOrder::Last);
        middleware.on_request(self.0.request_pipe("request"));
        middleware
            .on_request(self.0.request_pipe("first"))
            .order(PipeOrder::First);
        middleware.on_response(self.0.pipe("request response"));
    }
}

#[laravel::test]
async fn pipes_run_in_order_from_the_connector_to_the_send() -> Result<()> {
    let log = Log::default();
    let mock_client = MockClient::new().with(MockResponse::make("", 200));

    Logged(log.clone())
        .send(LoggedRequest(log.clone()))
        .with_middleware(|middleware| {
            middleware.on_request(log.request_pipe("send"));
        })
        .with_mock_client(&mock_client)
        .await?;

    assert_eq!(
        log.entries(),
        [
            "first",
            "connector",
            "request",
            "send",
            "last",
            "connector response",
            "request response"
        ]
    );
    Ok(())
}

struct AddTraceId;

impl RequestMiddleware for AddTraceId {
    async fn handle(&self, pending: &mut PendingRequest) -> Result<()> {
        tokio::task::yield_now().await;
        pending.headers.add("x-trace-id", "abc");
        Ok(())
    }
}

struct ThrowOnErrors;

impl ResponseMiddleware for ThrowOnErrors {
    async fn handle(&self, response: Response) -> Result<Response> {
        tokio::task::yield_now().await;
        response.throw()
    }
}

#[laravel::test]
async fn asynchronous_middleware_changes_requests_and_responses() {
    let mock_client = MockClient::new().with(MockResponse::make("", 500));

    let error = Api
        .send(Get("/"))
        .with_middleware(|middleware| {
            middleware.request_middleware(AddTraceId);
            middleware.response_middleware(ThrowOnErrors);
        })
        .with_mock_client(&mock_client)
        .await
        .unwrap_err();

    let response = error.response().unwrap();
    assert_eq!(response.pending_request().headers.get("x-trace-id"), Some("abc"));
}

#[laravel::test]
async fn request_middleware_may_answer_the_request() -> Result<()> {
    // Nothing is sent, or this would panic, because it runs outside an application...
    let response = Api
        .send(Get("/"))
        .with_middleware(|middleware| {
            middleware.on_request(|pending| {
                pending.set_fake_response(MockResponse::make("early", 202));
                Ok(())
            });
        })
        .await?;

    assert_eq!((response.status().as_u16(), &*response.body()), (202, "early"));
    assert!(response.is_faked());
    Ok(())
}

#[laravel::test]
async fn an_error_from_middleware_stops_the_request() {
    let mock_client = MockClient::new().with(MockResponse::make("", 200));

    let error = Api
        .send(Get("/"))
        .with_middleware(|middleware| {
            middleware.on_request(|_| Err(Error::other("not today")));
        })
        .with_mock_client(&mock_client)
        .await
        .unwrap_err();

    assert_eq!(error.to_string(), "not today");
    mock_client.assert_nothing_sent();
}

#[laravel::test]
async fn fatal_middleware_runs_only_without_a_response() -> Result<()> {
    let log = Log::default();
    let mock_client = MockClient::new()
        .with(MockResponse::make("", 500))
        .with(MockResponse::fatal("connection refused"));
    let send = Api
        .send(Get("/users"))
        .with_mock_client(&mock_client)
        .with_middleware(|middleware| {
            let log = log.clone();
            middleware.on_fatal_exception(move |error| {
                assert_eq!(error.pending_request().url, "https://api.test/v1/users");
                log.push("fatal");
            });
        });

    send.clone().await?;
    assert_eq!(log.entries(), [] as [&str; 0]);

    let error = send.await.unwrap_err();
    assert!(matches!(&error, Error::Fatal(_)));
    assert_eq!(error.to_string(), "connection refused");
    assert_eq!(log.entries(), ["fatal"]);
    Ok(())
}

#[laravel::test]
async fn named_pipes_must_be_unique() {
    let mock_client = MockClient::new().with(MockResponse::make("", 200));

    let error = Api
        .send(Get("/"))
        .with_middleware(|middleware| {
            middleware.on_request(|_| Ok(())).name("sign");
            middleware.on_response(Ok).name("sign");
            middleware.on_request(|_| Ok(())).name("sign");
        })
        .with_mock_client(&mock_client)
        .await
        .unwrap_err();

    assert!(matches!(error, Error::DuplicatePipeName(name) if name == "sign"));
}
