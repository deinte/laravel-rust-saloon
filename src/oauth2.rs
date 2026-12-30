//! OAuth2 grants for connectors.
//!
//! A connector describes its provider with [`HasOAuthConfig`], and adds a grant by implementing
//! [`AuthorizationCodeGrant`] or [`ClientCredentialsGrant`], whose methods all have defaults:
//!
//! ```no_run
//! use saloon::Connector;
//! use saloon::oauth2::{AuthorizationCodeGrant, HasOAuthConfig, OAuthConfig};
//!
//! #[derive(Clone)]
//! struct Spotify;
//!
//! impl Connector for Spotify {
//!     fn resolve_base_url(&self) -> String { "https://accounts.spotify.com".to_owned() }
//! }
//!
//! impl HasOAuthConfig for Spotify {
//!     fn oauth_config(&self) -> OAuthConfig {
//!         OAuthConfig::new("client-id", "client-secret")
//!             .redirect_uri("https://example.com/callback")
//!             .token_endpoint("/api/token")
//!     }
//! }
//!
//! impl AuthorizationCodeGrant for Spotify {}
//!
//! # async fn example(code: &str, state: &str, session_state: &str) -> saloon::Result<()> {
//! // Keep the state in the session, and redirect the user to the URL...
//! let authorization = Spotify.get_authorization_url(&["user-read-email"])?;
//!
//! // When the user comes back...
//! let mut authenticator = Spotify.get_access_token(code, state, session_state).await?;
//!
//! // Later...
//! if authenticator.has_expired() {
//!     authenticator = Spotify.refresh_access_token(&authenticator).await?;
//! }
//! # Ok(()) }
//! ```

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use laravel::http::Method;
use serde::Deserialize;
use serde_json::Value;
use url::Url;

use crate::pending_request::join;
use crate::{
    AcceptsJson, AccessTokenAuthenticator, Authenticator, BasicAuthenticator, Body, Connector, Error,
    NullAuthenticator, Plugin, Query, Request, RequestProperties, Response, Result, SendRequest, SendsRequests,
};

type RequestModifier = Arc<dyn Fn(&mut RequestProperties) + Send + Sync>;

/// A provider's OAuth2 credentials and endpoints.
#[derive(Clone)]
#[must_use]
pub struct OAuthConfig {
    client_id: String,
    client_secret: String,
    redirect_uri: String,
    authorize_endpoint: String,
    token_endpoint: String,
    user_endpoint: String,
    default_scopes: Vec<String>,
    scope_separator: String,
    request_modifier: Option<RequestModifier>,
}

impl OAuthConfig {
    /// The credentials of your application, with the endpoints `authorize`, `token`, and `user`.
    pub fn new(client_id: impl Into<String>, client_secret: impl Into<String>) -> Self {
        Self {
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            redirect_uri: String::new(),
            authorize_endpoint: "authorize".to_owned(),
            token_endpoint: "token".to_owned(),
            user_endpoint: "user".to_owned(),
            default_scopes: Vec::new(),
            scope_separator: " ".to_owned(),
            request_modifier: None,
        }
    }

    /// Where the provider sends the user back to.
    pub fn redirect_uri(mut self, redirect_uri: impl Into<String>) -> Self {
        self.redirect_uri = redirect_uri.into();
        self
    }

