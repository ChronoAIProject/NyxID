//! Exact, task-scoped DNS answers for tests that store or validate domain URLs.
//! Unknown names fail within the scope; no system DNS or destination-policy bypass.
use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

use crate::services::proxy_destination::http::{test_lookup, with_test_pools};

tokio::task_local! { static PUBLIC_URL_DNS: (); }

/// Metadata validation opts in separately from existing HTTP transport scopes.
pub(crate) fn test_public_url_lookup(host: &str) -> Option<Resolving> {
    PUBLIC_URL_DNS
        .try_with(|_| test_lookup(host))
        .ok()
        .flatten()
}

struct TestDns {
    answers: HashMap<String, Vec<IpAddr>>,
}

impl Resolve for TestDns {
    fn resolve(&self, name: Name) -> Resolving {
        let answers = self.answers.get(name.as_str()).cloned();
        Box::pin(async move {
            let answers = answers.ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "hostname is not registered in this test DNS scope",
                )
            })?;
            Ok(Box::new(answers.into_iter().map(|ip| SocketAddr::new(ip, 0))) as Addrs)
        })
    }
}

pub(crate) async fn with_test_dns<const N: usize, F: Future>(
    answers: [(&str, Vec<IpAddr>); N],
    work: F,
) -> F::Output {
    let mut records = HashMap::new();
    for (host, addresses) in answers {
        assert!(
            records.insert(host.to_owned(), addresses).is_none(),
            "duplicate test DNS hostname"
        );
    }
    PUBLIC_URL_DNS
        .scope(
            (),
            with_test_pools(
                Arc::new(TestDns { answers: records }),
                Arc::new(|| reqwest::Client::builder().no_proxy()),
                work,
            ),
        )
        .await
}

/// Preserve a test's original domain URLs while supplying public DNS answers.
/// Callers name each exact hostname; spawned tasks must enter their own scope.
pub(crate) async fn with_public_test_dns<const N: usize, F: Future>(
    hosts: [&str; N],
    work: F,
) -> F::Output {
    with_test_dns(
        hosts.map(|host| (host, vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))])),
        work,
    )
    .await
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use crate::services::proxy_destination::{Destination, http::test_lookup};
    use crate::services::url_validation::validate_public_http_url;
    use crate::test_utils::{test_public_url_lookup, with_public_test_dns, with_test_dns};

    const HOST: &str = "example.com";
    const URL: &str = "https://example.com:8443/original-path";

    async fn public_metadata_is_allowed() -> bool {
        validate_public_http_url(URL, "fixture_url").await.is_ok()
    }

    async fn direct_destination_is_allowed() -> bool {
        Destination::for_request(None, URL, URL).await.is_ok()
    }

    #[tokio::test]
    async fn existing_transport_dns_scope_does_not_enable_metadata_override() {
        let dns = super::TestDns {
            answers: std::collections::HashMap::from([(
                HOST.to_owned(),
                vec!["127.0.0.1".parse().unwrap()],
            )]),
        };
        crate::services::proxy_destination::http::with_test_pools(
            std::sync::Arc::new(dns),
            std::sync::Arc::new(|| reqwest::Client::builder().no_proxy()),
            async {
                assert!(test_lookup(HOST).is_some());
                assert!(test_public_url_lookup(HOST).is_none());
                with_public_test_dns([HOST], async {
                    assert!(test_public_url_lookup(HOST).is_some());
                    assert!(public_metadata_is_allowed().await);
                })
                .await;
                assert!(test_lookup(HOST).is_some());
                assert!(test_public_url_lookup(HOST).is_none());
            },
        )
        .await;
        assert!(test_lookup(HOST).is_none());
        assert!(test_public_url_lookup(HOST).is_none());
    }

    #[tokio::test]
    async fn controlled_dns_preserves_domain_and_public_destination_checks() {
        with_public_test_dns([HOST], async {
            let parsed = url::Url::parse(URL).unwrap();
            assert_eq!(parsed.as_str(), URL);
            assert_eq!(parsed.host_str(), Some(HOST));
            assert!(public_metadata_is_allowed().await);
            assert!(direct_destination_is_allowed().await);
            let answers = test_lookup(HOST)
                .unwrap()
                .await
                .unwrap()
                .collect::<Vec<_>>();
            assert_eq!(answers.len(), 1);
            assert_eq!(answers[0].ip(), "93.184.216.34".parse::<IpAddr>().unwrap());
        })
        .await;
    }

    #[tokio::test]
    async fn controlled_dns_does_not_bypass_private_mixed_reserved_or_empty_answers() {
        for answers in [
            vec!["10.0.0.1"],
            vec!["93.184.216.34", "10.0.0.1"],
            vec!["198.18.0.150"],
            vec![],
        ] {
            let addresses = answers.iter().map(|ip| ip.parse().unwrap()).collect();
            with_test_dns([(HOST, addresses)], async {
                assert!(!public_metadata_is_allowed().await, "{answers:?}");
                assert!(!direct_destination_is_allowed().await, "{answers:?}");
            })
            .await;
        }
    }

    #[tokio::test]
    async fn controlled_dns_unknown_host_fails_closed_and_scope_is_cleaned_up() {
        assert!(test_lookup(HOST).is_none());
        with_public_test_dns([HOST], async {
            let unknown = "unregistered.example.com";
            assert!(test_lookup(unknown).unwrap().await.is_err());
            let url = format!("https://{unknown}/path");
            assert!(validate_public_http_url(&url, "fixture_url").await.is_err());
            assert!(Destination::for_request(None, &url, &url).await.is_err());
            assert!(public_metadata_is_allowed().await);
            with_test_dns([(HOST, vec!["198.18.0.150".parse().unwrap()])], async {
                assert!(!public_metadata_is_allowed().await);
            })
            .await;
            assert!(public_metadata_is_allowed().await);
        })
        .await;
        assert!(test_lookup(HOST).is_none());
    }

    #[tokio::test]
    async fn controlled_dns_concurrent_scopes_keep_distinct_answers() {
        let (public, private) = tokio::join!(
            with_public_test_dns([HOST], public_metadata_is_allowed()),
            with_test_dns(
                [(HOST, vec!["10.0.0.1".parse().unwrap()])],
                public_metadata_is_allowed(),
            ),
        );
        assert!(public);
        assert!(!private);
        assert!(test_lookup(HOST).is_none());
    }

    #[tokio::test]
    async fn controlled_dns_spawned_child_requires_explicit_scope() {
        with_public_test_dns([HOST], async {
            assert!(
                tokio::spawn(async { test_lookup(HOST).is_none() })
                    .await
                    .unwrap()
            );
            let child = tokio::spawn(with_public_test_dns([HOST], async {
                assert!(public_metadata_is_allowed().await);
                assert!(direct_destination_is_allowed().await);
            }));
            child.await.unwrap();
            assert!(public_metadata_is_allowed().await);
        })
        .await;
        assert!(test_lookup(HOST).is_none());
    }
}
