use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use laravel::context::Context;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};

use crate::{PendingRequest, Result};

/// Authenticates requests, usually by adding a header or query parameter.
///
/// Return one from [`Connector::default_auth`](crate::Connector::default_auth) or
/// [`Request::default_auth`](crate::Request::default_auth), or pass one to
/// [`SendRequest::authenticate`](crate::SendRequest::authenticate).
///
/// ```
/// use saloon::{Authenticator, PendingRequest, Result};
///
/// struct SignedAuthenticator { secret: String }
///
/// impl Authenticator for SignedAuthenticator {
///     fn set(&self, pending: &mut PendingRequest) -> Result<()> {
///         let signature = format!("{}:{}", pending.method, self.secret);
///         pending.headers.add("x-signature", signature);
///         Ok(())
///     }
/// }
/// ```
pub trait Authenticator: Send + Sync {
    /// Add the credentials to the request.
    ///
    /// # Errors
    ///
    /// An error stops the request, and the caller receives it.
    fn set(&self, pending: &mut PendingRequest) -> Result<()>;
}

/// Sends a token in the `Authorization` header, as in `Authorization: Bearer <token>`.
#[derive(Clone)]
pub struct TokenAuthenticator {
    token: String,
    prefix: String,
}

impl TokenAuthenticator {
    /// Authenticate with a bearer token.
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            prefix: "Bearer".to_owned(),
        }
    }

    /// Send this word before the token instead of `Bearer`. An empty prefix sends the token alone.
    #[must_use]
    pub fn prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = prefix.into();
        self
    }
}

impl Authenticator for TokenAuthenticator {
    fn set(&self, pending: &mut PendingRequest) -> Result<()> {
        let value = format!("{} {}", self.prefix, self.token);
        pending.headers.add("authorization", value.trim());
        Ok(())
    }
}

/// Sends a username and password with HTTP basic authentication.
#[derive(Clone)]
pub struct BasicAuthenticator {
    username: String,
    password: String,
}

impl BasicAuthenticator {
    /// Authenticate with a username and password.
    pub fn new(username: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            username: username.into(),
            password: password.into(),
        }
    }
}

impl Authenticator for BasicAuthenticator {
    fn set(&self, pending: &mut PendingRequest) -> Result<()> {
        let credentials = STANDARD.encode(format!("{}:{}", self.username, self.password));
        pending.headers.add("authorization", format!("Basic {credentials}"));
        Ok(())
    }
}

/// Sends a token as the whole value of a header.
#[derive(Clone)]
pub struct HeaderAuthenticator {
    access_token: String,
    header_name: String,
}

impl HeaderAuthenticator {
    /// Authenticate with a header, such as `X-Api-Key`.
    pub fn new(access_token: impl Into<String>, header_name: impl Into<String>) -> Self {
        Self {
            access_token: access_token.into(),
            header_name: header_name.into(),
        }
    }
}

impl Authenticator for HeaderAuthenticator {
    fn set(&self, pending: &mut PendingRequest) -> Result<()> {
        pending.headers.add(&self.header_name, &self.access_token);
        Ok(())
    }
}

/// Sends a token in a query parameter.
#[derive(Clone)]
pub struct QueryAuthenticator {
    parameter: String,
    value: String,
}

impl QueryAuthenticator {
    /// Authenticate with a query parameter, such as `api_key`.
    pub fn new(parameter: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            parameter: parameter.into(),
            value: value.into(),
        }
    }
}

impl Authenticator for QueryAuthenticator {
    fn set(&self, pending: &mut PendingRequest) -> Result<()> {
        pending.query.add(&self.parameter, &self.value);
        Ok(())
    }
}

/// Applies several authenticators, in order.
pub struct MultiAuthenticator(Vec<Box<dyn Authenticator>>);

impl MultiAuthenticator {
    /// Authenticate with all of these authenticators.
    #[must_use]
    pub fn new(authenticators: Vec<Box<dyn Authenticator>>) -> Self {
        Self(authenticators)
    }
}

impl Authenticator for MultiAuthenticator {
    fn set(&self, pending: &mut PendingRequest) -> Result<()> {
        self.0.iter().try_for_each(|authenticator| authenticator.set(pending))
    }
}

/// Sends no credentials, for a request that mustn't use its connector's authenticator.
#[derive(Debug, Clone, Copy)]
pub struct NullAuthenticator;

impl Authenticator for NullAuthenticator {
    fn set(&self, _pending: &mut PendingRequest) -> Result<()> {
        Ok(())
    }
}

/// An OAuth2 access token, with its refresh token and expiry if the provider sent them.
///
/// It serializes with serde, so an application can store it, such as encrypted in the database.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessTokenAuthenticator {
    access_token: String,
    refresh_token: Option<String>,
    expires_at: Option<Timestamp>,
}

impl AccessTokenAuthenticator {
    /// Authenticate with an access token.
    pub fn new(access_token: impl Into<String>, refresh_token: Option<String>, expires_at: Option<Timestamp>) -> Self {
        Self {
            access_token: access_token.into(),
            refresh_token,
            expires_at,
        }
    }

    /// The access token.
    #[must_use]
    pub fn access_token(&self) -> &str {
        &self.access_token
    }

    /// The refresh token, if the provider sent one.
    #[must_use]
    pub fn refresh_token(&self) -> Option<&str> {
        self.refresh_token.as_deref()
    }

    /// When the access token expires, if the provider said so.
    #[must_use]
    pub fn expires_at(&self) -> Option<Timestamp> {
        self.expires_at
    }

    /// Whether the access token has expired. A token without an expiry never has.
    #[must_use]
    pub fn has_expired(&self) -> bool {
        self.expires_at.is_some_and(|expires_at| expires_at <= now())
    }

    /// Whether the token has a refresh token, for
    /// [`refresh_access_token`](crate::oauth2::AuthorizationCodeGrant::refresh_access_token).
    #[must_use]
    pub fn is_refreshable(&self) -> bool {
        self.refresh_token.is_some()
    }
}

impl Authenticator for AccessTokenAuthenticator {
    fn set(&self, pending: &mut PendingRequest) -> Result<()> {
        TokenAuthenticator::new(&self.access_token).set(pending)
    }
}

/// The application's time, which tests can move, or the system's outside an application.
pub(crate) fn now() -> Timestamp {
    match Context::current() {
        Some(_) => laravel::now().timestamp(),
        None => Timestamp::now(),
    }
}

impl fmt::Debug for TokenAuthenticator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenAuthenticator")
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for BasicAuthenticator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BasicAuthenticator")
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for HeaderAuthenticator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HeaderAuthenticator")
            .field("header_name", &self.header_name)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for QueryAuthenticator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QueryAuthenticator")
            .field("parameter", &self.parameter)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for MultiAuthenticator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MultiAuthenticator({})", self.0.len())
    }
}

impl fmt::Debug for AccessTokenAuthenticator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccessTokenAuthenticator")
            .field("refreshable", &self.is_refreshable())
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}
