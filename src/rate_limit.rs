use std::collections::HashSet;
use std::time::Duration;

use laravel::cache::Repository;
use laravel::http::StatusCode;
use laravel::task;
use laravel::time::Timestamp;
use laravel::time::fmt::rfc2822::DateTimeParser;

use crate::{Error, PendingRequest, RateLimitReachedError, Response, Result};

/// How long to wait after a `429` response that doesn't say.
const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(60);

/// Limits how many requests are sent. A connector or request implements it and returns `Some(self)` from its
/// `rate_limits` method.
///
/// Every try counts, and so does a request that a [`MockClient`](crate::MockClient) answers. A cached response doesn't.
///
/// ```
/// use laravel::cache::{self, Repository};
/// use saloon::{Connector, HasRateLimits, Limit};
///
/// #[derive(Clone)]
/// struct GitHub;
///
/// impl Connector for GitHub {
///     fn resolve_base_url(&self) -> String { "https://api.github.com".to_owned() }
///     fn rate_limits(&self) -> Option<&dyn HasRateLimits> { Some(self) }
/// }
///
/// impl HasRateLimits for GitHub {
///     fn resolve_limits(&self) -> Vec<Limit> {
///         vec![Limit::allow(5_000).every_hour(), Limit::allow(10).every_seconds(1).sleep()]
///     }
///
///     fn resolve_rate_limit_store(&self) -> laravel::Result<Repository> {
///         cache::store("redis")
///     }
/// }
/// ```
pub trait HasRateLimits: Send + Sync {
    /// The limits. A request must be within every one.
    fn resolve_limits(&self) -> Vec<Limit>;

    /// The cache store that counts the requests. Every process that shares a limit must share the store.
    ///
    /// # Errors
    ///
    /// Fails when the store isn't configured.
    fn resolve_rate_limit_store(&self) -> laravel::Result<Repository>;

    /// What the limits count for, or `None` for the connector's or request's type.
    ///
    /// Return a key for each account when an API limits accounts separately.
    fn limiter_prefix(&self) -> Option<String> {
        None
    }

    /// How long to stop sending requests after this response, or `None` to continue.
    ///
    /// By default a `429` response stops requests for as long as its `Retry-After` header asks, or for a minute.
    fn handle_too_many_attempts(&self, response: &Response) -> Option<Duration> {
        (response.status() == StatusCode::TOO_MANY_REQUESTS)
            .then(|| response.header("retry-after").and_then(parse_retry_after))
            .map(|retry_after| retry_after.unwrap_or(DEFAULT_RETRY_AFTER))
    }
}

/// How many requests may be sent in a span of time, which starts with the first request.
///
/// ```
/// use saloon::Limit;
///
/// let limit = Limit::allow(60).every_minute().threshold(0.9).name("reads");
/// ```
#[derive(Debug, Clone, PartialEq)]
#[must_use = "a limit does nothing unless `resolve_limits` returns it"]
pub struct Limit {
    allow: u32,
    release_in_seconds: u64,
    threshold: f64,
    name: Option<String>,
    sleep: bool,
}

impl Limit {
    /// Allow this many requests. Choose the span of time on the returned value.
    pub fn allow(requests: u32) -> AllowedRequests {
        AllowedRequests(requests)
    }

    /// Stop at this part of the limit, such as `0.85` to keep 15% for other applications.
    ///
    /// # Panics
    ///
    /// Panics when the threshold isn't between 0 and 1.
    #[track_caller]
    pub fn threshold(mut self, threshold: f64) -> Self {
        assert!(
            (0.0..=1.0).contains(&threshold),
            "a limit's threshold must be between 0 and 1, such as 0.85 for 85%"
        );
        self.threshold = threshold;
        self
    }

    /// Name the limit, such as to tell apart two limits with the same numbers.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Wait until the limit allows the request, instead of failing it.
    pub fn sleep(mut self) -> Self {
        self.sleep = true;
        self
    }

