use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use laravel::Application;
use laravel::http::client::{self, Client};
use laravel::task;
use saloon::{
    AcceptsJson, AlwaysThrowOnErrors, Attachment, Body, BoxError, Connector, CreatesDtoFromResponse, Error, Headers,
    Method, MockClient, MockResponse, MultipartValue, PendingRequest, Plugin, Query, Request, Response, Result,
    SendsRequests as _, SoloRequest, UrlParameters,
};
use serde_json::json;

use crate::support::{Api, Get, create};

#[derive(Clone)]
struct Forge;

impl Connector for Forge {
    fn resolve_base_url(&self) -> String {
        "https://forge.test/api/".to_owned()
    }

    fn default_headers(&self) -> Headers {
        Headers::from([("X-Source", "connector"), ("X-Connector", "yes")])
    }

    fn default_query(&self) -> Query {
        Query::from([("source", "connector"), ("connector", "yes")])
    }

    fn default_body(&self) -> Option<Body> {
        Some(Body::json(json!({ "source": "connector", "connector": true })))
    }

    fn plugins(&self) -> Vec<Box<dyn Plugin>> {
        vec![Box::new(AcceptsJson)]
    }
}

struct CreateServer {
    name: &'static str,
}

impl Request for CreateServer {
    fn method(&self) -> Method {
        Method::POST
    }

    fn resolve_endpoint(&self) -> String {
        "/servers".to_owned()
    }

    fn default_headers(&self) -> Headers {
        Headers::from([("x-source", "request")])
    }

    fn default_query(&self) -> Query {
        Query::from([("source", "request")])
    }

    fn default_body(&self) -> Option<Body> {
        Some(Body::json(json!({ "source": "request", "name": self.name })))
    }

