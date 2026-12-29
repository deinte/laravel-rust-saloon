use std::time::Duration;

use laravel::Application;
use laravel::cache::{self, Repository};
use laravel::http::client;
use saloon::{
    Body, Cacheable, Connector, Method, MockClient, MockResponse, PendingRequest, PipeOrder, Request, Result,
    SendsRequests as _, TokenAuthenticator,
};

use crate::support::{Api, Get, create};

/// A cached request with any method, path, and key.
struct Cached {
    method: Method,
    path: &'static str,
    key: Option<&'static str>,
}

fn cached(method: Method) -> Cached {
    Cached {
        method,
        path: "/cached",
        key: None,
    }
}

impl Request for Cached {
    fn method(&self) -> Method {
        self.method.clone()
    }

    fn resolve_endpoint(&self) -> String {
        self.path.to_owned()
    }

    fn caching(&self) -> Option<&dyn Cacheable> {
        Some(self)
    }
}

impl Cacheable for Cached {
    fn resolve_cache_driver(&self) -> laravel::Result<Repository> {
        cache::manager().default_store()
    }

    fn cache_expiry_in_seconds(&self) -> u64 {
        60
    }

    fn cache_key(&self, _pending: &PendingRequest) -> Option<String> {
        self.key.map(ToOwned::to_owned)
    }
}

/// Answers each request with another number.
fn counting() -> client::HttpFake {
    let sequence = (1..=20).fold(client::sequence(), |sequence, number: u32| {
        sequence.push(
            client::response()
                .header("x-number", &number.to_string())
                .body(number.to_string()),
        )
    });

    client::fake().with("*", sequence)
}

async fn body(send: saloon::SendRequest<Cached>) -> Result<String> {
    Ok(send.await?.body().into_owned())
}

#[laravel::test(app = create)]
async fn responses_are_cached_until_they_expire(app: Application) -> Result<()> {
    let http = counting();

    let first = Api.send(cached(Method::GET)).await?;
    assert!(!first.is_cached());

    app.travel(Duration::from_secs(59));
    let second = Api.send(cached(Method::GET)).await?;
    assert!(second.is_cached() && second.is_faked() && !second.is_mocked());
    assert_eq!((&*second.body(), second.header("x-number")), ("1", Some("1")));
    http.assert_sent_count(1);

    app.travel(Duration::from_secs(2));
    let third = Api.send(cached(Method::GET)).await?;
    assert!(!third.is_cached());
    assert_eq!(third.body(), "2");
    Ok(())
}

#[laravel::test(app = create)]
async fn the_key_tells_requests_apart(_app: Application) -> Result<()> {
    let _http = counting();
    let send = || Api.send(cached(Method::GET));
    let other_path = Cached {
        path: "/other",
        ..cached(Method::GET)
    };

    assert_eq!(body(send()).await?, "1");
    assert_eq!(body(Api.send(other_path)).await?, "2");
    assert_eq!(body(send().with_query("page", 2)).await?, "3");
    assert_eq!(body(send().with_body(Body::string("filter"))).await?, "4");
    // Another user must never see the first one's response...
    assert_eq!(body(send().authenticate(TokenAuthenticator::new("a"))).await?, "5");
    assert_eq!(body(send().authenticate(TokenAuthenticator::new("b"))).await?, "6");

    assert_eq!(body(send()).await?, "1");
    assert_eq!(body(send().with_query("page", 2)).await?, "3");
    assert_eq!(body(send().authenticate(TokenAuthenticator::new("a"))).await?, "5");
    Ok(())
}

