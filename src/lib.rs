#![doc = include_str!("../README.md")]

mod auth;
mod body;
mod cache;
mod config;
mod connector;
mod error;
mod middleware;
mod mock;
pub mod oauth2;
mod pagination;
mod pending_request;
mod plugins;
mod pool;
mod rate_limit;
mod request;
mod response;
mod send;
mod sender;
mod store;

pub use laravel::http::client::Attachment;
pub use laravel::http::{Method, StatusCode};

pub use self::auth::{
    AccessTokenAuthenticator, Authenticator, BasicAuthenticator, HeaderAuthenticator, MultiAuthenticator,
    NullAuthenticator, QueryAuthenticator, TokenAuthenticator,
};
pub use self::body::{Body, MultipartValue};
pub use self::cache::Cacheable;
pub use self::config::Config;
pub use self::connector::{Connector, NullConnector};
pub use self::error::{BoxError, Error, FatalRequestError, RateLimitReachedError, RequestError, Result};
pub use self::middleware::{MiddlewarePipeline, PipeOptions, PipeOrder, RequestMiddleware, ResponseMiddleware};
pub use self::mock::{ExpectedRequest, Fixture, Mock, MockBody, MockClient, MockResponse, RecordedResponse};
pub use self::pagination::{CursorPagination, Page, Pagination, Paginator};
pub use self::pending_request::{PendingRequest, RequestProperties};
pub use self::plugins::{AcceptsJson, AlwaysThrowOnErrors, HasTimeout, Plugin, RequiresAuth};
pub use self::pool::Pool;
pub use self::rate_limit::{AllowedRequests, HasRateLimits, Limit};
pub use self::request::{CreatesDtoFromResponse, IntoRequest, Request, SoloRequest};
pub use self::response::Response;
pub use self::send::{Promise, SendRequest, SendsRequests};
pub use self::store::{ArrayStore, HeaderName, Headers, ParameterName, Query, StoreKey, UrlParameters};
