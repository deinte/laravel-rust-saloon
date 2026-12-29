use std::path::Path;

use laravel::Application;
use laravel::http::client;
use laravel::testing::MakesHttpRequests as _;
use saloon::{
    Error, ExpectedRequest, Fixture, Method, MockClient, MockResponse, PendingRequest, Request, Result,
    SendsRequests as _,
};
use serde_json::{Value, json};
use spatie_temporary_directory::TemporaryDirectory;

use crate::support::{Api, Get, create};

struct Delete(u32);

impl Request for Delete {
    fn method(&self) -> Method {
        Method::DELETE
    }

    fn resolve_endpoint(&self) -> String {
        format!("/users/{}", self.0)
    }
}

#[laravel::test]
async fn responses_match_by_request_then_connector_then_url_then_sequence() -> Result<()> {
    async fn body(mock_client: &MockClient) -> Result<String> {
        let response = Api.send(Get("/users")).with_mock_client(mock_client).await?;
        Ok(response.body().into_owned())
    }
    let sequence = || MockClient::new().with(MockResponse::make("sequence", 200));
    let url = || sequence().with_url("api.test/*/users", MockResponse::make("url", 200));
    let connector = || url().with_connector::<Api>(MockResponse::make("connector", 200));
    let request = || connector().with_request::<Get>(MockResponse::make("request", 200));

    assert_eq!(body(&request()).await?, "request");
    assert_eq!(body(&connector()).await?, "connector");
    assert_eq!(body(&url()).await?, "url");
    assert_eq!(body(&sequence()).await?, "sequence");
    Ok(())
}

#[laravel::test]
async fn an_empty_mock_client_never_reaches_the_network() -> Result<()> {
    let mock_client = MockClient::new().with(MockResponse::make("only", 200));

    Api.send(Get("/a")).with_mock_client(&mock_client).await?;
    let error = Api.send(Get("/b")).with_mock_client(&mock_client).await.unwrap_err();

    assert_eq!(
        error.to_string(),
        "no mock response was found for the request GET https://api.test/v1/b"
    );
    Ok(())
}

#[laravel::test]
async fn callbacks_answer_from_the_request() -> Result<()> {
    let mock_client = MockClient::new().with_connector::<Api>(|pending: &PendingRequest| {
        let status = if pending.method == Method::DELETE { 204 } else { 200 };
        MockResponse::make("", status)
    });

    let response = Api.send(Delete(1)).with_mock_client(&mock_client).await?;
    assert_eq!(response.status(), 204);
    let response = Api.send(Get("/")).with_mock_client(&mock_client).await?;
    assert_eq!(response.status(), 200);
    Ok(())
}

async fn sent() -> MockClient {
    let mock_client = MockClient::new().with_connector::<Api>(MockResponse::make(json!({ "ok": true }), 200));
    Api.send(Get("/users?page=2"))
        .with_mock_client(&mock_client)
        .await
        .unwrap();
    Api.send(Delete(5)).with_mock_client(&mock_client).await.unwrap();

    mock_client
}

#[laravel::test]
async fn assertions_pass_for_what_was_sent() {
    let mock_client = sent().await;

    mock_client.assert_sent::<Get>();
    mock_client.assert_sent_to("*/users/5");
    mock_client.assert_sent_with(|request: &Delete, response| request.0 == 5 && response.ok());
    mock_client.assert_sent_json::<Get>(&json!({ "ok": true }));
    mock_client.assert_not_sent::<crate::oauth2::Unsent>();
    mock_client.assert_not_sent_to("*/teams");
    mock_client.assert_sent_count(2);
    mock_client.assert_sent_count_of::<Delete>(1);
    mock_client.assert_sent_in_order(&[ExpectedRequest::of::<Get>(), ExpectedRequest::to("*/users/*")]);
    assert_eq!(mock_client.last_response().unwrap().request::<Delete>().unwrap().0, 5);
    MockClient::new().assert_nothing_sent();
}

#[laravel::test]
#[should_panic(
    expected = "expected a request to `*/teams` to be sent; sent: GET https://api.test/v1/users?page=2, DELETE"
)]
async fn a_missing_request_fails_the_assertion() {
    sent().await.assert_sent_to("*/teams");
}

#[laravel::test]
#[should_panic(expected = "to be sent in order")]
async fn another_order_fails_the_assertion() {
    let expected = [ExpectedRequest::of::<Delete>(), ExpectedRequest::of::<Get>()];
    sent().await.assert_sent_in_order(&expected);
}

#[laravel::test]
#[should_panic(expected = "expected a matching")]
async fn a_request_with_other_data_fails_the_assertion() {
    sent().await.assert_sent_with(|request: &Delete, _| request.0 == 6);
}

fn create_with_route() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/users", async || -> laravel::Result<String> {
                    let response = Api.send(Get("/users")).await?;
                    let later = Api.send_async(Get("/later")).await?;
                    Ok(format!("{} {}", response.body(), later.body()))
                });
            });
        })
        .create()
}

