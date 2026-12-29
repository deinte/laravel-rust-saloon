# Laravel Rust Saloon

Build API integrations and SDKs for [Laravel Rust](https://laravel.com/rust) with connectors and requests, in the style of [Saloon PHP](https://github.com/saloonphp/saloon) v3.

A connector describes an API, and each request describes one of its endpoints. The package adds authentication, OAuth2, middleware, retries, pagination, caching, rate limits, and mocking. Requests go through `laravel::http::client`, and caching and rate limits use `laravel::cache`, so your application's configuration, logging, and `client::fake()` keep working.

This is a community package. It isn't affiliated with Saloon or Laravel.

## Installation

The package needs `laravel-rust` 0.7 and Rust 1.99. It isn't on crates.io yet, so add it from GitHub:

```sh
cargo add laravel-rust-saloon --git https://github.com/deinte/laravel-rust-saloon
```

The library's name is `saloon`. It needs no service provider.

## Quick start

```rust
use saloon::{Authenticator, Connector, CreatesDtoFromResponse, Headers, Method, Request, Response, Result};
use saloon::{SendsRequests as _, TokenAuthenticator};
use serde::Deserialize;

// The API...
#[derive(Clone)]
pub struct GitHub {
    pub token: String,
}

impl Connector for GitHub {
    fn resolve_base_url(&self) -> String {
        "https://api.github.com".to_owned()
    }

    fn default_headers(&self) -> Headers {
        Headers::from([("Accept", "application/vnd.github+json")])
    }

    fn default_auth(&self) -> Option<Box<dyn Authenticator>> {
        Some(Box::new(TokenAuthenticator::new(&self.token)))
    }
}

// One of its endpoints...
pub struct GetUser {
    pub login: String,
}

impl Request for GetUser {
    fn method(&self) -> Method {
        Method::GET
    }

    fn resolve_endpoint(&self) -> String {
        format!("/users/{}", self.login)
    }
}

// And what it returns, if you want a typed response...
#[derive(Deserialize)]
pub struct User {
    pub name: String,
}

impl CreatesDtoFromResponse for GetUser {
    type Dto = User;

    fn create_dto_from_response(&self, response: &Response) -> Result<User> {
        response.json()
    }
}

async fn show(github: GitHub) -> Result<()> {
    let response = github.send(GetUser { login: "taylorotwell".into() }).await?;
    println!("{} {}", response.status(), response.body());

    let user = github.send(GetUser { login: "taylorotwell".into() }).dto_or_fail().await?;
    println!("{}", user.name);

    Ok(())
}
```

`?` converts a `saloon::Error` into a `laravel::Error`, so handlers and jobs can return it.

`laravel::prelude` also exports a `Request` and a `Response`, for the requests your application receives. Import the `saloon` types by name in the modules that describe an API.

## Sending requests

`send` returns a value you await. Set options for one send on it:

```rust
# use saloon::{Connector, Method, Request, Result, SendsRequests as _, TokenAuthenticator};
# #[derive(Clone)] struct GitHub;
# impl Connector for GitHub { fn resolve_base_url(&self) -> String { String::new() } }
# struct GetUser;
# impl Request for GetUser {
#     fn method(&self) -> Method { Method::GET }
#     fn resolve_endpoint(&self) -> String { String::new() }
# }
use std::time::Duration;

async fn example(github: GitHub) -> Result<()> {
    let response = github
        .send(GetUser)
        .authenticate(TokenAuthenticator::new("another token"))
        .with_query("page", 2)
        .with_timeout(Duration::from_secs(5))
        .await?;

    // Start a request now, and wait for it later...
    let promise = github.send_async(GetUser);
    let response = promise.await?;

    // Send many requests, at most 10 at a time...
    let results = github
        .pool((0..100).map(|_| GetUser))
        .concurrency(10)
        .with_exception_handler(|error, index| eprintln!("Request {index} failed: {error}"))
        .send()
        .await;

    Ok(())
}
```

A failed response isn't an error by itself. Call `response.throw()?`, or return the `AlwaysThrowOnErrors` plugin from the connector. Then `Error::Request` holds the response, and `Error::Fatal` means that none arrived.

## Defaults, bodies, and plugins

Connectors and requests have the same optional methods: `default_headers`, `default_query`, `default_body`, `default_config`, `default_auth`, `default_delay`, `plugins`, `middleware`, and `boot`. A request's values add to its connector's, and replace those with the same name.

```rust
use saloon::{AcceptsJson, Body, HasTimeout, Method, Plugin, Request};
use serde_json::json;
use std::time::Duration;

struct CreateServer {
    name: String,
}

impl Request for CreateServer {
    fn method(&self) -> Method {
        Method::POST
    }

    fn resolve_endpoint(&self) -> String {
        "/servers".to_owned()
    }

    fn default_body(&self) -> Option<Body> {
        Some(Body::json(json!({ "name": self.name })))
    }

    fn plugins(&self) -> Vec<Box<dyn Plugin>> {
        vec![Box::new(AcceptsJson), Box::new(HasTimeout(Duration::from_secs(5)))]
    }
}
```

`Body` also has `form`, `multipart`, `xml`, `string`, and `stream`. The plugins are `AcceptsJson`, `AlwaysThrowOnErrors`, `HasTimeout`, and `RequiresAuth`, and you can write your own.

### URL parameters

Put user input in the path with a `{name}` placeholder, and return its value from `url_parameters`. Laravel's HTTP client encodes each value as one path segment, so even a whole URL fits in one:

```rust
use saloon::{Method, Request, UrlParameters};

struct SubmitSitemap {
    site: String,
    sitemap: String,
}

impl Request for SubmitSitemap {
    fn method(&self) -> Method {
        Method::PUT
    }

    fn resolve_endpoint(&self) -> String {
        "/sites/{site}/sitemaps/{sitemap}".to_owned()
    }

    fn url_parameters(&self) -> UrlParameters {
        UrlParameters::from([("site", &self.site), ("sitemap", &self.sitemap)])
    }
}
```

For the site `https://example.com/`, the path starts with `/sites/https%3A%2F%2Fexample.com%2F/sitemaps/`. A `{+name}` placeholder keeps the slashes in its value. A request fails before it's sent when a placeholder has no value, or when a value is empty, `.`, or `..`. An endpoint without `url_parameters` is sent as it is.

## Authentication

Return an authenticator from `default_auth`, or pass one to `authenticate`: `TokenAuthenticator`, `BasicAuthenticator`, `HeaderAuthenticator`, `QueryAuthenticator`, `MultiAuthenticator`, `NullAuthenticator`, `AccessTokenAuthenticator`, or your own.

For OAuth2, implement `HasOAuthConfig`, and then `AuthorizationCodeGrant` or `ClientCredentialsGrant`:

```rust
use saloon::oauth2::{AuthorizationCodeGrant, HasOAuthConfig, OAuthConfig};
use saloon::{Connector, Result};

#[derive(Clone)]
struct Spotify;

impl Connector for Spotify {
    fn resolve_base_url(&self) -> String {
        "https://accounts.spotify.com".to_owned()
    }
}

impl HasOAuthConfig for Spotify {
    fn oauth_config(&self) -> OAuthConfig {
        OAuthConfig::new("client-id", "client-secret")
            .redirect_uri("https://example.com/callback")
            .token_endpoint("/api/token")
    }
}

impl AuthorizationCodeGrant for Spotify {}

async fn example(code: &str, state: &str, session_state: &str) -> Result<()> {
    // Keep `authorization.state` in the session, and redirect to `authorization.url`...
    let authorization = Spotify.get_authorization_url(&["user-read-email"])?;

    // In the callback...
    let authenticator = Spotify.get_access_token(code, state, session_state).await?;

    // Once `authenticator.has_expired()`...
    let authenticator = Spotify.refresh_access_token(&authenticator).await?;

    Ok(())
}
```

`AccessTokenAuthenticator` implements serde's traits, so you can store it.

## Middleware

```rust
use saloon::{Connector, MiddlewarePipeline, PipeOrder};

#[derive(Clone)]
struct GitHub;

impl Connector for GitHub {
    fn resolve_base_url(&self) -> String {
        "https://api.github.com".to_owned()
    }

    fn middleware(&self, middleware: &mut MiddlewarePipeline) {
        middleware
            .on_request(|pending| {
                pending.headers.add("X-Tenant", "acme");
                Ok(())
            })
            .order(PipeOrder::First);
        middleware.on_response(|response| response.throw());
        middleware.on_fatal_exception(|error| eprintln!("GitHub is unreachable: {error}"));
    }
}
```

For middleware that awaits, implement `RequestMiddleware` or `ResponseMiddleware`, and add it with `request_middleware` or `response_middleware`. Request middleware may answer the request itself with `pending.set_fake_response(..)`.

Request middleware with `PipeOrder::First` runs before the cache is read and the rate limits are counted. All other request middleware runs after that. See [Caching](#caching) for why this matters.

## Retries

Set `tries`, `retry_interval`, `use_exponential_backoff`, `throw_on_max_tries`, and `handle_retry` on a connector, on a request, or on one send:

```rust
# use saloon::{Connector, Method, Request, Result, SendsRequests as _};
# #[derive(Clone)] struct GitHub;
# impl Connector for GitHub { fn resolve_base_url(&self) -> String { String::new() } }
# struct GetUser;
# impl Request for GetUser {
#     fn method(&self) -> Method { Method::GET }
#     fn resolve_endpoint(&self) -> String { String::new() }
# }
use std::time::Duration;

async fn example(github: GitHub) -> Result<()> {
    let response = github
        .send(GetUser)
        .tries(4)
        .retry_interval(Duration::from_millis(100))
        .use_exponential_backoff(true) // 100ms, 200ms, 400ms
        .handle_retry(|error, _| error.status().is_none_or(|status| status.is_server_error()))
        .await?;

    Ok(())
}
```

`handle_retry` also receives the properties of the next try, so it can add a header or another authenticator.

**Retries can repeat a write.** With more than one try, every failed response and every request without a response is tried again, whatever its method, as in Saloon. A timeout or a `500` doesn't prove that the API did nothing, so a retried `POST`, such as an IndexNow submission, may be processed twice. Limiting retries to connection errors and `5xx` responses avoids pointless tries, but only limiting them by method avoids repeated writes:

```rust
use saloon::{Connector, Error, RequestProperties};

#[derive(Clone)]
struct SearchConsole;

impl Connector for SearchConsole {
    fn resolve_base_url(&self) -> String {
        "https://www.googleapis.com/webmasters/v3".to_owned()
    }

    fn tries(&self) -> Option<u32> {
        Some(3)
    }

    fn handle_retry(&self, error: &Error, _: &mut RequestProperties) -> bool {
        // No status means that no response arrived...
        let is_temporary = error.status().is_none_or(|status| status.is_server_error());
        // GET, HEAD, OPTIONS, PUT, and DELETE, but not POST or PATCH...
        let is_idempotent = error
            .pending_request()
            .is_some_and(|pending| pending.method.is_idempotent());

        is_temporary && is_idempotent
    }
}
```

To never repeat one request, return `Some(1)` from its `tries`.

## Pagination

Describe how the API answers with `Pagination`, and choose how it's asked: `Paginator::paged`, `Paginator::offset`, `Paginator::cursor`, or `Paginator::custom`.

```rust
# use saloon::Method;
use laravel::stream::TryStreamExt as _;
use saloon::{Connector, Pagination, Paginator, Request, Response, Result, SendsRequests as _};
# struct GetTracks;
# impl Request for GetTracks {
#     fn method(&self) -> Method { Method::GET }
#     fn resolve_endpoint(&self) -> String { String::new() }
# }

#[derive(Clone)]
struct Spotify;

impl Connector for Spotify {
    fn resolve_base_url(&self) -> String {
        "https://api.spotify.com/v1".to_owned()
    }
}

struct SpotifyPagination;

impl Pagination for SpotifyPagination {
    type Item = serde_json::Value;

    fn is_last_page(&self, response: &Response) -> Result<bool> {
        Ok(response.json_key::<String>("next")?.is_none())
    }

    fn get_page_items(&self, response: &Response) -> Result<Vec<Self::Item>> {
        Ok(response.json_key("items")?.unwrap_or_default())
    }
}

impl Spotify {
    fn paginate(&self, request: impl Request) -> Paginator<SpotifyPagination> {
        Paginator::offset(self.send(request), SpotifyPagination).per_page_limit(50)
    }
}

async fn example() -> Result<()> {
    // A page is requested once the loop needs it...
    let mut tracks = Spotify.paginate(GetTracks).items();
    while let Some(track) = tracks.try_next().await? {
        println!("{track}");
    }

    // Or collect every item...
    let tracks = Spotify.paginate(GetTracks).collect().await?;

    Ok(())
}
```

With `get_total_pages`, `paginator.pool(5)` requests the pages after the first at the same time.

## Caching

Return `Some(self)` from `caching`, and implement `Cacheable`. Only successful responses to `GET` and `OPTIONS` requests are cached, unless you override `get_cacheable_methods`.

```rust
use laravel::cache::{self, Repository};
use saloon::{Cacheable, Method, Request};

struct GetServers;

impl Request for GetServers {
    fn method(&self) -> Method {
        Method::GET
    }

    fn resolve_endpoint(&self) -> String {
        "/servers".to_owned()
    }

    fn caching(&self) -> Option<&dyn Cacheable> {
        Some(self)
    }
}

impl Cacheable for GetServers {
    fn resolve_cache_driver(&self) -> laravel::Result<Repository> {
        cache::store("redis")
    }

    fn cache_expiry_in_seconds(&self) -> u64 {
        3600
    }
}
```

`response.is_cached()` says where a response came from. For one send, call `invalidate_cache()` to replace the cached response, `disable_caching()` to ignore the cache, or `clear_cache()` to delete the response without sending anything. The default key includes the credentials. If you override `cache_key`, make sure that it tells users apart when their responses differ.

**Middleware that adds credentials must have `PipeOrder::First` on a cached request.** The key is made after the `First` request middleware and before the rest. When other middleware adds a user's token, the key doesn't contain it, and users receive each other's cached responses. An authenticator from `default_auth` or `authenticate` is always part of the key.

## Rate limits

Return `Some(self)` from `rate_limits`, and implement `HasRateLimits`:

```rust
use laravel::cache::{self, Repository};
use saloon::{Connector, HasRateLimits, Limit};

#[derive(Clone)]
struct GitHub;

impl Connector for GitHub {
    fn resolve_base_url(&self) -> String {
        "https://api.github.com".to_owned()
    }

    fn rate_limits(&self) -> Option<&dyn HasRateLimits> {
        Some(self)
    }
}

impl HasRateLimits for GitHub {
    fn resolve_limits(&self) -> Vec<Limit> {
        vec![
            Limit::allow(5_000).every_hour(),
            Limit::allow(10).every_seconds(1).sleep(), // Waits instead of failing...
        ]
    }

    fn resolve_rate_limit_store(&self) -> laravel::Result<Repository> {
        cache::store("redis")
    }
}
```

A request over a limit fails with `Error::RateLimitReached`, which knows its `retry_after()`. A `429` response also stops later requests, for as long as its `Retry-After` header asks.

Every try counts against the limits. A cached response doesn't. **A mocked response does count**, as in Saloon, so a test can check what happens at a limit.

## Testing

A `MockClient` answers requests by their type, their connector's type, their URL, or in sequence. Pass it to one send, or use `scope` for everything that the code under test sends:

```rust
# use saloon::{Connector, Method, Request, Result, SendsRequests as _};
# #[derive(Clone)] struct GitHub;
# impl Connector for GitHub { fn resolve_base_url(&self) -> String { "https://api.github.com".into() } }
# struct GetUser { login: String }
# impl Request for GetUser {
#     fn method(&self) -> Method { Method::GET }
#     fn resolve_endpoint(&self) -> String { format!("/users/{}", self.login) }
# }
# async fn sync_users() -> Result<()> { GitHub.send(GetUser { login: "sam".into() }).await?; Ok(()) }
use saloon::{Fixture, MockClient, MockResponse};
use serde_json::json;

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<()> {
let mock_client = MockClient::new()
    .with_request::<GetUser>(MockResponse::make(json!({ "name": "Sam" }), 200))
    .with_url("api.github.com/repos/*", Fixture::new("github/repository"));

mock_client.scope(sync_users()).await?;

mock_client.assert_sent::<GetUser>();
mock_client.assert_sent_with(|request: &GetUser, response| request.login == "sam" && response.ok());
mock_client.assert_sent_count(1);
# Ok(())
# }
```

A `Fixture` sends the first request for real and saves its response in `tests/Fixtures/Saloon`, in the same format as Saloon PHP. Later runs read the file. Redact secrets with `sensitive_header`, `sensitive_json_parameter`, and `before_save` before you commit it, and use `MockClient::throw_on_missing_fixtures` where no test may reach the network.

Mocked requests count against [rate limits](#rate-limits), so a test that sends more than a limit allows fails with `Error::RateLimitReached`. The counts are in the store from `resolve_rate_limit_store`. With Laravel's `memory` store, which is the default in tests, each test application starts without any.

To test delays, retries, and sleeping rate limits without waiting, use `laravel::task::fake_sleep()`.

## Differences from Saloon PHP

The names and concepts are Saloon's, in `snake_case`. These are the deliberate differences:

| Saloon PHP | This package | Why |
| --- | --- | --- |
| Abstract classes with properties, such as `$method` and `$tries` | Traits with methods | Rust has no inheritance. |
| A connector and request keep their own `headers()`, `middleware()`, and authenticator, which code changes later | They only describe defaults. Changes for one send go on the value that `send` returns | Values that several tasks share can't change underneath them. |
| `$connector->authenticate(..)` | `default_auth`, or `authenticate` on a send | As above. Keep the authenticator in a field of your connector. |
| `$connector` is any object | A connector that sends requests implements `Clone` | Each response refers to its connector, so it outlives the send. |
| Traits such as `AcceptsJson` and `HasJsonBody` boot themselves | `plugins()` returns plugins, and `default_body` returns a `Body` | Rust can't list a type's traits when it runs. |
| `HasCaching` and `HasRateLimits` traits | `caching()` and `rate_limits()` return `Some(self)` | As above. |
| A sender, such as `GuzzleSender` | Always Laravel's HTTP client. `sender()` returns another configured `Client` | The framework owns the transport, and `client::fake()` keeps working. |
| `defaultConfig` holds Guzzle options | `Config` has a timeout, URL redaction, and access to the reqwest transport | reqwest has no Guzzle options. |
| Exceptions, with a class for each status | `Error::Request` and `Error::Fatal`. Match on `error.status()` | Matching on a status replaces catching a class. |
| `getRequestException` replaces the exception | It becomes the `RequestError`'s message and `source()` | The response stays available, and the request can still be retried. |
| `sendAsync` and pools don't retry | They do | Nothing in Rust's futures requires the limitation. |
| A pool returns a promise and only calls handlers | It also returns every result, in order | |
| `createDtoFromResponse` on any request | The `CreatesDtoFromResponse` trait, with a typed result | The compiler knows each request's data object. |
| `MockClient::global()` | `mock_client.scope(..)` | Rust runs tests at the same time in one process, where a global mock would leak between them. |
| `MockConfig` | `fixture_path` and `throw_on_missing_fixtures` on the mock client | As above. |
| `Config::globalMiddleware()` and `preventStrayRequests()` | Laravel's `Client::before_sending` and `client::fake().prevent_stray_requests()` | The framework already has them. |
| `getAccessToken` accepts a missing state | It needs the state and the expected state | Without the check, OAuth2 is open to request forgery. `get_authorization_url` always returns a state. |
| OAuth2 token requests send the connector's own authenticator | They don't | An expired token in the header makes some providers refuse a refresh. |
| Paginators are classes that extend `PagedPaginator` and others | `Paginator::paged`, `offset`, and `cursor`, with your `Pagination` | Rust has no inheritance. `Paginator::custom` replaces overriding `applyPagination`. |
| `HasStringBody` sends no content type | `Body::string` sends `text/plain` | Set a `Content-Type` header to replace it. |
| `HasStreamBody` takes any stream | `Body::stream` takes a file's path | A retry can open the file again, but can't rewind a stream. |
| `resolveEndpoint` returns the finished path | It may have placeholders, which `url_parameters` fills | Laravel's client has them, and encodes the values. |
| Cache drivers for Flysystem, PSR-16, and Laravel | A `laravel::cache::Repository` | The framework's cache already has drivers. |
| The default cache key leaves out the method and body | It includes both. A streamed body is only cached with a `cache_key` | Two searches with different bodies must not share a response. |
| The cache is read before the connector's and request's middleware, even with `PipeOrder::FIRST` | It's read after middleware with `PipeOrder::First` | Otherwise that middleware can't add a user's credentials to the key. |
| Rate limits are checked before a request and counted after it | One atomic step before the request | Pools and several servers can't overshoot a limit. A request that gets no response counts too. |
| Rate limits don't use Laravel's `RateLimiter` | They don't use `laravel::rate_limit` either | It refills gradually and allows almost twice the limit in one span, which an API with a fixed span refuses. |

These parts of Saloon aren't ported:

- digest and certificate authenticators (use `Config::configure_transport` for client certificates);
- streamed responses, `xml()`, `dom()`, and `collect()` on responses;
- `debug()`, because Laravel's client already logs requests at the `debug` level;
- the `Macroable` and `Conditionable` traits, and custom response classes;
- `WithResponse` on data objects;
- `sensitiveRegexPatterns` on fixtures (use `before_save`), and a fixture's `context`;
- a mock client that bypasses the response cache (use `disable_caching` on the send);
- `BaseResource`, which only holds a connector (write a struct with a field for yours);
- a pool whose concurrency changes while it runs;
- limits that end at a time of day or month, leaky buckets, and `Limit::custom` (override `handle_too_many_attempts`);
- the SDK generator and the Artisan commands of Saloon's Laravel plugin.

## Development

GitHub Actions doesn't run for this repository. Run the checks yourself:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
```

## License

The MIT License (MIT). See the [license file](LICENSE.md).