    fn resolve_name(&self) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| format!("{}_every_{}", self.allow, self.release_in_seconds))
    }

    fn allows(&self, hits: i64) -> bool {
        // Saloon stops once the earlier hits reach the threshold, so the request that crosses it is still sent...
        u32::try_from(hits - 1).is_ok_and(|earlier| f64::from(earlier) < f64::from(self.allow) * self.threshold)
    }
}

/// A number of requests, from [`Limit::allow`], that still needs its span of time.
#[derive(Debug, Clone, Copy)]
#[must_use = "choose the limit's span of time, such as with `every_minute`"]
pub struct AllowedRequests(u32);

impl AllowedRequests {
    /// In every span of this many seconds.
    ///
    /// # Panics
    ///
    /// Panics when `seconds` is zero.
    #[track_caller]
    pub fn every_seconds(self, seconds: u64) -> Limit {
        assert!(seconds > 0, "a limit's span must be at least a second");

        Limit {
            allow: self.0,
            release_in_seconds: seconds,
            threshold: 1.0,
            name: None,
            sleep: false,
        }
    }

    /// In every minute.
    pub fn every_minute(self) -> Limit {
        self.every_seconds(60)
    }

    /// In every five minutes.
    pub fn every_five_minutes(self) -> Limit {
        self.every_seconds(5 * 60)
    }

    /// In every thirty minutes.
    pub fn every_thirty_minutes(self) -> Limit {
        self.every_seconds(30 * 60)
    }

    /// In every hour.
    pub fn every_hour(self) -> Limit {
        self.every_seconds(60 * 60)
    }

    /// In every six hours.
    pub fn every_six_hours(self) -> Limit {
        self.every_seconds(6 * 60 * 60)
    }

    /// In every twelve hours.
    pub fn every_twelve_hours(self) -> Limit {
        self.every_seconds(12 * 60 * 60)
    }

    /// In every 24 hours.
    pub fn every_day(self) -> Limit {
        self.every_seconds(24 * 60 * 60)
    }
}

/// The limits that apply to one request: its connector's and its own.
#[derive(Default)]
pub(crate) struct RateLimiter {
    limiters: Vec<Limiter>,
}

struct Limiter {
    prefix: String,
    limits: Vec<Limit>,
    store: Repository,
}

impl RateLimiter {
    pub(crate) fn for_request(pending: &PendingRequest) -> Result<Self> {
        let (connector, request) = (pending.connector(), pending.request());
        let limiters = [
            connector.rate_limits().map(|limits| (limits, connector.class_name())),
            request.rate_limits().map(|limits| (limits, request.class_name())),
        ]
        .into_iter()
        .flatten()
        .map(|(rate_limits, class_name)| Limiter::new(rate_limits, class_name))
        .collect::<Result<_>>()?;

        Ok(Self { limiters })
    }

    /// Count the request against every limit, or fail when one doesn't allow it.
    pub(crate) async fn reserve(&self) -> Result<()> {
        while let Some(exceeded) = self.try_reserve().await? {
            if !exceeded.sleep {
                return Err(RateLimitReachedError::new(exceeded.limit, exceeded.retry_after).into());
            }
            task::sleep(exceeded.retry_after).await;
        }

        Ok(())
    }

    /// Count the request against every limit. When a limit doesn't allow it, count it against none and return that
    /// limit.
    async fn try_reserve(&self) -> Result<Option<Exceeded>> {
        let mut counters = Vec::new();
        for limiter in &self.limiters {
            if let Some(exceeded) = limiter.hit(&mut counters).await? {
                for (store, counter) in counters {
                    store.decrement(&counter, 1).await?;
                }
                return Ok(Some(exceeded));
            }
        }

        Ok(None)
    }