    fn boot(&self, pending: &mut PendingRequest) -> Result<()> {
        pending.headers.add("x-booted", self.name);
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Server {
    name: String,
}

impl CreatesDtoFromResponse for CreateServer {
    type Dto = Server;

    fn create_dto_from_response(&self, response: &Response) -> Result<Server> {
        Ok(Server {
            name: response.json_key("server.name")?.unwrap_or_default(),
        })
    }
}

/// A `POST` request with any body.
struct Post(fn() -> Body);

impl Request for Post {
    fn method(&self) -> Method {
        Method::POST
    }

    fn resolve_endpoint(&self) -> String {
        "/upload".to_owned()
    }

    fn default_body(&self) -> Option<Body> {
        Some((self.0)())
    }
}

#[laravel::test(app = create)]
async fn the_request_replaces_its_connectors_defaults_and_merges_the_rest(_app: Application) -> Result<()> {
    let http = client::fake();

    Forge
        .send(CreateServer { name: "alpha" })
        .with_query("page", 2)
        .with_header("X-Send", 1)
        .await?;

    let [request] = http.sent().try_into().unwrap();
    assert_eq!(request.method(), Method::POST);
    assert_eq!(
        request.url(),
        "https://forge.test/api/servers?connector=yes&source=request&page=2"
    );
    assert_eq!(request.header("x-source"), Some("request"));
    assert_eq!(request.header("x-connector"), Some("yes"));
    assert_eq!(request.header("x-send"), Some("1"));
    assert_eq!(request.header("x-booted"), Some("alpha"));
    assert_eq!(request.header("accept"), Some("application/json"));
    assert_eq!(request.header("content-type"), Some("application/json"));
    assert_eq!(
        request.data(),
        json!({ "source": "request", "connector": true, "name": "alpha" })
    );
    Ok(())
}

#[test]
fn endpoints_join_the_base_url_with_one_slash_unless_they_are_whole_urls() {
    let url = |endpoint| Api.create_pending_request(Get(endpoint)).unwrap().url;

    assert_eq!(url("/users"), "https://api.test/v1/users");
    assert_eq!(url("users"), "https://api.test/v1/users");
    assert_eq!(url(""), "https://api.test/v1");
    assert_eq!(url("/"), "https://api.test/v1/");
    assert_eq!(url("https://other.test/users"), "https://other.test/users");
}

/// A request to any endpoint, with values for its placeholders.
struct Template(&'static str, &'static [(&'static str, &'static str)]);

impl Request for Template {
    fn method(&self) -> Method {
        Method::PUT
    }

    fn resolve_endpoint(&self) -> String {
        self.0.to_owned()
    }

    fn url_parameters(&self) -> UrlParameters {
        self.1.iter().copied().collect()
    }
}

#[laravel::test(app = create)]
async fn url_parameters_are_sent_as_one_encoded_segment_each(_app: Application) -> Result<()> {
    let http = client::fake();
    let submit = || {
        Template(
            "/sites/{site}/sitemaps/{sitemap}",
            &[
                ("site", "https://example.com/"),
                ("sitemap", "https://example.com/a b.xml?x=1&y=100%#top"),
            ],
        )
    };
    let url = "https://api.test/v1/sites/https%3A%2F%2Fexample.com%2F/sitemaps/\
               https%3A%2F%2Fexample.com%2Fa%20b.xml%3Fx%3D1%26y%3D100%25%23top";

    Api.send(submit()).await?;
    // Query parameters must not encode the path again...
    Api.send(submit()).with_query("page", 2).await?;

    let [plain, with_query] = http.sent().try_into().unwrap();
    assert_eq!(plain.url(), url);
    assert_eq!(with_query.url(), format!("{url}?page=2"));
    Ok(())
}

#[test]
fn placeholders_need_a_usable_value() {
    let url = |endpoint, parameters| {
        Api.create_pending_request(Template(endpoint, parameters))
            .map(|pending| pending.url)
    };

    assert_eq!(
        url("/files/{+path}", &[("path", "a/b c")]).unwrap(),
        "https://api.test/v1/files/a/b%20c"
    );
    // Without values, braces aren't placeholders...
    assert_eq!(url("/files/{path}", &[]).unwrap(), "https://api.test/v1/files/{path}");

    for parameters in [&[("other", "a")], &[("path", "..")], &[("path", "")]] {
        assert!(matches!(url("/files/{path}", parameters), Err(Error::Invalid(_))));
    }
}

#[test]
fn query_parameters_merge_with_the_endpoints_own() -> Result<()> {
    let mut pending = Api.create_pending_request(Get("/users?sort=name&page=1&tag=a%20b"))?;
    pending.query.add("page", 2);
    pending.query.append("ids[]", 1).append("ids[]", 2);

    assert_eq!(
        pending.uri()?.as_str(),
        "https://api.test/v1/users?sort=name&tag=a+b&page=2&ids%5B%5D=1&ids%5B%5D=2"
    );
    Ok(())
}

#[laravel::test(app = create)]
async fn every_body_type_reaches_the_client(_app: Application) -> Result<()> {
    let http = client::fake();

    Api.send(Post(|| Body::form([("name", "Sam & co")]))).await?;
    Api.send(Post(|| Body::xml("<name>Sam</name>"))).await?;
    Api.send(Post(|| Body::string("plain"))).await?;
    Api.send(Post(|| Body::string("a,b")))
        .with_header("Content-Type", "text/csv")
        .await?;
    Api.send(Post(|| Body::stream("Cargo.toml", "application/toml")))
        .await?;
    Api.send(Post(|| {
        Body::multipart([
            MultipartValue::new("caption", "Hi"),
            MultipartValue::file("photo", Attachment::from_data("png", "photo.png")),
        ])
    }))
    .await?;

    let [form, xml, string, csv, stream, multipart] = http.sent().try_into().unwrap();
    assert_eq!(form.header("content-type"), Some("application/x-www-form-urlencoded"));
    assert_eq!(form.body(), b"name=Sam+%26+co");
    assert_eq!(xml.header("content-type"), Some("application/xml"));
    assert_eq!(xml.body(), b"<name>Sam</name>");
    assert_eq!(string.header("content-type"), Some("text/plain; charset=utf-8"));
    assert_eq!(csv.header("content-type"), Some("text/csv"));
    assert_eq!(stream.header("content-type"), Some("application/toml"));
    assert!(stream.body().starts_with(b"[package]"));
    assert_eq!(multipart.data(), json!({ "caption": "Hi" }));
    assert!(multipart.has_file("photo", "photo.png"));
    Ok(())
}

#[laravel::test(app = create)]
async fn bodies_that_cannot_be_sent_fail_the_request(_app: Application) {
    let http = client::fake();

    let mismatched = Forge.send(Post(|| Body::string("plain"))).await;
    assert!(matches!(mismatched, Err(Error::Body(message)) if message.contains("same type")));

    // JSON objects can't have lists as keys...
    let invalid = Api
        .send(Post(|| Body::json(std::collections::HashMap::from([(vec![1], 1)]))))
        .await;
    assert!(matches!(invalid, Err(Error::Body(message)) if message.contains("serialized")));

    http.assert_nothing_sent();
}

#[laravel::test]
async fn responses_read_json_and_create_data_objects() -> Result<()> {
    let mock_client = MockClient::new()
        .with(MockResponse::make(
            json!({ "server": { "name": "alpha", "tags": ["a", "b"], "size": null } }),
            201,
        ))
        .with(MockResponse::make(json!({ "server": { "name": "alpha" } }), 422));
    let send = Forge
        .send(CreateServer { name: "alpha" })
        .with_mock_client(&mock_client);

    let response = send.clone().await?;
    assert_eq!(response.status(), 201);
    assert!(response.successful() && !response.ok() && !response.failed());
    assert!(response.is_json() && response.is_mocked() && !response.is_cached());
    assert_eq!(response.json_key("server.tags.1")?, Some("b".to_owned()));
    assert_eq!(response.json_key::<String>("server.size")?, None);
    assert_eq!(response.json_key::<String>("server.missing.name")?, None);
    assert!(matches!(response.json_key::<u32>("server.name"), Err(Error::Decode(_))));
    assert_eq!(response.request::<CreateServer>().unwrap().name, "alpha");
    assert!(response.request::<Get>().is_none());
    assert_eq!(response.dto::<CreateServer>()?, Server { name: "alpha".into() });

    // A failed response still has a data object, but `dto_or_fail` refuses it...
    let error = send.dto_or_fail().await.unwrap_err();
    assert_eq!(error.status().unwrap(), 422);
    assert_eq!(
        error.response().unwrap().dto::<CreateServer>()?,
        Server { name: "alpha".into() }
    );
    Ok(())
}

#[derive(Debug, thiserror::Error)]
#[error("the API said no")]
struct ApiSaidNo;

/// An API that answers errors with a `200`.
#[derive(Clone)]
struct AlwaysOk;

impl Connector for AlwaysOk {
    fn resolve_base_url(&self) -> String {
        "https://ok.test".to_owned()
    }

    fn has_request_failed(&self, response: &Response) -> Option<bool> {
        Some(response.body().contains("error"))
    }

    fn get_request_exception(&self, _response: &Response) -> Option<BoxError> {
        Some(Box::new(ApiSaidNo))
    }

    fn plugins(&self) -> Vec<Box<dyn Plugin>> {
        vec![Box::new(AlwaysThrowOnErrors)]
    }
}

#[laravel::test]
async fn connectors_decide_what_failed_and_with_which_error() -> Result<()> {
    let mock_client = MockClient::new()
        .with(MockResponse::make("fine", 200))
        .with(MockResponse::make("error", 200))
        .with(MockResponse::make("missing", 404));

    AlwaysOk.send(Get("/")).with_mock_client(&mock_client).await?;

    let error = AlwaysOk
        .send(Get("/"))
        .with_mock_client(&mock_client)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "the API said no");
    assert_eq!(error.status().unwrap(), 200);
    let Error::Request(error) = error else {
        panic!("expected a request error, not {error:?}")
    };
    assert!(std::error::Error::source(&*error).unwrap().is::<ApiSaidNo>());

    // The connector's answer replaces the status...
    AlwaysOk.send(Get("/")).with_mock_client(&mock_client).await?;
    Ok(())
}

#[laravel::test]
async fn failed_responses_are_errors_only_once_thrown() -> Result<()> {
    let mock_client = MockClient::new().with_connector::<Api>(MockResponse::make("Nobody here", 404));

    let response = Api.send(Get("/users/1")).with_mock_client(&mock_client).await?;
    assert!(response.failed() && response.client_error() && !response.server_error());

    let called = AtomicU32::new(0);
    response.on_error(|_| {
        called.fetch_add(1, Ordering::Relaxed);
    });
    assert_eq!(called.into_inner(), 1);

    let error = response.throw().unwrap_err();
    assert_eq!(error.to_string(), "Not Found (404) Response: Nobody here");
    Ok(())
}

#[laravel::test(app = create)]
async fn requests_wait_for_their_delay(_app: Application) -> Result<()> {
    struct Slow;
    impl Request for Slow {
        fn method(&self) -> Method {
            Method::GET
        }
        fn resolve_endpoint(&self) -> String {
            "/slow".to_owned()
        }
        fn default_delay(&self) -> Option<Duration> {
            Some(Duration::from_millis(500))
        }
    }

    let sleeps = task::fake_sleep();
    let mock_client = MockClient::new().with_connector::<Api>(MockResponse::make("", 200));

    Api.send(Slow).with_mock_client(&mock_client).await?;
    Api.send(Slow)
        .with_mock_client(&mock_client)
        .with_delay(Duration::from_secs(2))
        .await?;
    Api.send(Get("/")).with_mock_client(&mock_client).await?;

    assert_eq!(sleeps.slept(), [Duration::from_millis(500), Duration::from_secs(2)]);
    Ok(())
}

#[laravel::test(app = create)]
async fn a_connectors_own_client_sends_its_requests(_app: Application) -> Result<()> {
    #[derive(Clone)]
    struct Custom(Client);
    impl Connector for Custom {
        fn resolve_base_url(&self) -> String {
            "https://custom.test".to_owned()
        }
        fn sender(&self) -> Option<Client> {
            Some(self.0.clone())
        }
    }

    let http = client::fake();
    Custom(Client::new().user_agent("Acme/1.0")).send(Get("/")).await?;

    http.assert_sent(|request| request.has_header("user-agent", "Acme/1.0"));
    Ok(())
}

#[laravel::test(app = create)]
async fn async_requests_start_at_once_and_reject_failed_responses(_app: Application) -> Result<()> {
    let http = client::fake().with("*/ok", 200).with("*/missing", 404);

    let ok = Api.send_async(Get("/ok"));
    let missing = Api.send_async(Get("/missing"));
    while http.sent().len() < 2 {
        tokio::task::yield_now().await;
    }

    assert!(ok.await?.ok());
    assert_eq!(missing.await.unwrap_err().status().unwrap(), 404);
    Ok(())
}

#[laravel::test(app = create)]
async fn solo_requests_need_no_connector(_app: Application) -> Result<()> {
    struct Status;
    impl Request for Status {
        fn method(&self) -> Method {
            Method::GET
        }
        fn resolve_endpoint(&self) -> String {
            "https://status.test/api".to_owned()
        }
    }
    impl SoloRequest for Status {}

    let http = client::fake();
    Status.send().await?;

    http.assert_sent(|request| request.url() == "https://status.test/api");
    Ok(())
}

#[test]
fn debug_output_leaves_out_secrets() -> Result<()> {
    let send = Api
        .send(Arc::new(Get("/")) as Arc<dyn Request>)
        .authenticate(saloon::TokenAuthenticator::new("secret"))
        .with_query("api_key", "secret")
        .with_header("x-key", "secret")
        .with_body(Body::json(json!({ "password": "secret" })));

    let output = format!("{send:?} {:?}", send.create_pending_request()?);
    assert!(output.contains("api_key") && !output.contains("secret"), "{output}");
    Ok(())
}
