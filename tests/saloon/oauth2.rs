use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use laravel::Application;
use laravel::http::client;
use saloon::oauth2::{
    AuthorizationCodeGrant, ClientCredentialsGrant, GetAccessTokenRequest, GetClientCredentialsTokenBasicAuthRequest,
    HasOAuthConfig, OAuthConfig,
};
use saloon::{
    AccessTokenAuthenticator, Authenticator, Connector, Error, Method, MockClient, MockResponse, Request, Result,
    TokenAuthenticator,
};
use serde_json::json;

use crate::support::create;

/// A request that no test sends.
pub struct Unsent;

impl Request for Unsent {
    fn method(&self) -> Method {
        Method::GET
    }

    fn resolve_endpoint(&self) -> String {
        "/".to_owned()
    }
}

#[derive(Clone)]
struct Provider {
    config: OAuthConfig,
}

fn provider() -> Provider {
    Provider {
        config: OAuthConfig::new("id", "secret")
            .redirect_uri("https://app.test/callback")
            .authorize_endpoint("oauth/authorize?prompt=login")
            .token_endpoint("oauth/token")
            .user_endpoint("api/me")
            .default_scopes(["profile"]),
    }
}

impl Connector for Provider {
    fn resolve_base_url(&self) -> String {
        "https://provider.test".to_owned()
    }

    // A token request mustn't send the connector's own, maybe expired, token...
    fn default_auth(&self) -> Option<Box<dyn Authenticator>> {
        Some(Box::new(TokenAuthenticator::new("expired")))
    }
}

impl HasOAuthConfig for Provider {
    fn oauth_config(&self) -> OAuthConfig {
        self.config.clone()
    }
}

impl AuthorizationCodeGrant for Provider {}