    /// The endpoint where the user gives permission, relative to the connector's base URL, or a whole URL.
    pub fn authorize_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.authorize_endpoint = endpoint.into();
        self
    }

    /// The endpoint for access tokens, relative to the connector's base URL, or a whole URL.
    pub fn token_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.token_endpoint = endpoint.into();
        self
    }

    /// The endpoint for the user, relative to the connector's base URL, or a whole URL.
    pub fn user_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.user_endpoint = endpoint.into();
        self
    }

    /// Scopes to always ask for.
    pub fn default_scopes(mut self, scopes: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.default_scopes = scopes.into_iter().map(Into::into).collect();
        self
    }

    /// What to put between scopes instead of a space.
    pub fn scope_separator(mut self, separator: impl Into<String>) -> Self {
        self.scope_separator = separator.into();
        self
    }

    /// Change every OAuth2 request, such as to add a header or a field that the provider needs.
    pub fn request_modifier(mut self, modifier: impl Fn(&mut RequestProperties) + Send + Sync + 'static) -> Self {
        self.request_modifier = Some(Arc::new(modifier));
        self
    }

    fn validate(&self) -> Result<()> {
        if self.client_id.is_empty() {
            return Err(Error::OAuth("the client ID is empty".to_owned()));
        }
        if self.client_secret.is_empty() {
            return Err(Error::OAuth("the client secret is empty".to_owned()));
        }

        Ok(())
    }

    fn validate_with_redirect(&self) -> Result<()> {
        self.validate()?;
        if self.redirect_uri.is_empty() {
            return Err(Error::OAuth("the redirect URI is empty".to_owned()));
        }

        Ok(())
    }

    fn scope(&self, scopes: &[&str]) -> String {
        self.default_scopes
            .iter()
            .map(String::as_str)
            .chain(scopes.iter().copied())
            .collect::<Vec<_>>()
            .join(&self.scope_separator)
    }

    fn modify<R>(&self, mut send: SendRequest<R>) -> SendRequest<R> {
        if let Some(modifier) = &self.request_modifier {
            modifier(send.properties_mut());
        }

        send
    }
}

impl fmt::Debug for OAuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthConfig")
            .field("client_id", &self.client_id)
            .field("redirect_uri", &self.redirect_uri)
            .field("authorize_endpoint", &self.authorize_endpoint)
            .field("token_endpoint", &self.token_endpoint)
            .field("user_endpoint", &self.user_endpoint)
            .field("default_scopes", &self.default_scopes)
            .finish_non_exhaustive()
    }
}

/// A connector whose provider uses OAuth2.
pub trait HasOAuthConfig: Connector {
    /// The provider's credentials and endpoints.
    fn oauth_config(&self) -> OAuthConfig;
}

/// Where to send a user for permission, from [`AuthorizationCodeGrant::get_authorization_url`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AuthorizationUrl {
    /// The URL to redirect the user to.
    pub url: String,
    /// The random state in the URL. Keep it in the user's session, and pass it to
    /// [`get_access_token`](AuthorizationCodeGrant::get_access_token) when the user comes back.
    pub state: String,
}

/// The authorization code grant, with which users give your application permission.
pub trait AuthorizationCodeGrant: HasOAuthConfig + SendsRequests {
    /// The URL where the user gives permission, for the default scopes and these.
    ///
    /// # Errors
    ///
    /// Fails when the configuration isn't complete, or when its URL isn't valid.
    fn get_authorization_url(&self, scopes: &[&str]) -> Result<AuthorizationUrl> {
        let config = self.oauth_config();
        config.validate_with_redirect()?;

        let state = laravel::str::random(32);
        let mut url = Url::parse(&join(&self.resolve_base_url(), &config.authorize_endpoint))?;
        let scope = config.scope(scopes);
        let mut query = url.query_pairs_mut();
        query.append_pair("response_type", "code");
        if !scope.is_empty() {
            query.append_pair("scope", &scope);
        }
        query
            .append_pair("client_id", &config.client_id)
            .append_pair("redirect_uri", &config.redirect_uri)
            .append_pair("state", &state);
        drop(query);

        Ok(AuthorizationUrl { url: url.into(), state })
    }

    /// Exchange the code that the provider sent back for an access token.
    ///
    /// `state` is the one that came back with the code, and `expected_state` the one from the user's session.
    ///
    /// # Errors
    ///
    /// Fails when the states differ or are empty, when the configuration isn't complete, or when the provider refuses.
    fn get_access_token(
        &self,
        code: &str,
        state: &str,
        expected_state: &str,
    ) -> impl Future<Output = Result<AccessTokenAuthenticator>> + Send {
        async move {
            let config = self.oauth_config();
            config.validate_with_redirect()?;
            if state.is_empty() || state != expected_state {
                return Err(Error::OAuth("the state isn't the one that was expected".to_owned()));
            }

            let request = self.resolve_access_token_request(code, &config);
            let response = config.modify(self.send(request)).await?.throw()?;

            create_oauth_authenticator(&response, None)
        }
    }

