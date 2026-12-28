use std::env;
use url::Url;
use zeroize::Zeroizing;

pub const CALLBACK_PATH: &str = "/api/v1/auth/browser-sso/callback";

#[derive(Clone, Default)]
pub struct BrowserSso {
    pub cookie_namespace: Option<String>,
    pub isolated_cookies: bool,
    pub cutover_at: Option<bson::DateTime>,
    pub cleanup_domains: Vec<String>,
    pub restricted_client_id: Option<String>,
    pub upstream: Option<Upstream>,
}

#[derive(Clone)]
pub struct Upstream {
    pub issuer: String,
    pub browser_origin: Url,
    pub client_id: String,
    pub client_secret: Zeroizing<String>,
    pub status_max_age_secs: u64,
    pub http: reqwest::Client,
}

pub fn https_url(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    (url.scheme() == "https"
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

pub fn https_origin(value: &str) -> Option<Url> {
    https_url(value).filter(|url| url.path() == "/")
}

fn cookie_namespace(value: Result<String, env::VarError>) -> Option<String> {
    match value {
        Err(env::VarError::NotPresent) => None,
        Ok(value)
            if (1..=32).contains(&value.len())
                && value
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
                && value.starts_with(|c: char| c.is_ascii_lowercase()) =>
        {
            Some(value)
        }
        _ => panic!(
            "BROWSER_COOKIE_NAMESPACE must start with a lowercase letter and contain 1-32 lowercase ASCII letters, digits or hyphens"
        ),
    }
}

impl BrowserSso {
    pub(super) fn from_env() -> Self {
        let get = |name: &str| env::var(name).ok().filter(|value| !value.is_empty());
        let id = get("SSO_CLIENT_ID");
        let restricted_client_id = get("SSO_RESTRICTED_CLIENT_ID");
        for client in [id.as_deref(), restricted_client_id.as_deref()]
            .into_iter()
            .flatten()
        {
            assert!(
                uuid::Uuid::parse_str(client).is_ok(),
                "Browser SSO client IDs must be UUIDs"
            );
        }
        let status_age = get("SSO_STATUS_MAX_AGE_SECS");
        let ca_file = get("SSO_UPSTREAM_CA_FILE");
        let upstream = match (
            get("SSO_UPSTREAM_ISSUER"),
            get("SSO_UPSTREAM_BROWSER_ORIGIN"),
            id,
            get("SSO_CLIENT_SECRET"),
        ) {
            (None, None, None, None) if status_age.is_none() && ca_file.is_none() => None,
            (Some(issuer), Some(browser_origin), Some(client_id), Some(secret)) => {
                assert!(
                    secret.len() >= 32,
                    "SSO_CLIENT_SECRET must contain at least 32 bytes"
                );
                let status_max_age_secs = status_age
                    .map(|value| {
                        value
                            .parse::<u64>()
                            .ok()
                            .filter(|age| (1..=300).contains(age))
                            .expect("SSO_STATUS_MAX_AGE_SECS must be between 1 and 300")
                    })
                    .unwrap_or(300);
                let parsed_issuer = https_url(&issuer).expect("SSO_UPSTREAM_ISSUER must be HTTPS");
                assert!(
                    issuer == parsed_issuer.as_str()
                        || (parsed_issuer.path() == "/"
                            && issuer == parsed_issuer.origin().ascii_serialization()),
                    "SSO_UPSTREAM_ISSUER must use the issuer's canonical spelling"
                );
                let mut http = reqwest::Client::builder()
                    .https_only(true)
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(std::time::Duration::from_secs(5))
                    .no_proxy();
                if let Some(path) = ca_file {
                    let pem = std::fs::read(path).expect("Could not read SSO_UPSTREAM_CA_FILE");
                    for certificate in reqwest::Certificate::from_pem_bundle(&pem)
                        .expect("Invalid SSO_UPSTREAM_CA_FILE certificates")
                    {
                        http = http.add_root_certificate(certificate);
                    }
                }
                Some(Upstream {
                    issuer,
                    browser_origin: https_origin(&browser_origin)
                        .expect("SSO_UPSTREAM_BROWSER_ORIGIN must be an HTTPS origin"),
                    client_id,
                    client_secret: Zeroizing::new(secret),
                    status_max_age_secs,
                    http: http
                        .build()
                        .expect("Could not initialize browser SSO HTTP client"),
                })
            }
            _ => panic!("Incomplete browser SSO relying-party configuration"),
        };
        assert!(
            upstream.is_none() || restricted_client_id.is_none(),
            "Browser SSO provider and relying-party roles require separate deployments"
        );
        let isolated_cookies = match get("BROWSER_COOKIE_ISOLATION").as_deref() {
            None | Some("false") => false,
            Some("true") => true,
            _ => panic!("BROWSER_COOKIE_ISOLATION must be true or false"),
        };
        Self {
            cookie_namespace: cookie_namespace(env::var("BROWSER_COOKIE_NAMESPACE")),
            isolated_cookies,
            cutover_at: None,
            cleanup_domains: super::domain_aliases::parse_cookie_domains(
                &get("BROWSER_LEGACY_COOKIE_DOMAINS").unwrap_or_default(),
            )
            .expect("Invalid BROWSER_LEGACY_COOKIE_DOMAINS"),
            restricted_client_id,
            upstream,
        }
    }

    pub fn validate(&self, config: &super::AppConfig) {
        if !self.isolated_cookies {
            assert!(
                self.upstream.is_none() && self.restricted_client_id.is_none(),
                "Browser SSO requires BROWSER_COOKIE_ISOLATION"
            );
            return;
        }
        let browser = https_origin(&config.frontend_url)
            .expect("Browser cookie isolation requires an HTTPS FRONTEND_URL");
        assert!(
            https_origin(&config.base_url).is_some(),
            "Browser cookie isolation requires an HTTPS BASE_URL"
        );
        assert!(
            https_url(&config.jwt_issuer).is_some(),
            "Browser cookie isolation requires an HTTPS JWT_ISSUER"
        );
        assert!(
            config.cookie_domain.is_none() && config.domain_aliases.cookie_domains.is_empty(),
            "Unset COOKIE_DOMAIN and COOKIE_DOMAIN_ALIASES before activating browser cookie isolation"
        );
        for domain in &self.cleanup_domains {
            let host = browser.host_str().expect("HTTPS origin host");
            let domain = domain.trim_start_matches('.');
            assert!(
                host == domain
                    || host
                        .strip_suffix(domain)
                        .is_some_and(|prefix| prefix.ends_with('.')),
                "BROWSER_LEGACY_COOKIE_DOMAINS must match FRONTEND_URL"
            );
        }
        if let Some(upstream) = &self.upstream {
            assert_ne!(
                upstream.browser_origin.host_str(),
                browser.host_str(),
                "The upstream browser and relying party require different cookie hosts"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespace_is_optional_and_unambiguous() {
        assert_eq!(cookie_namespace(Err(env::VarError::NotPresent)), None);
        assert_eq!(
            cookie_namespace(Ok("test-2".into())).as_deref(),
            Some("test-2")
        );
        for invalid in [
            "",
            " ",
            " staging",
            "A",
            "-a",
            "a_b",
            "__Host-x",
            "a=b",
            "a; Secure",
            "a\\x",
            "部署",
            &"a".repeat(33),
        ] {
            assert!(std::panic::catch_unwind(|| cookie_namespace(Ok(invalid.into()))).is_err());
        }
    }
}
