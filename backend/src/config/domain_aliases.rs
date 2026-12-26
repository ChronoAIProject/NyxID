//! Explicit migration aliases. Request headers never expand this trust set.
use super::AppConfig;
use std::borrow::Cow;

#[derive(Clone, Debug, Default)]
pub struct DomainAliases {
    pub base_urls: Vec<String>,
    pub frontend_urls: Vec<String>,
    pub cookie_domains: Vec<String>,
    pub jwt_audience: Option<String>,
    /// The one API alias that names itself as issuer. Apps opt in by using it;
    /// `BASE_URL` and every other alias keep announcing `JWT_ISSUER`.
    pub issuer_url: Option<String>,
    /// Set by the token endpoint for one request received at `issuer_url`.
    pub(crate) request_issuer: Option<String>,
}

impl DomainAliases {
    pub(super) fn from_env(base_url: &str) -> Self {
        Self {
            base_urls: parse_origins(&std::env::var("BASE_URL_ALIASES").unwrap_or_default())
                .expect("BASE_URL_ALIASES must contain HTTPS origins only"),
            frontend_urls: parse_origins(
                &std::env::var("FRONTEND_URL_ALIASES").unwrap_or_default(),
            )
            .expect("FRONTEND_URL_ALIASES must contain HTTPS origins only"),
            cookie_domains: parse_cookie_domains(
                &std::env::var("COOKIE_DOMAIN_ALIASES").unwrap_or_default(),
            )
            .expect("COOKIE_DOMAIN_ALIASES must contain DNS cookie domains only"),
            jwt_audience: std::env::var("JWT_AUDIENCE")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            ..Default::default()
        }
        .with_issuer_url(&std::env::var("ISSUER_URL").unwrap_or_default(), base_url)
        .expect("ISSUER_URL must be one HTTPS origin other than BASE_URL")
    }

    /// Existing apps read `BASE_URL`, so it must never change the name it
    /// announces. The issuer address is always an API alias too.
    fn with_issuer_url(mut self, raw: &str, base_url: &str) -> Result<Self, &'static str> {
        let mut origins = parse_origins(raw)?;
        let Some(origin) = origins.pop() else {
            return Ok(self);
        };
        let same = |url: &str| {
            url::Url::parse(url).is_ok_and(|u| u.origin().ascii_serialization() == origin)
        };
        if !origins.is_empty() || same(base_url) {
            return Err("invalid issuer address");
        }
        if !self.base_urls.contains(&origin) {
            self.base_urls.push(origin.clone());
        }
        self.issuer_url = Some(origin);
        Ok(self)
    }
}

fn entries(raw: &str) -> Result<Vec<&str>, &'static str> {
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let entries: Vec<_> = raw.split(',').map(str::trim).collect();
    if entries.len() > 32 || entries.iter().any(|s| s.is_empty()) {
        return Err("invalid alias list");
    }
    Ok(entries)
}

pub(super) fn parse_origins(raw: &str) -> Result<Vec<String>, &'static str> {
    entries(raw)?
        .into_iter()
        .map(|s| {
            let url = url::Url::parse(s).map_err(|_| "invalid origin")?;
            let origin = url.origin().ascii_serialization();
            // Inspect the raw authority too: URL parsers normalize dot paths and
            // backslashes, which must not turn a path-bearing setting into an origin.
            let authority = s.split_once("://").ok_or("invalid origin")?.1;
            let authority = authority.strip_suffix('/').unwrap_or(authority);
            if url.scheme() != "https"
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
                || authority.contains(['/', '\\', '@', '?', '#', '%'])
                || authority
                    .bytes()
                    .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
            {
                return Err("invalid origin");
            }
            Ok(origin)
        })
        .collect()
}