    /// Exchange a refresh token for a new access token. The new authenticator keeps the old refresh token when the
    /// provider doesn't send another.
    ///
    /// # Errors
    ///
    /// Fails when there is no refresh token, when the configuration isn't complete, or when the provider refuses.
    fn refresh_access_token(
        &self,
        authenticator: &AccessTokenAuthenticator,
    ) -> impl Future<Output = Result<AccessTokenAuthenticator>> + Send {
        async move {
            let config = self.oauth_config();
            config.validate_with_redirect()?;
            let refresh_token = authenticator
                .refresh_token()
                .ok_or_else(|| Error::OAuth("the authenticator has no refresh token".to_owned()))?;

            let request = self.resolve_refresh_token_request(refresh_token, &config);
            let response = config.modify(self.send(request)).await?.throw()?;

            create_oauth_authenticator(&response, Some(refresh_token))
        }
    }

    /// Request the user that an access token belongs to.
    ///
    /// # Errors
    ///
    /// Fails when the request does.
    fn get_user(&self, authenticator: &AccessTokenAuthenticator) -> impl Future<Output = Result<Response>> + Send {
        async move {
            let config = self.oauth_config();
            let request = self.resolve_user_request(&config);

            config
                .modify(self.send(request).authenticate(authenticator.clone()))
                .await
        }
    }

    /// The request for an access token.
    fn resolve_access_token_request(&self, code: &str, config: &OAuthConfig) -> Arc<dyn Request> {
        Arc::new(GetAccessTokenRequest::new(code, config))
    }

    /// The request for a refreshed access token.
    fn resolve_refresh_token_request(&self, refresh_token: &str, config: &OAuthConfig) -> Arc<dyn Request> {
        Arc::new(GetRefreshTokenRequest::new(refresh_token, config))
    }

    /// The request for the user.
    fn resolve_user_request(&self, config: &OAuthConfig) -> Arc<dyn Request> {
        Arc::new(GetUserRequest::new(config))
    }
}

/// The client credentials grant, with which your application authenticates as itself.
pub trait ClientCredentialsGrant: HasOAuthConfig + SendsRequests {
    /// Request an access token for the default scopes and these.
    ///
    /// # Errors
    ///
    /// Fails when the configuration isn't complete, or when the provider refuses.
    fn get_access_token(&self, scopes: &[&str]) -> impl Future<Output = Result<AccessTokenAuthenticator>> + Send {
        async move {
            let config = self.oauth_config();
            config.validate()?;

            let request = self.resolve_access_token_request(scopes, &config);
            let response = config.modify(self.send(request)).await?.throw()?;

            create_oauth_authenticator(&response, None)
        }
    }

