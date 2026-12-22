use super::*;
use crate::services::api_docs_service::{SpecCacheTestGuard, SpecUse, fetch_remote_spec};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

const PATH: &str = "/public/s/llm-nyx-spec/openapi.json";

fn cache_for(base: &str) -> PublicSpecCache {
    let mut config = crate::test_utils::test_app_config();
    config.base_url = base.into();
    config.domain_aliases.base_urls = vec!["https://alias.example".into()];
    PublicSpecCache::new(&config)
}

#[test]
fn only_configured_public_proxy_urls_match() {
    let cache = cache_for("https://api.example/");
    let matches = |s: &str| cache.matches(&Url::parse(s).unwrap());
    assert!(matches(&format!("https://api.example{PATH}")));
    assert!(matches(&format!("https://alias.example{PATH}")));
    assert!(matches(&format!("https://API.example:443{PATH}?v=1")));
    assert!(matches("https://api.example/public/s/llm-nyx-spec/"));
    for origin in [
        "https://other.example",
        "https://api.example.attacker.test",
        "https://api.example:444",
        "http://api.example",
        "https://api.example@other.example",
    ] {
        assert!(!matches(&format!("{origin}{PATH}")));
    }
    for path in [
        "/api/v1/public/s/llm-nyx-spec/openapi.json",
        "/api/v1/proxy/s/llm-nyx-spec/openapi.json",
        "/public/s/",
        "/public/s//openapi.json",
        "/public/s/llm-nyx-spec",
        "/public/s/llm-nyx-spec/../../private",
        "/private?next=/public/s/llm-nyx-spec/openapi.json",
    ] {
        assert!(!matches(&format!("https://api.example{path}")));
    }
}

async fn respond(server: &MockServer, response: ResponseTemplate) {
    server.reset().await;
    Mock::given(method("GET"))
        .respond_with(response)
        .mount(server)
        .await;
}

fn spec(version: u32) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(serde_json::json!({
        "openapi": "3.1.0",
        "info": {"version": version},
        "paths": {"/ping": {"get": {"operationId": "ping"}}}
    }))
}

// Supply the loopback client only after the production target validation boundary.
async fn load(cache: &PublicSpecCache, url: &str, owner: &str) -> AppResult<FetchedSpec> {
    fetch_remote_spec(
        Url::parse(url).unwrap(),
        reqwest::Client::new(),
        Some(owner),
        SpecUse::Mcp(Some(cache)),
    )
    .await
}

async fn advance(seconds: u64) {
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(seconds)).await;
    tokio::time::resume();
}

