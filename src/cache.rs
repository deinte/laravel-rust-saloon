use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use laravel::cache::Repository;
use laravel::http::Method;
use serde_json::json;
use sha2::{Digest as _, Sha256};

use crate::mock::{FakedBy, RecordedResponse};
use crate::{Error, PendingRequest, Response, Result};

/// Caches responses in a Laravel cache store. A request or connector implements it and returns `Some(self)` from its
/// `caching` method. A request's settings replace its connector's.
///
/// Only successful responses to [cacheable methods](Self::get_cacheable_methods) are cached.
///
/// ```
/// use laravel::cache::{self, Repository};
/// use saloon::{Cacheable, Method, Request};
///
/// struct GetServers;
///
/// impl Request for GetServers {
///     fn method(&self) -> Method { Method::GET }
///     fn resolve_endpoint(&self) -> String { "/servers".to_owned() }
///     fn caching(&self) -> Option<&dyn Cacheable> { Some(self) }
/// }
///
/// impl Cacheable for GetServers {
///     fn resolve_cache_driver(&self) -> laravel::Result<Repository> {
///         cache::store("redis")
///     }
///
///     fn cache_expiry_in_seconds(&self) -> u64 {
///         3600
///     }
/// }
/// ```
pub trait Cacheable {
    /// The cache store, such as `cache::store("redis")` or `cache::manager().default_store()`.
    ///
    /// # Errors
    ///
    /// Fails when the store isn't configured.
    fn resolve_cache_driver(&self) -> laravel::Result<Repository>;

    /// How long the store keeps each response.
    fn cache_expiry_in_seconds(&self) -> u64;

    /// A key for the request's response, or `None` for one made from the request's type, URL, query, headers, and body.
    ///
    /// The headers include the credentials, so by default each user has their own cached responses. A key of your own
    /// must tell users apart when the response depends on who asks.
    ///
    /// The key is made after the [`PipeOrder::First`](crate::PipeOrder::First) request middleware and before the rest.
    /// Credentials and other values that other middleware adds aren't part of it, so requests that differ only in those
    /// share a cached response.
    fn cache_key(&self, pending: &PendingRequest) -> Option<String> {
        let _ = pending;
        None
    }

    /// The methods whose responses are cached.
    fn get_cacheable_methods(&self) -> Vec<Method> {
        vec![Method::GET, Method::OPTIONS]
    }
}

/// How one send uses the cache.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum CacheControl {
    #[default]
    Enabled,
    Disabled,
    Invalidate,
}

/// Where a request's response is cached.
struct CacheEntry {
    store: Repository,
    key: String,
    expiry: Duration,
}

impl CacheEntry {
    fn find(cacheable: &dyn Cacheable, pending: &PendingRequest) -> Result<Option<Self>> {
        let Some(key) = cacheable.cache_key(pending).or_else(|| default_key(pending)) else {
            return Ok(None);
        };

        Ok(Some(Self {
            store: cacheable.resolve_cache_driver()?,
            key: format!("saloon:{}", URL_SAFE_NO_PAD.encode(Sha256::digest(key))),
            expiry: Duration::from_secs(cacheable.cache_expiry_in_seconds()),
        }))
    }
}

/// The default key, or `None` for a body that is streamed, whose contents can't be part of the key.
fn default_key(pending: &PendingRequest) -> Option<String> {
    let body = match &pending.body {
        Some(body) => Some(body.bytes()?.to_vec()),
        None => None,
    };
    let key = json!({
        "className": pending.request().class_name(),
        "method": pending.method.as_str(),
        "requestUrl": pending.url,
        "query": pending.query.iter().collect::<Vec<_>>(),
        "headers": pending.headers.iter().collect::<Vec<_>>(),
        "body": body,
    });

    Some(key.to_string())
}

fn cacheable(pending: &PendingRequest) -> Option<&dyn Cacheable> {
    pending.request().caching().or_else(|| pending.connector().caching())
}

/// Caches the response of a request that wasn't cached yet.
pub(crate) struct CacheRecorder(CacheEntry);

impl CacheRecorder {
    /// Answer the request from the cache, or return the recorder for its response if that should be cached.
    pub(crate) async fn for_request(pending: &mut PendingRequest, control: CacheControl) -> Result<Option<Self>> {
        let Some(cacheable) = cacheable(pending) else {
            return Ok(None);
        };
        if control == CacheControl::Disabled || !cacheable.get_cacheable_methods().contains(&pending.method) {
            return Ok(None);
        }
        let Some(entry) = CacheEntry::find(cacheable, pending)? else {
            return Ok(None);
        };

        if control == CacheControl::Invalidate {
            entry.store.forget(&entry.key).await?;
        } else if let Some(cached) = entry.store.get::<RecordedResponse>(&entry.key).await? {
            pending.fake_response = Some((cached.to_mock_response()?, FakedBy::Cache));
            return Ok(None);
        }

        Ok(Some(Self(entry)))
    }

    pub(crate) async fn record(&self, response: &Response) -> Result<()> {
        if response.failed() {
            return Ok(());
        }
        let Self(CacheEntry { store, key, expiry }) = self;

        Ok(store
            .put(key, RecordedResponse::from_response(response), *expiry)
            .await?)
    }
}

pub(crate) async fn clear(pending: &PendingRequest) -> Result<()> {
    let cacheable = cacheable(pending)
        .ok_or_else(|| Error::other("the request or its connector must return a `Cacheable` from `caching`"))?;
    if let Some(entry) = CacheEntry::find(cacheable, pending)? {
        entry.store.forget(&entry.key).await?;
    }

    Ok(())
}