#[laravel::test(app = create)]
async fn only_first_middleware_changes_the_key(_app: Application) -> Result<()> {
    let _http = counting();
    let send = |user: &'static str, order| {
        Api.send(cached(Method::GET)).with_middleware(|middleware| {
            let pipe = middleware.on_request(move |pending| pending.authenticate(TokenAuthenticator::new(user)));
            if let Some(order) = order {
                pipe.order(order);
            }
        })
    };
    let first = Some(PipeOrder::First);

    assert_eq!(body(send("a", first)).await?, "1");
    assert_eq!(body(send("b", first)).await?, "2");
    assert_eq!(body(send("a", first)).await?, "1");

    // Clearing the cache finds the same key...
    send("a", first).clear_cache().await?;
    assert_eq!(body(send("a", first)).await?, "3");
    assert_eq!(body(send("b", first)).await?, "2");

    // As in Saloon, the cache is read before other middleware, so these users share a response...
    assert_eq!(body(send("a", None)).await?, "4");
    assert_eq!(body(send("b", None)).await?, "4");
    assert_eq!(body(send("b", Some(PipeOrder::Last))).await?, "4");
    Ok(())
}

#[laravel::test(app = create)]
async fn a_custom_key_replaces_the_default(_app: Application) -> Result<()> {
    let _http = counting();
    let keyed = |path, key| Cached {
        path,
        key: Some(key),
        ..cached(Method::GET)
    };

    assert_eq!(body(Api.send(keyed("/a", "shared"))).await?, "1");
    assert_eq!(body(Api.send(keyed("/b", "shared"))).await?, "1");
    assert_eq!(body(Api.send(keyed("/a", "other"))).await?, "2");
    Ok(())
}

#[laravel::test(app = create)]
async fn only_cacheable_methods_are_cached(_app: Application) -> Result<()> {
    let _http = counting();

    for (method, is_cached) in [
        (Method::GET, true),
        (Method::OPTIONS, true),
        (Method::HEAD, false),
        (Method::POST, false),
        (Method::DELETE, false),
    ] {
        Api.send(cached(method.clone())).await?;
        let second = Api.send(cached(method.clone())).await?;
        assert_eq!(second.is_cached(), is_cached, "{method}");
    }
    Ok(())
}

#[laravel::test(app = create)]
async fn failed_responses_are_not_cached(_app: Application) -> Result<()> {
    let _http = client::fake().with("*", client::sequence().push(500).push("up"));

    assert_eq!(Api.send(cached(Method::GET)).await?.status(), 500);
    let second = Api.send(cached(Method::GET)).await?;
    assert_eq!((&*second.body(), second.is_cached()), ("up", false));
    Ok(())
}

#[laravel::test(app = create)]
async fn the_cache_can_be_invalidated_disabled_and_cleared(_app: Application) -> Result<()> {
    let _http = counting();
    let send = || Api.send(cached(Method::GET));

    assert_eq!(body(send()).await?, "1");
    assert_eq!(body(send().invalidate_cache()).await?, "2");
    assert_eq!(body(send()).await?, "2");

    assert_eq!(body(send().disable_caching()).await?, "3");
    assert_eq!(body(send()).await?, "2");

    send().clear_cache().await?;
    assert_eq!(body(send()).await?, "4");

    assert!(Api.send(Get("/")).clear_cache().await.is_err());
    Ok(())
}

#[laravel::test(app = create)]
async fn a_connector_may_cache_every_request(_app: Application) -> Result<()> {
    #[derive(Clone)]
    struct CachedApi;
    impl Connector for CachedApi {
        fn resolve_base_url(&self) -> String {
            "https://cached.test".to_owned()
        }
        fn caching(&self) -> Option<&dyn Cacheable> {
            Some(self)
        }
    }
    impl Cacheable for CachedApi {
        fn resolve_cache_driver(&self) -> laravel::Result<Repository> {
            cache::manager().default_store()
        }
        fn cache_expiry_in_seconds(&self) -> u64 {
            60
        }
    }

    // Mocked responses are cached too, and response middleware also runs for cached responses...
    let mock_client = MockClient::new().with(MockResponse::make("mocked", 200));
    let send = CachedApi
        .send(Get("/"))
        .with_mock_client(&mock_client)
        .with_middleware(|middleware| {
            middleware.on_response(|response| {
                assert_eq!(response.body(), "mocked");
                Ok(response)
            });
        });

    assert!(!send.clone().await?.is_cached());
    assert!(send.await?.is_cached());
    mock_client.assert_sent_count(1);
    Ok(())
}