#[test]
fn the_authorization_url_holds_the_configuration_and_a_random_state() -> Result<()> {
    let first = provider().get_authorization_url(&["email"])?;
    let second = provider().get_authorization_url(&["email"])?;
    assert_ne!(first.state, second.state);

    let url = laravel::http::client::reqwest::Url::parse(&first.url).unwrap();
    assert!(first.url.starts_with("https://provider.test/oauth/authorize?"));
    let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(
        query,
        [
            ("prompt", "login"),
            ("response_type", "code"),
            ("scope", "profile email"),
            ("client_id", "id"),
            ("redirect_uri", "https://app.test/callback"),
            ("state", &first.state),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .into()
    );
    Ok(())
}

#[laravel::test(app = create)]
async fn a_code_is_exchanged_for_a_token_that_can_be_refreshed(app: Application) -> Result<()> {
    let http = client::fake()
        .with(
            "*/oauth/token",
            client::sequence()
                .push(json!({ "access_token": "one", "refresh_token": "refresh", "expires_in": 3600 }))
                .push(json!({ "access_token": "two", "expires_in": "60" })),
        )
        .with("*/api/me", json!({ "name": "Sam" }));

    let first = AuthorizationCodeGrant::get_access_token(&provider(), "code", "state", "state").await?;
    assert_eq!((first.access_token(), first.refresh_token()), ("one", Some("refresh")));
    app.travel(Duration::from_secs(3599));
    assert!(!first.has_expired());
    app.travel(Duration::from_secs(2));
    assert!(first.has_expired());

    // The provider sent no new refresh token, so the old one stays valid...
    let second = provider().refresh_access_token(&first).await?;
    assert_eq!(
        (second.access_token(), second.refresh_token()),
        ("two", Some("refresh"))
    );
    assert!(!second.has_expired());

    let user = provider().get_user(&second).await?;
    assert_eq!(user.json_key("name")?, Some("Sam".to_owned()));

    let [exchange, refresh, user] = http.sent().try_into().unwrap();
    assert_eq!(exchange.method(), Method::POST);
    assert_eq!(exchange.header("authorization"), None);
    assert_eq!(exchange.header("accept"), Some("application/json"));
    assert_eq!(
        exchange.data(),
        json!({
            "grant_type": "authorization_code",
            "code": "code",
            "client_id": "id",
            "client_secret": "secret",
            "redirect_uri": "https://app.test/callback",
        })
    );
    assert_eq!(
        refresh.data(),
        json!({
            "grant_type": "refresh_token",
            "refresh_token": "refresh",
            "client_id": "id",
            "client_secret": "secret",
        })
    );
    assert_eq!(user.header("authorization"), Some("Bearer two"));
    Ok(())
}

#[laravel::test]
async fn invalid_states_configurations_and_tokens_are_refused() {
    let mock_client = MockClient::new().with_connector::<Provider>(MockResponse::make("denied", 400));
    let message = |error: Error| match error {
        Error::OAuth(message) => message,
        error => panic!("expected an OAuth2 error, not {error:?}"),
    };

    mock_client
        .scope(async {
            for (state, expected) in [("state", "other"), ("", ""), ("", "state"), ("state", "")] {
                let error = AuthorizationCodeGrant::get_access_token(&provider(), "code", state, expected)
                    .await
                    .unwrap_err();
                assert!(message(error).contains("state"));
            }

            let incomplete = Provider {
                config: OAuthConfig::new("id", "secret"),
            };
            assert!(message(incomplete.get_authorization_url(&[]).unwrap_err()).contains("redirect URI"));

            let without_refresh = AccessTokenAuthenticator::new("token", None, None);
            let error = provider().refresh_access_token(&without_refresh).await.unwrap_err();
            assert!(message(error).contains("refresh token"));
            mock_client.assert_nothing_sent();

            let error = AuthorizationCodeGrant::get_access_token(&provider(), "code", "state", "state")
                .await
                .unwrap_err();
            assert_eq!(error.status().unwrap(), 400);
            mock_client.assert_sent::<GetAccessTokenRequest>();
        })
        .await;
}

/// A provider that takes the client's credentials in a header.
#[derive(Clone)]
struct Machine {
    basic_auth: bool,
}

impl Connector for Machine {
    fn resolve_base_url(&self) -> String {
        "https://machine.test".to_owned()
    }
}

impl HasOAuthConfig for Machine {
    fn oauth_config(&self) -> OAuthConfig {
        OAuthConfig::new("id", "secret")
            .default_scopes(["read"])
            .request_modifier(|properties| {
                properties.headers.add("x-tenant", "acme");
            })
    }
}

impl ClientCredentialsGrant for Machine {
    fn resolve_access_token_request(&self, scopes: &[&str], config: &OAuthConfig) -> Arc<dyn Request> {
        if self.basic_auth {
            Arc::new(GetClientCredentialsTokenBasicAuthRequest::new(scopes, config))
        } else {
            Arc::new(saloon::oauth2::GetClientCredentialsTokenRequest::new(scopes, config))
        }
    }
}

#[laravel::test(app = create)]
async fn client_credentials_are_sent_in_the_body_or_a_header(_app: Application) -> Result<()> {
    let http = client::fake().with("machine.test/token", json!({ "access_token": "token" }));

    let authenticator = Machine { basic_auth: false }.get_access_token(&["write"]).await?;
    assert_eq!(authenticator, AccessTokenAuthenticator::new("token", None, None));
    Machine { basic_auth: true }.get_access_token(&["write"]).await?;

    let [body, header] = http.sent().try_into().unwrap();
    assert_eq!(
        body.data(),
        json!({
            "grant_type": "client_credentials",
            "client_id": "id",
            "client_secret": "secret",
            "scope": "read write",
        })
    );
    assert_eq!(body.header("authorization"), None);
    assert_eq!(body.header("x-tenant"), Some("acme"));
    assert_eq!(
        header.data(),
        json!({ "grant_type": "client_credentials", "scope": "read write" })
    );
    assert_eq!(header.header("authorization"), Some("Basic aWQ6c2VjcmV0"));
    Ok(())
}