    /// The request for an access token, which sends the credentials in its body. For a provider that wants them in an
    /// `Authorization` header, return a [`GetClientCredentialsTokenBasicAuthRequest`].
    fn resolve_access_token_request(&self, scopes: &[&str], config: &OAuthConfig) -> Arc<dyn Request> {
        Arc::new(GetClientCredentialsTokenRequest::new(scopes, config))
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<Value>,
}

fn create_oauth_authenticator(
    response: &Response,
    fallback_refresh_token: Option<&str>,
) -> Result<AccessTokenAuthenticator> {
    let token: TokenResponse = response.json()?;
    // Some providers send the number as text...
    let expires_in = token.expires_in.and_then(|expires_in| match expires_in {
        Value::String(seconds) => seconds.parse().ok(),
        seconds => seconds.as_u64(),
    });
    let expires_at = expires_in.and_then(|seconds| crate::auth::now().checked_add(Duration::from_secs(seconds)).ok());
    let refresh_token = token
        .refresh_token
        .or_else(|| fallback_refresh_token.map(ToOwned::to_owned));

    Ok(AccessTokenAuthenticator::new(
        token.access_token,
        refresh_token,
        expires_at,
    ))
}

macro_rules! token_request {
    ($(#[$documentation:meta])* $name:ident, $authenticator:expr) => {
        $(#[$documentation])*
        pub struct $name {
            fields: Query,
            config: OAuthConfig,
        }

        impl Request for $name {
            fn method(&self) -> Method {
                Method::POST
            }

            fn resolve_endpoint(&self) -> String {
                self.config.token_endpoint.clone()
            }

            fn default_body(&self) -> Option<Body> {
                Some(Body::form(self.fields.clone()))
            }

            fn default_auth(&self) -> Option<Box<dyn Authenticator>> {
                let authenticator: fn(&OAuthConfig) -> Box<dyn Authenticator> = $authenticator;
                Some(authenticator(&self.config))
            }

            fn plugins(&self) -> Vec<Box<dyn Plugin>> {
                vec![Box::new(AcceptsJson)]
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(stringify!($name)).field("config", &self.config).finish_non_exhaustive()
            }
        }
    };
}

token_request! {
    /// Exchanges an authorization code for an access token.
    GetAccessTokenRequest, |_| Box::new(NullAuthenticator)
}

token_request! {
    /// Exchanges a refresh token for an access token.
    GetRefreshTokenRequest, |_| Box::new(NullAuthenticator)
}

token_request! {
    /// Requests an access token with the client's credentials in the body.
    GetClientCredentialsTokenRequest, |_| Box::new(NullAuthenticator)
}

token_request! {
    /// Requests an access token with the client's credentials in an `Authorization` header.
    GetClientCredentialsTokenBasicAuthRequest, |config| {
        Box::new(BasicAuthenticator::new(&config.client_id, &config.client_secret))
    }
}

impl GetAccessTokenRequest {
    /// Exchange this code.
    #[must_use]
    pub fn new(code: &str, config: &OAuthConfig) -> Self {
        Self {
            fields: Query::from([
                ("grant_type", "authorization_code"),
                ("code", code),
                ("client_id", &config.client_id),
                ("client_secret", &config.client_secret),
                ("redirect_uri", &config.redirect_uri),
            ]),
            config: config.clone(),
        }
    }
}

impl GetRefreshTokenRequest {
    /// Exchange this refresh token.
    #[must_use]
    pub fn new(refresh_token: &str, config: &OAuthConfig) -> Self {
        Self {
            fields: Query::from([
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
                ("client_id", &config.client_id),
                ("client_secret", &config.client_secret),
            ]),
            config: config.clone(),
        }
    }
}

impl GetClientCredentialsTokenRequest {
    /// Ask for the default scopes and these.
    #[must_use]
    pub fn new(scopes: &[&str], config: &OAuthConfig) -> Self {
        Self {
            fields: Query::from([
                ("grant_type", "client_credentials"),
                ("client_id", &config.client_id),
                ("client_secret", &config.client_secret),
                ("scope", &config.scope(scopes)),
            ]),
            config: config.clone(),
        }
    }
}

impl GetClientCredentialsTokenBasicAuthRequest {
    /// Ask for the default scopes and these.
    #[must_use]
    pub fn new(scopes: &[&str], config: &OAuthConfig) -> Self {
        Self {
            fields: Query::from([("grant_type", "client_credentials"), ("scope", &config.scope(scopes))]),
            config: config.clone(),
        }
    }
}

/// Requests the user that an access token belongs to.
#[derive(Debug)]
pub struct GetUserRequest {
    config: OAuthConfig,
}

impl GetUserRequest {
    /// Request the user from the config's endpoint.
    #[must_use]
    pub fn new(config: &OAuthConfig) -> Self {
        Self { config: config.clone() }
    }
}

impl Request for GetUserRequest {
    fn method(&self) -> Method {
        Method::GET
    }

    fn resolve_endpoint(&self) -> String {
        self.config.user_endpoint.clone()
    }

    fn plugins(&self) -> Vec<Box<dyn Plugin>> {
        vec![Box::new(AcceptsJson)]
    }
}
