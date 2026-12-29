use std::time::Duration;

use laravel::Application;
use laravel::time::Timestamp;
use saloon::{
    AccessTokenAuthenticator, Authenticator, BasicAuthenticator, Connector, Error, HeaderAuthenticator, Method,
    MockClient, MockResponse, MultiAuthenticator, NullAuthenticator, PendingRequest, Plugin, QueryAuthenticator,
    Request, RequiresAuth, Result, SendsRequests as _, TokenAuthenticator,
};

use crate::support::{Api, Get, create};

fn authenticated(authenticator: impl Authenticator + 'static) -> PendingRequest {
    Api.send(Get("/"))
        .authenticate(authenticator)
        .create_pending_request()
        .unwrap()
}

#[test]
fn authenticators_add_their_credentials() {
    let token = authenticated(TokenAuthenticator::new("abc"));
    assert_eq!(token.headers.get("Authorization"), Some("Bearer abc"));

    let prefixed = authenticated(TokenAuthenticator::new("abc").prefix("Token"));
    assert_eq!(prefixed.headers.get("Authorization"), Some("Token abc"));

    let bare = authenticated(TokenAuthenticator::new("abc").prefix(""));
    assert_eq!(bare.headers.get("Authorization"), Some("abc"));

    // The example of RFC 7617...
    let basic = authenticated(BasicAuthenticator::new("Aladdin", "open sesame"));
    assert_eq!(
        basic.headers.get("Authorization"),
        Some("Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ==")
    );

    let header = authenticated(HeaderAuthenticator::new("abc", "X-Api-Key"));
    assert_eq!(header.headers.get("x-api-key"), Some("abc"));

    let query = authenticated(QueryAuthenticator::new("api_key", "abc"));
    assert_eq!(query.uri().unwrap().query(), Some("api_key=abc"));

    let multi = authenticated(MultiAuthenticator::new(vec![
        Box::new(TokenAuthenticator::new("abc")),
        Box::new(HeaderAuthenticator::new("key", "X-Api-Key")),
    ]));
    assert_eq!(multi.headers.get("authorization"), Some("Bearer abc"));
    assert_eq!(multi.headers.get("x-api-key"), Some("key"));
}

#[derive(Clone)]
struct Private;

impl Connector for Private {
    fn resolve_base_url(&self) -> String {
        "https://private.test".to_owned()
    }

    fn default_auth(&self) -> Option<Box<dyn Authenticator>> {
        Some(Box::new(TokenAuthenticator::new("connector")))
    }
}

struct OwnAuth;

impl Request for OwnAuth {
    fn method(&self) -> Method {
        Method::GET
    }

    fn resolve_endpoint(&self) -> String {
        "/".to_owned()
    }

    fn default_auth(&self) -> Option<Box<dyn Authenticator>> {
        Some(Box::new(TokenAuthenticator::new("request")))
    }
}

#[test]
fn the_send_wins_over_the_request_and_the_request_over_the_connector() -> Result<()> {
    let authorization = |pending: PendingRequest| pending.headers.get("authorization").map(ToOwned::to_owned);

    let connector = Private.create_pending_request(Get("/"))?;
    assert_eq!(authorization(connector).as_deref(), Some("Bearer connector"));

    let request = Private.create_pending_request(OwnAuth)?;
    assert_eq!(authorization(request).as_deref(), Some("Bearer request"));

    let send = Private.send(OwnAuth).authenticate(TokenAuthenticator::new("send"));
    assert_eq!(
        authorization(send.create_pending_request()?).as_deref(),
        Some("Bearer send")
    );

    let none = Private.send(Get("/")).authenticate(NullAuthenticator);
    assert_eq!(authorization(none.create_pending_request()?), None);
    Ok(())
}

#[laravel::test]
async fn required_authentication_fails_before_sending() -> Result<()> {
    struct Me;
    impl Request for Me {
        fn method(&self) -> Method {
            Method::GET
        }
        fn resolve_endpoint(&self) -> String {
            "/me".to_owned()
        }
        fn plugins(&self) -> Vec<Box<dyn Plugin>> {
            vec![Box::new(RequiresAuth)]
        }
    }

    let mock_client = MockClient::new().with(MockResponse::make("", 200));

    let error = Api.send(Me).with_mock_client(&mock_client).await.unwrap_err();
    assert!(matches!(error, Error::MissingAuthenticator(name) if name.ends_with("Me")));
    mock_client.assert_nothing_sent();

    Private.send(Me).with_mock_client(&mock_client).await?;
    mock_client.assert_sent::<Me>();
    Ok(())
}

#[laravel::test(app = create)]
async fn access_tokens_expire_and_survive_serialization(app: Application) -> Result<()> {
    let expires_at: Timestamp = laravel::now().timestamp().checked_add(Duration::from_secs(60)).unwrap();
    let authenticator = AccessTokenAuthenticator::new("access", Some("refresh".to_owned()), Some(expires_at));

    let stored = serde_json::to_string(&authenticator).unwrap();
    assert_eq!(
        serde_json::from_str::<AccessTokenAuthenticator>(&stored).unwrap(),
        authenticator
    );
    assert!(!format!("{authenticator:?}").contains("access\""));

    assert!(authenticator.is_refreshable() && !authenticator.has_expired());
    app.travel(Duration::from_secs(61));
    assert!(authenticator.has_expired());
    assert!(!AccessTokenAuthenticator::new("access", None, None).has_expired());

    let mock_client = MockClient::new().with(MockResponse::make("", 200));
    let response = Api
        .send(Get("/"))
        .authenticate(authenticator)
        .with_mock_client(&mock_client)
        .await?;
    assert_eq!(
        response.pending_request().headers.get("authorization"),
        Some("Bearer access")
    );
    Ok(())
}