pub(super) fn parse_cookie_domains(raw: &str) -> Result<Vec<String>, &'static str> {
    entries(raw)?
        .into_iter()
        .map(|s| {
            let domain = s.strip_prefix('.').unwrap_or(s);
            if domain.len() > 253
                || !domain.contains('.')
                || domain.parse::<std::net::IpAddr>().is_ok()
                || domain.split('.').any(|part| {
                    part.is_empty()
                        || part.len() > 63
                        || part.starts_with('-')
                        || part.ends_with('-')
                        || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
            {
                return Err("invalid cookie domain");
            }
            Ok(s.to_ascii_lowercase())
        })
        .collect()
}

/// Suppress repeated log messages without retaining unbounded User-Agent data.
/// At capacity, wait for the next expiry before admitting new keys.
#[derive(Default)]
pub(crate) struct LogWindow(std::sync::Mutex<LogEntries>);

#[derive(Default)]
struct LogEntries {
    keys: std::collections::HashMap<(String, String), std::time::Instant>,
    next_expiry: Option<std::time::Instant>,
}

impl LogWindow {
    pub(crate) fn admit(&self, namespace: &str, key: &str, seconds: u64) -> bool {
        let now = std::time::Instant::now();
        let mut entries = self.0.lock().unwrap_or_else(|err| err.into_inner());
        if entries.keys.len() >= 8192 {
            if entries.next_expiry.is_some_and(|deadline| deadline > now) {
                return false;
            }
            entries.keys.retain(|_, deadline| *deadline > now);
            entries.next_expiry = entries.keys.values().copied().min();
            if entries.keys.len() >= 8192 {
                return false;
            }
        }
        let key = (namespace.to_owned(), key.to_owned());
        if entries
            .keys
            .get(&key)
            .is_some_and(|deadline| *deadline > now)
        {
            return false;
        }
        entries
            .keys
            .insert(key, now + std::time::Duration::from_secs(seconds));
        true
    }
}

impl AppConfig {
    pub fn jwt_audience(&self) -> &str {
        self.domain_aliases
            .jwt_audience
            .as_deref()
            .unwrap_or(&self.base_url)
    }
    fn trusted_names<'a>(&'a self, default: &'a str) -> Vec<&'a str> {
        let mut names = vec![default];
        for origin in self.accepted_base_urls() {
            if !names.contains(&origin) {
                names.push(origin);
            }
        }
        names
    }
    pub fn accepted_jwt_issuers(&self) -> Vec<&str> {
        self.trusted_names(&self.jwt_issuer)
    }
    pub fn accepted_jwt_audiences(&self) -> Vec<&str> {
        self.trusted_names(self.jwt_audience())
    }
    /// Where apps get the new issuer, once an address is configured for it.
    pub fn issuer_url(&self) -> Option<&str> {
        self.domain_aliases
            .issuer_url
            .as_deref()
            .filter(|url| *url != self.jwt_issuer)
    }
    /// Only names that some address announces can be chosen.
    pub fn available_issuers(&self) -> Vec<String> {
        std::iter::once(self.jwt_issuer.as_str())
            .chain(self.issuer_url())
            .map(str::to_owned)
            .collect()
    }
    pub fn recommended_issuer(&self) -> String {
        self.issuer_url().unwrap_or(&self.jwt_issuer).to_owned()
    }
    /// The issuer without an explicit choice: it follows the address the app
    /// used for this request.
    pub(crate) fn default_token_issuer(&self) -> &str {
        self.domain_aliases
            .request_issuer
            .as_deref()
            .unwrap_or(&self.jwt_issuer)
    }
    pub fn validate_token_issuer(&self, value: Option<&str>) -> crate::errors::AppResult<()> {
        if value
            .is_some_and(|issuer| issuer != self.jwt_issuer && Some(issuer) != self.issuer_url())
        {
            return Err(crate::errors::AppError::ValidationError(
                "Token issuer must be one of the available issuers".into(),
            ));
        }
        Ok(())
    }

    /// A retired alias must never interrupt sign-in. Return only configured strings.
    pub fn token_issuer(&self, kind: &'static str, id: &str, value: Option<&str>) -> &str {
        if let Some(value) = value {
            if value == self.jwt_issuer {
                return &self.jwt_issuer;
            }
            if let Some(issuer) = self.issuer_url().filter(|issuer| *issuer == value) {
                return issuer;
            }
            use std::sync::LazyLock;
            static WARNINGS: LazyLock<LogWindow> = LazyLock::new(LogWindow::default);
            if WARNINGS.admit(kind, id, 3600) {
                tracing::warn!(kind, id, "Configured token issuer retired, using default");
            }
        }
        self.default_token_issuer()
    }

    pub fn accepts_jwt_issuer(&self, issuer: &str) -> bool {
        self.accepted_jwt_issuers().contains(&issuer)
    }
    pub fn accepted_base_urls(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.base_url.as_str())
            .chain(self.domain_aliases.base_urls.iter().map(String::as_str))
    }
    pub fn accepted_frontend_urls(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.frontend_url.as_str())
            .chain(self.domain_aliases.frontend_urls.iter().map(String::as_str))
    }
    pub fn frontend_origin_allowed(&self, origin: &str) -> bool {
        self.accepted_frontend_urls()
            .take(if self.browser_sso.isolated_cookies {
                1
            } else {
                usize::MAX
            })
            .any(|s| url::Url::parse(s).is_ok_and(|u| u.origin().ascii_serialization() == origin))
    }
    /// Exact origin/prefix boundary; never accepts lookalike hosts or URL credentials.
    pub fn canonical_base_url<'a>(&self, value: &'a str) -> Cow<'a, str> {
        for alias in &self.domain_aliases.base_urls {
            if let Some(rest) = value.strip_prefix(alias)
                && (rest.is_empty() || rest.starts_with('/'))
            {
                return Cow::Owned(format!("{}{rest}", self.base_url.trim_end_matches('/')));
            }
        }
        Cow::Borrowed(value)
    }
    pub fn same_base_url(&self, left: &str, right: &str) -> bool {
        self.canonical_base_url(left) == self.canonical_base_url(right)
    }
    pub fn canonical_resources(&self, values: &[String]) -> Vec<String> {
        values
            .iter()
            .map(|s| self.canonical_base_url(s).into_owned())
            .collect()
    }
    pub fn resources_equal(&self, left: &[String], right: &[String]) -> bool {
        left.len() == right.len()
            && left
                .iter()
                .zip(right)
                .all(|(a, b)| self.same_base_url(a, b))
    }
    pub fn trusted_return_to(&self, value: &str) -> bool {
        if value.contains('\\') || value.bytes().any(|b| b <= 0x1F || b >= 0x7F) {
            return false;
        }
        let Ok(parsed) = url::Url::parse(value) else {
            return false;
        };
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return false;
        }
        self.accepted_frontend_urls()
            .take(if self.browser_sso.isolated_cookies {
                1
            } else {
                usize::MAX
            })
            .chain(self.accepted_base_urls())
            .any(|s| {
                url::Url::parse(s).is_ok_and(|allowed| allowed.origin() == parsed.origin())
                    && value.starts_with(&format!("{}/", s.trim_end_matches('/')))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_browser_origin_and_return_urls_reject_aliases_and_parser_bypasses() {
        let mut config = crate::test_utils::test_app_config();
        config.frontend_url = "https://nyxid.example/".into();
        config.base_url = "https://api.nyxid.example".into();
        config.domain_aliases.frontend_urls = vec!["https://tenant.nyxid.example".into()];
        config.domain_aliases.base_urls = vec!["https://old-api.nyxid.example".into()];
        for isolated in [false, true] {
            config.browser_sso.isolated_cookies = isolated;
            assert!(config.frontend_origin_allowed("https://nyxid.example"));
            assert_eq!(
                config.frontend_origin_allowed("https://tenant.nyxid.example"),
                !isolated
            );
            assert_eq!(
                config.trusted_return_to("https://tenant.nyxid.example/home"),
                !isolated
            );
            for allowed in [
                "https://nyxid.example/home",
                "https://nyxid.example/services?q=caf%C3%A9",
                "https://api.nyxid.example/home",
                "https://old-api.nyxid.example/home",
            ] {
                assert!(config.trusted_return_to(allowed), "{allowed}");
            }
            for bad in [
                r"https://nyxid.example/\evil.example/home",
                r"https://nyxid.example\@evil.example/home",
                "https://nyxid.example@evil.example/home",
                "https://user:pass@nyxid.example/home",
                "https://nyxid.example.evil/home",
                "https://nyxid.example:444/home",
                "//nyxid.example/home",
                "https://nyxid.example/services?q=café",
                "https://nyxid.example/home\t",
                "https://nyxid.example/home\r\nX-Injected: 1",
                "https://nyxid.example/home\x7f",
            ] {
                assert!(!config.trusted_return_to(bad), "{bad}");
            }
        }
    }

    #[test]
    fn domain_alias_origins_are_explicit_https_origins() {
        assert!(parse_origins(" \t ").unwrap().is_empty());
        assert_eq!(
            parse_origins("https://old.example, https://other.example/").unwrap(),
            ["https://old.example", "https://other.example"]
        );
        assert_eq!(
            parse_origins("https://OLD.example:443/").unwrap(),
            ["https://old.example"]
        );
        for bad in [
            "http://old.example",
            "https://old.example/path",
            "https://old.example//",
            "https://old.example?x",
            "https://old.example#x",
            "https://user@old.example",
            "https://old.example,",
            "https://old.example/../",
            "https://old.example\\evil",
        ] {
            assert!(parse_origins(bad).is_err(), "{bad}");
        }
        assert!(parse_origins(&["https://old.example"; 33].join(",")).is_err());
    }

    #[test]
    fn domain_alias_cookie_domains_cannot_inject_attributes() {
        assert_eq!(
            parse_cookie_domains(".OLD.example, api.example.com").unwrap(),
            [".old.example", "api.example.com"]
        );
        for bad in [
            "https://old.example",
            "old.example:443",
            "old.example; Secure",
            "*.old.example",
            ".",
            "localhost",
            "127.0.0.1",
            "a..example",
            "-a.example",
        ] {
            assert!(parse_cookie_domains(bad).is_err(), "{bad}");
        }
        assert!(parse_cookie_domains("").unwrap().is_empty());
    }

    #[test]
    fn two_issuers_log_windows_are_per_origin_and_agent() {
        let window = LogWindow::default();
        assert!(window.admit("one", "agent", 600));
        assert!(!window.admit("one", "agent", 600));
        assert!(window.admit("two", "agent", 600));
        assert!(window.admit("one", "other", 600));
    }

    #[test]
    fn two_issuers_include_canonical_origin_once_with_pinned_defaults() {
        let mut config = crate::test_utils::test_app_config();
        config.jwt_issuer = "https://old.example".into();
        config.domain_aliases.jwt_audience = Some(config.jwt_issuer.clone());
        config.base_url = "https://new.example".into();
        config.domain_aliases.base_urls = vec![config.jwt_issuer.clone(), config.base_url.clone()];
        let expected = ["https://old.example", "https://new.example"];
        assert_eq!(config.accepted_jwt_issuers(), expected);
        assert_eq!(config.accepted_jwt_audiences(), expected);
    }

    #[test]
    fn issuer_address_is_one_new_origin_and_changes_no_default() {
        let base = "https://api.example/";
        let aliases = |raw: &str| DomainAliases::default().with_issuer_url(raw, base);
        assert!(aliases("").unwrap().issuer_url.is_none());
        for bad in [
            "https://api.example",
            "http://auth.example",
            "https://auth.example/path",
            "https://auth.example,https://other.example",
        ] {
            assert!(aliases(bad).is_err(), "{bad}");
        }
        let mut config = crate::test_utils::test_app_config();
        config.base_url = "https://api.example".into();
        config.jwt_issuer = "https://old.example".into();
        config.domain_aliases = aliases("https://AUTH.example/").unwrap();
        assert_eq!(config.issuer_url(), Some("https://auth.example"));
        assert!(config.accepts_jwt_issuer("https://auth.example"));
        assert_eq!(
            config.available_issuers(),
            ["https://old.example", "https://auth.example"]
        );
        assert_eq!(config.recommended_issuer(), "https://auth.example");
        assert_eq!(config.default_token_issuer(), "https://old.example");
        // Announced by no address, so it cannot be chosen.
        assert!(
            config
                .validate_token_issuer(Some("https://api.example"))
                .is_err()
        );
        config.jwt_issuer = "https://auth.example".into();
        assert!(config.issuer_url().is_none());
        assert_eq!(config.available_issuers(), ["https://auth.example"]);
    }

    #[test]
    fn domain_alias_defaults_preserve_single_origin_and_audience() {
        let mut config = crate::test_utils::test_app_config();
        config.jwt_issuer = config.base_url.clone();
        assert_eq!(config.jwt_audience(), config.base_url);
        assert_eq!(config.accepted_jwt_issuers(), [config.jwt_issuer.as_str()]);
        assert_eq!(config.accepted_jwt_audiences(), [config.base_url.as_str()]);
        assert_eq!(
            config.accepted_base_urls().collect::<Vec<_>>(),
            [config.base_url.as_str()]
        );
        assert_eq!(
            config.canonical_base_url("https://old.example/mcp"),
            "https://old.example/mcp"
        );
        assert!(!config.trusted_return_to("https://old.example/login"));
    }

    #[test]
    fn domain_alias_prefixes_do_not_expand_to_unconfigured_hosts() {
        let mut config = crate::test_utils::test_app_config();
        config.base_url = "https://new.example".into();
        config.domain_aliases.base_urls = vec!["https://old.example".into()];
        config.domain_aliases.frontend_urls = vec!["https://old-app.example".into()];
        assert_eq!(
            config.canonical_base_url("https://old.example/api/v1/proxy/s/test"),
            "https://new.example/api/v1/proxy/s/test"
        );
        for value in [
            "https://old.example.evil/mcp",
            "https://old.example@evil/mcp",
            "https://old.example:444/mcp",
        ] {
            assert_eq!(config.canonical_base_url(value), value);
            assert!(!config.trusted_return_to(value));
        }
        assert!(config.trusted_return_to("https://old-app.example/login"));
        assert!(config.frontend_origin_allowed("https://old-app.example"));
        assert!(!config.accepts_jwt_issuer("https://old-app.example"));
    }
}