    /// Stop later requests when the response says there were too many.
    pub(crate) async fn handle_response(&self, response: &Response) -> Result<()> {
        let pending = response.pending_request();
        let rate_limits = [pending.connector().rate_limits(), pending.request().rate_limits()];

        for (limiter, rate_limits) in self.limiters.iter().zip(rate_limits.into_iter().flatten()) {
            if let Some(retry_after) = rate_limits.handle_too_many_attempts(response) {
                let limit = limiter.block(retry_after).await?;
                return Err(RateLimitReachedError::new(limit, retry_after).into());
            }
        }

        Ok(())
    }
}

struct Exceeded {
    limit: String,
    retry_after: Duration,
    sleep: bool,
}

impl Limiter {
    fn new(rate_limits: &dyn HasRateLimits, class_name: &str) -> Result<Self> {
        let limits = rate_limits.resolve_limits();
        let mut names = HashSet::new();
        if let Some(name) = limits
            .iter()
            .map(Limit::resolve_name)
            .find(|name| !names.insert(name.clone()))
        {
            return Err(Error::Limit(format!(
                "duplicate limit name `{name}`: give one of the limits its own name"
            )));
        }

        Ok(Self {
            prefix: rate_limits.limiter_prefix().unwrap_or_else(|| class_name.to_owned()),
            limits,
            store: rate_limits.resolve_rate_limit_store()?,
        })
    }

    fn key(&self, name: &str) -> String {
        format!("saloon_rate_limiter:{}:{name}", self.prefix)
    }

    /// Count one request against each limit, until one doesn't allow it, and add the counters to `counters`.
    async fn hit<'a>(&'a self, counters: &mut Vec<(&'a Repository, String)>) -> Result<Option<Exceeded>> {
        let blocked = self.too_many_attempts_key();
        if let Some(release_at) = self.store.get::<i64>(&blocked).await?
            && let Some(retry_after) = until(release_at)
        {
            return Ok(Some(Exceeded {
                limit: blocked,
                retry_after,
                // The API may ask for hours, so Saloon never sleeps for a `429`...
                sleep: false,
            }));
        }

        for limit in &self.limits {
            let key = self.key(&limit.resolve_name());
            let window = Duration::from_secs(limit.release_in_seconds);

            // `add` lets one request start the window. Each window has its own counter, so a counter can't outlive it...
            let started = milliseconds(now()).saturating_add(milliseconds(window));
            self.store.add(&key, started, window).await?;
            let release_at = self.store.get::<i64>(&key).await?.unwrap_or(started);

            let counter = format!("{key}:{release_at}");
            let hits = self.store.increment_or_add(&counter, 1, window).await?;
            counters.push((&self.store, counter));
            if !limit.allows(hits) {
                return Ok(Some(Exceeded {
                    limit: key,
                    retry_after: until(release_at).unwrap_or_default(),
                    sleep: limit.sleep,
                }));
            }
        }

        Ok(None)
    }

    async fn block(&self, retry_after: Duration) -> Result<String> {
        let key = self.too_many_attempts_key();
        let release_at = milliseconds(now()).saturating_add(milliseconds(retry_after));
        self.store.put(&key, release_at, retry_after).await?;

        Ok(key)
    }

    fn too_many_attempts_key(&self) -> String {
        self.key("too_many_attempts_limit")
    }
}

/// The time since the Unix epoch, which tests can move.
fn now() -> Duration {
    Duration::try_from(crate::auth::now().duration_since(Timestamp::UNIX_EPOCH)).unwrap_or_default()
}

fn milliseconds(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// How long until a time in milliseconds since the Unix epoch, or `None` when it has passed.
fn until(release_at: i64) -> Option<Duration> {
    let left = release_at.saturating_sub(milliseconds(now()));

    u64::try_from(left)
        .ok()
        .filter(|left| *left > 0)
        .map(Duration::from_millis)
}

/// Read a `Retry-After` header, which holds a number of seconds or an HTTP date.
fn parse_retry_after(value: &str) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse() {
        return Some(Duration::from_secs(seconds));
    }
    let date = DateTimeParser::new().parse_timestamp(value).ok()?;

    Some(Duration::try_from(date.duration_since(crate::auth::now())).unwrap_or_default())
}