#[tokio::test]
async fn public_mount_coalesces_owners_and_keeps_queries_distinct() {
    let _guard = SpecCacheTestGuard::acquire();
    let server = MockServer::start().await;
    let cache = cache_for(&server.uri());
    let url = format!("{}{PATH}", server.uri());
    respond(&server, spec(1)).await;
    let (a, b) = tokio::join!(load(&cache, &url, "a"), load(&cache, &url, "b"));
    let a = a.unwrap();
    assert_eq!(a.byte_len, b.unwrap().byte_len);
    advance(599).await;
    assert_eq!(load(&cache, &url, "c").await.unwrap().value, a.value);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    load(&cache, &format!("{url}?v=2"), "a").await.unwrap();
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn cold_public_failure_shares_one_fetch_and_retries_after_expiry() {
    let _guard = SpecCacheTestGuard::acquire();
    let server = MockServer::start().await;
    let cache = cache_for(&server.uri());
    let url = format!("{}{PATH}", server.uri());
    respond(&server, ResponseTemplate::new(404)).await;
    let results = futures::future::join_all((0..16).map(|_| load(&cache, &url, "a"))).await;
    assert!(results.iter().all(Result::is_err));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    advance(59).await;
    assert!(load(&cache, &url, "b").await.is_err());
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    advance(2).await;
    respond(&server, spec(2)).await;
    assert!(load(&cache, &url, "a").await.is_ok());
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn cold_mounted_failure_shares_one_fetch() {
    let _guard = SpecCacheTestGuard::acquire();
    let server = MockServer::start().await;
    let url = Url::parse(&format!("{}/openapi.json", server.uri())).unwrap();
    respond(&server, ResponseTemplate::new(404)).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let results = futures::future::join_all((0..16).map(|_| {
        fetch_remote_spec(
            url.clone(),
            client.clone(),
            Some("owner"),
            SpecUse::Mcp(None),
        )
    }))
    .await;
    assert!(results.iter().all(Result::is_err));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn cold_mounted_timeout_retries_immediately() {
    let _guard = SpecCacheTestGuard::acquire();
    let server = MockServer::start().await;
    let cache = cache_for(&server.uri());
    let url = format!("{}/openapi.json", server.uri());
    respond(&server, spec(1).set_delay(Duration::from_secs(10))).await;
    let results = futures::future::join_all((0..4).map(|_| load(&cache, &url, "a"))).await;
    assert!(results.iter().all(Result::is_err));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    respond(&server, spec(2)).await;
    let retry = load(&cache, &url, "a").await;
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    assert!(retry.is_ok());
}

#[tokio::test]
async fn mounted_bad_bodies_are_reused_until_expiry() {
    let _guard = SpecCacheTestGuard::acquire();
    let server = MockServer::start().await;
    let cache = cache_for(&server.uri());
    let url = format!("{}/openapi.json", server.uri());
    for response in [
        ResponseTemplate::new(200).set_body_string("not an API description"),
        ResponseTemplate::new(200)
            .set_body_bytes(vec![0; super::super::MAX_SPEC_RESPONSE_BYTES + 1]),
    ] {
        respond(&server, response).await;
        assert!(load(&cache, &url, "a").await.is_err());
        advance(59).await;
        assert!(load(&cache, &url, "a").await.is_err());
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        advance(2).await;
    }
    respond(&server, spec(2)).await;
    let recovered = load(&cache, &url, "a").await.unwrap();
    let again = load(&cache, &url, "a").await.unwrap();
    assert!(Arc::ptr_eq(&recovered.value, &again.value));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn mounted_dns_refusal_is_rechecked() {
    use reqwest::dns::{Addrs, Name, Resolve, Resolving};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct PrivateDns(AtomicUsize);
    impl Resolve for PrivateDns {
        fn resolve(&self, _: Name) -> Resolving {
            self.0.fetch_add(1, Ordering::Relaxed);
            Box::pin(async {
                let address = "10.0.0.1:80".parse::<std::net::SocketAddr>().unwrap();
                Ok(Box::new(std::iter::once(address)) as Addrs)
            })
        }
    }

    let _guard = SpecCacheTestGuard::acquire();
    let dns = Arc::new(PrivateDns::default());
    crate::services::proxy_destination::http::with_test_pools(
        dns.clone(),
        Arc::new(|| reqwest::Client::builder().no_proxy()),
        async {
            for _ in 0..2 {
                let result = super::super::fetch_mcp_spec("http://private.test/spec", "a").await;
                assert!(matches!(result, Err(AppError::BadRequest(message))
                    if message.contains("public addresses")));
            }
        },
    )
    .await;
    assert_eq!(dns.0.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn cancelled_mounted_fetch_releases_waiters() {
    let _guard = SpecCacheTestGuard::acquire();
    let server = MockServer::start().await;
    let cache = cache_for(&server.uri());
    let url = format!("{}/openapi.json", server.uri());
    respond(&server, spec(1).set_delay(Duration::from_secs(10))).await;
    let mut pending = Box::pin(load(&cache, &url, "a"));
    tokio::select! {
        _ = &mut pending => panic!("request completed before cancellation"),
        _ = async {
            while server.received_requests().await.unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
        } => {}
    }
    drop(pending);
    respond(&server, spec(2)).await;
    assert!(load(&cache, &url, "a").await.is_ok());
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn public_mount_failure_never_hides_another_owners_refresh() {
    let _guard = SpecCacheTestGuard::acquire();
    let server = MockServer::start().await;
    let cache = cache_for(&server.uri());
    let url = format!("{}{PATH}", server.uri());
    respond(&server, ResponseTemplate::new(503)).await;
    let results = futures::future::join_all((0..16).map(|_| load(&cache, &url, "a"))).await;
    assert!(results.iter().all(Result::is_err));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    respond(&server, spec(2)).await;
    let refreshed = load(&cache, &url, "b").await.unwrap();
    let recovered = load(&cache, &url, "a").await.unwrap();
    assert!(Arc::ptr_eq(
        &refreshed.mcp_endpoints,
        &recovered.mcp_endpoints
    ));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn third_party_and_private_mounts_stay_owner_scoped() {
    let _guard = SpecCacheTestGuard::acquire();
    let server = MockServer::start().await;
    for (origin, path) in [
        ("https://api.example".to_owned(), PATH),
        (server.uri(), "/private"),
    ] {
        let cache = cache_for(&origin);
        let url = format!("{}{path}", server.uri());
        respond(&server, spec(1)).await;
        for owner in ["a", "a", "b"] {
            load(&cache, &url, owner).await.unwrap();
        }
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }
}

#[tokio::test]
async fn public_refresh_429_preserves_last_success_only_until_its_deadline() {
    let _guard = SpecCacheTestGuard::acquire();
    let server = MockServer::start().await;
    let cache = cache_for(&server.uri());
    let url = format!("{}{PATH}", server.uri());
    respond(&server, spec(1)).await;
    let good = load(&cache, &url, "a").await.unwrap();
    advance(600).await;
    respond(&server, ResponseTemplate::new(429)).await;
    for owner in ["b", "c"] {
        let stale = load(&cache, &url, owner).await.unwrap();
        assert_eq!(stale.value, good.value);
        assert_eq!(stale.byte_len, good.byte_len);
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    assert!(matches!(
        load(&cache, &format!("{url}?cold"), "a").await,
        Err(AppError::BadRequest(message)) if message.contains("HTTP 429")
    ));
    advance(86400 - 600 - 60).await;
    assert_eq!(load(&cache, &url, "a").await.unwrap().value, good.value);
    advance(60).await;
    assert!(matches!(
        load(&cache, &url, "a").await,
        Err(AppError::BadRequest(message)) if message.contains("HTTP 429")
    ));
}

#[tokio::test]
async fn public_refresh_recovers_after_bad_responses() {
    let _guard = SpecCacheTestGuard::acquire();
    let server = MockServer::start().await;
    let cache = cache_for(&server.uri());
    let url = format!("{}{PATH}", server.uri());
    respond(&server, spec(1)).await;
    let good = load(&cache, &url, "a").await.unwrap();
    for response in [
        ResponseTemplate::new(503),
        ResponseTemplate::new(200).set_body_string("{}"),
    ] {
        advance(600).await;
        respond(&server, response).await;
        assert_eq!(load(&cache, &url, "b").await.unwrap().value, good.value);
    }
    advance(600).await;
    respond(&server, spec(2)).await;
    assert_eq!(
        load(&cache, &url, "c").await.unwrap().value["info"]["version"],
        2
    );
}

#[tokio::test]
async fn public_rule_removal_invalidates_the_copy() {
    let _guard = SpecCacheTestGuard::acquire();
    let server = MockServer::start().await;
    let cache = cache_for(&server.uri());
    let url = format!("{}{PATH}", server.uri());
    respond(&server, spec(1)).await;
    load(&cache, &url, "a").await.unwrap();
    advance(600).await;
    for status in [404, 429] {
        respond(&server, ResponseTemplate::new(status)).await;
        assert!(matches!(
            load(&cache, &url, "b").await,
            Err(AppError::BadRequest(message)) if message.contains(&format!("HTTP {status}"))
        ));
        advance(60).await;
    }
}

#[test]
fn public_cache_bounds_entries_and_keeps_in_flight_slots() {
    let cache = cache_for("https://api.example");
    let url = |n: usize| Url::parse(&format!("https://api.example{PATH}?v={n}")).unwrap();
    let active = cache.slot(&url(0));
    for n in 1..=MAX_SPEC_CACHE_ENTRIES {
        cache.slot(&url(n));
    }
    assert!(Arc::ptr_eq(&active, &cache.slot(&url(0))));
    let entries = cache.entries.lock().unwrap();
    assert_eq!(entries.len(), MAX_SPEC_CACHE_ENTRIES);
    assert!(entries.contains_key(&url(MAX_SPEC_CACHE_ENTRIES)));
}