#[laravel::test(app = create_with_route)]
async fn a_scope_mocks_the_requests_of_the_code_it_calls(app: Application) {
    let http = client::fake();
    let mock_client = MockClient::new().with_connector::<Api>(MockResponse::make("mocked", 200));

    let response = mock_client.scope(async { app.get("/users").await }).await;

    response.assert_ok().assert_see("mocked mocked");
    mock_client.assert_sent_count(2);
    http.assert_nothing_sent();
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[laravel::test(app = create)]
async fn a_fixture_records_the_first_response_and_replays_it(_app: Application) -> Result<()> {
    let directory = TemporaryDirectory::make().unwrap().delete_when_destroyed(true);
    let http = client::fake().with(
        "*",
        client::response()
            .status(201)
            .header("Set-Cookie", "session=secret")
            .header("x-kept", "yes")
            .json(json!({ "users": [{ "name": "Sam", "email": "sam@real.test" }] })),
    );
    let mock_client = MockClient::new().fixture_path(directory.path()).with_request::<Get>(
        Fixture::new("users/index")
            .sensitive_header("set-cookie", "REDACTED")
            .sensitive_json_parameter("email", "user@example.com")
            .before_save(|recorded| recorded.headers.push(("x-saved".to_owned(), "yes".to_owned()))),
    );

    let recorded = Api.send(Get("/users")).with_mock_client(&mock_client).await?;
    assert!(!recorded.is_mocked());
    assert_eq!(recorded.json_key("users.0.email")?, Some("sam@real.test".to_owned()));

    let file = read(&directory.path().join("users/index.json"));
    assert_eq!(file["statusCode"], 201);
    assert_eq!(file["headers"]["set-cookie"], "REDACTED");
    assert_eq!(file["headers"]["x-saved"], "yes");
    assert!(!file.to_string().contains("real.test"));

    let replayed = Api.send(Get("/users")).with_mock_client(&mock_client).await?;
    assert!(replayed.is_mocked());
    assert_eq!(replayed.status(), 201);
    assert_eq!(replayed.header("x-kept"), Some("yes"));
    assert_eq!(replayed.json_key("users.0.name")?, Some("Sam".to_owned()));
    assert_eq!(replayed.json_key("users.0.email")?, Some("user@example.com".to_owned()));

    http.assert_sent_count(1);
    mock_client.assert_sent_count(2);
    Ok(())
}

#[laravel::test(app = create)]
async fn binary_fixtures_survive_the_round_trip(_app: Application) -> Result<()> {
    let directory = TemporaryDirectory::make().unwrap().delete_when_destroyed(true);
    let image = vec![0x89, b'P', b'N', b'G', 0xff, 0x00];
    let _http = client::fake().with("*", client::response().body(image.clone()));
    let mock_client = MockClient::new()
        .fixture_path(directory.path())
        .with_request::<Get>(MockResponse::fixture("image"));

    Api.send(Get("/image")).with_mock_client(&mock_client).await?;
    assert_eq!(read(&directory.path().join("image.json"))["encoding"], "base64");

    let replayed = Api.send(Get("/image")).with_mock_client(&mock_client).await?;
    assert_eq!(replayed.bytes(), &image);
    Ok(())
}

/// Files as Saloon PHP writes them, with an empty list for no headers and a list for a repeated header.
#[laravel::test]
async fn fixtures_of_saloon_php_can_be_read_and_changed() -> Result<()> {
    let directory = TemporaryDirectory::make().unwrap().delete_when_destroyed(true);
    std::fs::write(
        directory.path().join("empty.json"),
        r#"{ "statusCode": 204, "headers": [], "data": "", "context": [] }"#,
    )
    .unwrap();
    std::fs::write(
        directory.path().join("user.json"),
        r#"{ "statusCode": 200, "headers": { "Vary": ["Accept", "Origin"] }, "data": "{\"user\":{\"name\":\"Sam\"}}", "context": [] }"#,
    )
    .unwrap();
    let mock_client = MockClient::new()
        .fixture_path(directory.path())
        .with(Fixture::new("empty"))
        .with(
            Fixture::new("user")
                .merge("user.roles.0", "admin")
                .merge("user.team.id", 7)
                .through(|mut body| {
                    body["user"]["name"] = "Alex".into();
                    body
                }),
        );

    let empty = Api.send(Get("/")).with_mock_client(&mock_client).await?;
    assert_eq!((empty.status().as_u16(), empty.headers().len()), (204, 0));

    let user = Api.send(Get("/")).with_mock_client(&mock_client).await?;
    assert_eq!(user.headers().get_all("vary").iter().count(), 2);
    assert_eq!(
        user.json::<Value>()?,
        json!({ "user": { "name": "Alex", "roles": { "0": "admin" }, "team": { "id": 7 } } })
    );
    Ok(())
}

#[laravel::test(app = create)]
async fn a_missing_fixture_may_fail_instead_of_being_recorded(_app: Application) {
    let http = client::fake();
    let mock_client = MockClient::new()
        .throw_on_missing_fixtures()
        .with(Fixture::new("missing").directory("/nonexistent"));

    let error = Api.send(Get("/")).with_mock_client(&mock_client).await.unwrap_err();

    assert!(matches!(error, Error::Fixture { name, .. } if name == "missing"));
    http.assert_nothing_sent();
}
