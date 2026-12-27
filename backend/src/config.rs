pub mod browser_sso;
pub mod domain_aliases;
pub mod mobile_app_links;

use std::{
    env,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
};

/// Validated operator destination. Debug never exposes its authentication key.
#[derive(Clone)]
pub struct CrashDestinationConfig {
    pub endpoint: url::Url,
    pub auth: String,
}
impl std::fmt::Debug for CrashDestinationConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CrashDestinationConfig([REDACTED])")
    }
}
impl CrashDestinationConfig {
    pub fn parse(dsn: &str) -> Result<Self, &'static str> {
        Self::parse_inner(dsn, false)
    }
    #[cfg(test)]
    pub(crate) fn for_test(dsn: &str) -> Result<Self, &'static str> {
        Self::parse_inner(dsn, true)
    }
    fn parse_inner(dsn: &str, test_http: bool) -> Result<Self, &'static str> {
        let mut endpoint = url::Url::parse(dsn).map_err(|_| "Invalid crash DSN")?;
        let project = endpoint
            .path()
            .strip_prefix('/')
            .ok_or("Invalid crash DSN")?
            .to_owned();
        let key = endpoint.username().to_owned();
        if (endpoint.scheme() != "https"
            && !(test_http
                && endpoint.scheme() == "http"
                && endpoint.host_str() == Some("127.0.0.1")))
            || endpoint.host_str().is_none()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
            || project.is_empty()
            || !project.bytes().all(|b| b.is_ascii_digit())
            || key.is_empty()
            || key.len() > 128
            || !key.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return Err("Invalid crash DSN");
        }
        endpoint.set_username("").map_err(|_| "Invalid crash DSN")?;
        endpoint.set_path(&format!("/api/{project}/envelope/"));
        Ok(Self {
            endpoint,
            auth: format!("Sentry sentry_version=7,sentry_key={key}"),
        })
    }
}
#[derive(Clone, Debug)]
pub struct CrashReportingConfig {
    pub web: Option<CrashDestinationConfig>,
    pub mobile: Option<CrashDestinationConfig>,
    pub retention_days: u32,
    pub export_interval_secs: u64,
}
impl Default for CrashReportingConfig {
    fn default() -> Self {
        Self {
            web: None,
            mobile: None,
            retention_days: 30,
            export_interval_secs: 10,
        }
    }
}
impl CrashReportingConfig {
    fn load(
        mut read: impl FnMut(&str) -> Result<String, env::VarError>,
    ) -> Result<Self, &'static str> {
        let mut value = |key| match read(key) {
            Ok(v) if v.trim().is_empty() => Ok(None),
            Ok(v) => Ok(Some(v)),
            Err(env::VarError::NotPresent) => Ok(None),
            Err(_) => Err("Invalid crash configuration"),
        };
        let web = value("CRASH_REPORTS_SENTRY_DSN_WEB")?;
        let mobile = value("CRASH_REPORTS_SENTRY_DSN_MOBILE")?;
        let retention = value("CRASH_REPORTS_RETENTION_DAYS")?;
        let interval = value("CRASH_REPORTS_EXPORT_INTERVAL_SECS")?;
        let retention_days = retention
            .as_deref()
            .unwrap_or("30")
            .parse::<u32>()
            .map_err(|_| "Invalid crash retention")?;
        if !(1..=30).contains(&retention_days) {
            return Err("Crash retention must be 1–30 days");
        }
        let export_interval_secs = interval
            .as_deref()
            .unwrap_or("10")
            .parse::<u64>()
            .map_err(|_| "Invalid crash export interval")?;
        if export_interval_secs > 86400 {
            return Err("Crash export interval exceeds one day");
        }
        let destination = |v: Option<String>| {
            v.filter(|s| !s.is_empty())
                .map(|s| CrashDestinationConfig::parse(&s))
                .transpose()
        };
        Ok(Self {
            web: destination(web)?,
            mobile: destination(mobile)?,
            retention_days,
            export_interval_secs,
        })
    }
}

pub const DEFAULT_CHANNEL_MEDIA_MAX_BYTES: u64 = 20 * 1024 * 1024;

const DEFAULT_INTERNAL_BIND_ADDR: &str = "127.0.0.1:3002";

fn resolve_internal_advertise_url(
    explicit_url: Option<&str>,
    pod_ip: Option<&str>,
    internal_bind_addr: &str,
    hostname: Option<&str>,
    detect_ip: impl FnOnce() -> Option<IpAddr>,
) -> String {
    if let Some(explicit_url) = explicit_url {
        return explicit_url.to_string();
    }

    let bind_addr = internal_bind_addr.parse::<SocketAddr>().ok();
    let port = bind_addr.map(|address| address.port()).unwrap_or_default();
    if let Some(pod_ip) = pod_ip {
        return internal_http_url(pod_ip, port);
    }
    if bind_addr.is_some_and(|address| !address.ip().is_loopback())
        && let Some(detected_ip) = detect_ip()
    {
        return internal_http_url(&detected_ip.to_string(), port);
    }
    internal_http_url(hostname.unwrap_or("127.0.0.1"), port)
}

fn internal_http_url(host: &str, port: u16) -> String {
    if host.parse::<Ipv6Addr>().is_ok() {
        format!("http://[{host}]:{port}")
    } else {
        format!("http://{host}:{port}")
    }
}

fn detect_internal_advertise_ip() -> Option<IpAddr> {
    for target in [
        SocketAddr::from(([10, 255, 255, 255], 1)),
        SocketAddr::from(([8, 8, 8, 8], 80)),
    ] {
        let Ok(socket) = UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], 0))) else {
            continue;
        };
        if socket.connect(target).is_err() {
            continue;
        }
        let Some(address) = socket.local_addr().ok().map(|address| address.ip()) else {
            continue;
        };
        if is_advertisable_ip(address) {
            return Some(address);
        }
    }
    None
}

fn is_advertisable_ip(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            !address.is_unspecified()
                && !address.is_loopback()
                && !address.is_link_local()
                && !address.is_multicast()
                && address != Ipv4Addr::BROADCAST
        }
        IpAddr::V6(address) => {
            !address.is_unspecified()
                && !address.is_loopback()
                && !address.is_unicast_link_local()
                && !address.is_multicast()
        }
    }
}

/// Canonicalize IPv4-mapped IPv6 addresses so trust and rate-limit decisions
/// cannot split one endpoint across two address-family representations.
pub fn normalize_ip_address(address: IpAddr) -> IpAddr {
    match address {
        IpAddr::V6(address) => address
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(address)),
        address => address,
    }
}

/// A single trusted reverse-proxy address or CIDR range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrustedProxyRange {
    network: IpAddr,
    prefix_len: u8,
}

impl TrustedProxyRange {
    pub fn contains(&self, address: IpAddr) -> bool {
        let network = normalize_ip_address(self.network);
        let address = normalize_ip_address(address);
        match (network, address) {
            (IpAddr::V4(network), IpAddr::V4(address)) => {
                let mask = if self.prefix_len == 0 {
                    0
                } else {
                    u32::MAX << (32 - u32::from(self.prefix_len))
                };
                u32::from(network) & mask == u32::from(address) & mask
            }
            (IpAddr::V6(network), IpAddr::V6(address)) => {
                let mask = if self.prefix_len == 0 {
                    0
                } else {
                    u128::MAX << (128 - u32::from(self.prefix_len))
                };
                u128::from(network) & mask == u128::from(address) & mask
            }
            _ => false,
        }
    }
}

impl From<IpAddr> for TrustedProxyRange {
    fn from(address: IpAddr) -> Self {
        let address = normalize_ip_address(address);
        Self {
            network: address,
            prefix_len: if address.is_ipv4() { 32 } else { 128 },
        }
    }
}

impl std::str::FromStr for TrustedProxyRange {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (address, explicit_prefix_len) = match value.split_once('/') {
            Some((address, prefix)) => {
                if prefix.contains('/') {
                    return Err("multiple prefix separators".to_string());
                }
                let address = address
                    .parse::<IpAddr>()
                    .map_err(|error| error.to_string())?;
                let prefix_len = prefix
                    .parse::<u8>()
                    .map_err(|_| "prefix is not an unsigned integer".to_string())?;
                (address, Some(prefix_len))
            }
            None => {
                let address = value.parse::<IpAddr>().map_err(|error| error.to_string())?;
                (address, None)
            }
        };

        let parsed_as_mapped_ipv6 =
            matches!(address, IpAddr::V6(value) if value.to_ipv4_mapped().is_some());
        let address = normalize_ip_address(address);
        let prefix_len = match (parsed_as_mapped_ipv6, explicit_prefix_len) {
            (true, Some(prefix_len)) if prefix_len >= 96 => prefix_len - 96,
            (true, Some(prefix_len)) => {
                return Err(format!(
                    "IPv4-mapped IPv6 prefix {prefix_len} cannot be represented as IPv4"
                ));
            }
            (_, Some(prefix_len)) => prefix_len,
            (_, None) => {
                if address.is_ipv4() {
                    32
                } else {
                    128
                }
            }
        };

        let width = if address.is_ipv4() { 32 } else { 128 };
        if prefix_len > width {
            return Err(format!("prefix {prefix_len} exceeds address width {width}"));
        }

        Ok(Self {
            network: address,
            prefix_len,
        })
    }
}

/// Rollout mode for platform administration MFA.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AdminMfaEnforcement {
    #[default]
    Off,
    Audit,
    Enforce,
}

impl AdminMfaEnforcement {
    fn from_env() -> Self {
        match std::env::var("ADMIN_MFA_ENFORCEMENT")
            .unwrap_or_default()
            .trim()
        {
            "" | "off" => Self::Off,
            "audit" => Self::Audit,
            "enforce" => Self::Enforce,
            _ => panic!("ADMIN_MFA_ENFORCEMENT must be off, audit, or enforce"),
        }
    }
}

/// Application configuration loaded from environment variables.
#[derive(Clone)]
pub struct AppConfig {
    pub crash_reporting: CrashReportingConfig,
    /// Server port (default: 3001)
    pub port: u16,
    /// Work-drain deadline after SIGTERM/ctrl-c; zero preserves immediate shutdown.
    pub shutdown_drain_timeout_secs: u64,
    /// Base URL for the backend (e.g. https://auth.nyxid.dev)
    pub base_url: String,
    /// Operator-configured chrono-probe origin; unset disables monitoring integration.
    pub chrono_probe_url: Option<String>,
    /// Default-off automatic diagnostic issuance; startup snapshot, no hot-path reads.
    pub invocation_diagnostics_enabled: bool,
    pub domain_aliases: domain_aliases::DomainAliases,
    /// Frontend URL for CORS and redirects (e.g. https://nyxid.dev)
    pub frontend_url: String,
    /// Digest of the operator credential for initial administrator setup.
    pub admin_setup_secret_hash: Option<String>,
    /// Eight-character public codes; false retains the old v2 marker for rollout rollback.
    pub auth_device_eight_char_codes: bool,
    /// Opt-in request-bound read identity proofs for registered resource servers.
    pub resource_request_proof_enabled: bool,
    /// Additional CORS allowed origins (comma-separated, e.g. "http://localhost:5847,http://localhost:3000")
    pub cors_allowed_origins: Vec<String>,
    /// Additional origins trusted for browser CSRF (comma-separated).
    /// These are merged with `frontend_url` + `base_url` when checking the
    /// `Origin` / `Referer` header on cookie-authenticated state-changing
    /// requests. Keep this strictly narrower than `CORS_ALLOWED_ORIGINS`:
    /// only include origins that legitimately perform cookie-authenticated
    /// state changes. Bearer / API-key callers never need to be listed here.
    pub csrf_trusted_origins: Vec<String>,
    /// MongoDB connection string
    pub database_url: String,
    /// Maximum database connection pool size
    pub database_max_connections: u32,
    pub database_stall_restart_enabled: bool,

    /// Environment: "development", "staging", "production"
    pub environment: String,

    // JWT configuration
    /// Path to RSA private key PEM file for signing JWTs
    pub jwt_private_key_path: String,
    /// Path to RSA public key PEM file for verifying JWTs
    pub jwt_public_key_path: String,
    /// Verification-only PEMs retained during signing rotation; max 16.
    pub jwt_retained_public_key_paths: Vec<String>,
    /// JWT issuer claim
    pub jwt_issuer: String,
    /// Access token TTL in seconds (default: 900 = 15 min)
    pub jwt_access_ttl_secs: i64,
    /// Relay reply token TTL in seconds (default: 1800 = 30 min)
    pub jwt_relay_reply_ttl_secs: i64,
    /// Relay callback token TTL in seconds (default: 300 = 5 min)
    pub jwt_relay_callback_ttl_secs: i64,
    /// Relay *access* token TTL in seconds (default: 300 = 5 min).
    ///
    /// This is the `X-NyxID-User-Token` shipped to a client-controlled bot
    /// callback URL. It is a first-party bearer credential that leaves NyxID's
    /// trust boundary, so it is kept far shorter than the general access token
    /// TTL to bound the replay window if the callback surface is observed.
    pub jwt_relay_access_ttl_secs: i64,
    /// LEGACY / TOMBSTONE: TTL of the retired `assistant_forward` marker
    /// token. Live assistant capability uses a standard delegated token whose
    /// 300-second lifetime is the compile-time constant
    /// `crypto::jwt::MCP_DELEGATION_TOKEN_TTL_SECS`, so this value affects no
    /// live assistant token. See `docs/chat/01-architecture.md`.
    pub jwt_assistant_forward_ttl_secs: i64,
    /// Refresh token TTL in seconds (default: 604800 = 7 days)
    pub jwt_refresh_ttl_secs: i64,

    /// Host-configured URL for the independently published release-integrity
    /// manifest. Unset/empty disables admin verification and browser
    /// credential accept fails closed unless the owning org opts out.
    pub release_integrity_manifest_url: Option<String>,
    /// Local packaged standalone credential-accept build directory.
    pub credential_accept_dist_dir: String,

    // Social login providers
    pub google_client_id: Option<String>,
    pub google_client_secret: Option<String>,
    pub github_client_id: Option<String>,
    pub github_client_secret: Option<String>,

    // Apple Sign In
    pub apple_client_id: Option<String>,
    pub apple_team_id: Option<String>,
    pub apple_key_id: Option<String>,
    pub apple_private_key_path: Option<String>,

    // SMTP configuration
    pub smtp_host: Option<String>,
    pub smtp_port: Option<u16>,
    pub smtp_username: Option<String>,
    pub smtp_password: Option<String>,
    pub smtp_from_address: Option<String>,

    // Encryption
    /// 32-byte hex-encoded AES-256 key for local envelope encryption and
    /// legacy v0/v1 decrypt fallback.
    ///
    /// Required when `KEY_PROVIDER=local`. Optional for other providers.
    pub encryption_key: Option<String>,
    /// Optional previous encryption key for key rotation (same format as
    /// `encryption_key`).
    pub encryption_key_previous: Option<String>,
    /// Trusted rollout switch for converted contextual-field adapters. Disable
    /// only after authenticated migration readiness and old-reader/writer drain.
    /// Unconverted adapters and retained backups have separate retirement rules.
    pub allow_legacy_record_reads: bool,
    /// Explicit writer activation after every old writer/reader is drained.
    pub contextual_record_writes: bool,

    // Rate limiting
    /// Cluster-wide token refill rate in requests per second.
    pub rate_limit_per_second: u64,
    /// Cluster-wide token bucket capacity.
    pub rate_limit_burst: u32,
    /// Maximum requests per client IP in each one-second window.
    pub rate_limit_per_ip_per_second: u32,
    /// CMA coverage epoch for newly issued Sandbox creation keys.
    pub cma_creation_outcome_epoch: Option<String>,
    /// Sustained per-user request rate for platform-credentialed services.
    /// Zero disables this limiter.
    pub platform_service_rate_limit_per_second: u32,
    /// Burst capacity for platform-credentialed service requests per user.
    pub platform_service_rate_limit_burst: u32,
    /// Allowlist of reverse-proxy IPs or CIDR ranges whose forwarded
    /// client-IP headers may be trusted for rate-limit keying.
    /// Strict public paths ignore forwarded headers when the TCP peer is not
    /// in this list. The global limiter and node WebSocket attribution retain
    /// their legacy header behavior only while this list is empty.
    ///
    /// Parsed from the comma-separated `TRUSTED_PROXY_IPS` env var.
    /// Empty (the default) means no peer can produce verified attribution.
    pub trusted_proxy_ips: Vec<TrustedProxyRange>,
    /// Client IP/CIDR allowlist exempt from general per-IP and global limits only.
    /// Always resolved through the strict trusted-proxy boundary.
    pub rate_limit_exempt_ips: Vec<TrustedProxyRange>,

    /// Optional reverse-proxy-forwarded client certificate header used for
    /// RFC 8705 certificate-bound broker access tokens. Unset/empty disables
    /// mTLS binding even if a client sends `X-Client-Cert` directly.
    pub mtls_client_cert_header: Option<String>,
    /// Require DPoP or mTLS sender constraints for OAuth broker bindings.
    /// Default false keeps existing aevatar broker clients working until
    /// coordinated rollout flips the hardening gate.
    pub broker_require_sender_constraint: bool,
    /// Require the admin-managed OAuth client broker-capability flag, ignoring
    /// the legacy DCR scope trigger. Default false preserves current behavior.
    pub broker_require_admin_capability: bool,

    /// Explicit HMAC key (64 hex chars = 32 bytes) used to derive
    /// `CliPairing.code_hash`. When unset, the backend derives the
    /// key from `ENCRYPTION_KEY` (if configured) or from the JWT
    /// private key PEM — see `derive_cli_pairing_hmac_key` in
    /// `main.rs` for the full priority chain. Set explicitly only
    /// when you want to rotate the pairing HMAC independently of
    /// both `ENCRYPTION_KEY` and the JWT signing key. Threaded
    /// through `AppConfig` (rather than read via `std::env::var`
    /// at the call site) so ops can introspect the resolved value
    /// via the same path as every other env-backed setting.
    /// Restricted local file containing the independently pinned HMAC keyset.
    pub hmac_keyset_path: Option<String>,
    pub cli_pairing_hmac_key: Option<String>,

    /// Explicit HMAC key (64 hex chars = 32 bytes) used for audit-log
    /// hash chaining. When unset, the backend derives the key from
    /// `ENCRYPTION_KEY` if configured, otherwise from the JWT private key PEM.
    pub audit_chain_hmac_key: Option<String>,

    /// Explicit HMAC key (64 hex chars = 32 bytes) used for billing-ledger
    /// hash chaining. Same derivation fallback as the audit chain, with a
    /// distinct `billing-ledger` domain label.
    pub billing_ledger_hmac_key: Option<String>,
    /// One-time operator acknowledgement that pre-v2 billing writers drained.
    pub billing_exact_cutover_drained: bool,

    /// Interval for the automatic hash-chain verification sweep (audit log
    /// and billing ledger, rolling chunks). 0 disables. Default: 3600.
    pub chain_verify_interval_secs: u64,

    /// Service account token TTL in seconds (default: 3600 = 1 hour)
    pub sa_token_ttl_secs: i64,

    /// Telemetry DSN (e.g. PostHog project API key). When unset (default)
    /// telemetry is hard-off: `TelemetryClient::from_config` returns
    /// `None` and no events are captured.
    pub telemetry_dsn: Option<String>,
    /// Telemetry ingest host (defaults to the US PostHog endpoint if unset).
    pub telemetry_host: Option<String>,
    /// When true AND `telemetry_dsn` is empty, fall back to the
    /// compiled-in public share-back DSN. Self-hoster opt-in knob.
    pub share_analytics: bool,

    /// Optional cookie domain for cross-subdomain auth (e.g. ".chrono-ai.fun").
    /// When set, cookies include `Domain=<value>` so they are shared across
    /// subdomains. Leave unset for single-domain / localhost development.
    pub cookie_domain: Option<String>,
    pub browser_sso: browser_sso::BrowserSso,

    /// Telegram Bot API token for sending approval notifications.
    pub telegram_bot_token: Option<String>,

    /// Secret token for verifying Telegram webhook callbacks.
    pub telegram_webhook_secret: Option<String>,

    /// Public URL where Telegram sends webhook callbacks.
    pub telegram_webhook_url: Option<String>,

    /// Telegram bot username (without @) for link instructions.
    pub telegram_bot_username: Option<String>,

    /// OpenAI plugin-portal domain verification token served verbatim at
    /// `/.well-known/openai-apps-challenge`. Unset = route returns 404.
    pub openai_apps_challenge_token: Option<String>,

    /// Interval in seconds between approval expiry sweeps (default: 5).
    pub approval_expiry_interval_secs: u64,

    /// Interval in seconds between abandoned app connect-link expiry sweeps
    /// (default: 60). Set to 0 to disable the sweep.
    pub connect_link_expiry_sweep_interval_secs: u64,

    /// Interval in seconds between expired Agent Key login cleanup sweeps,
    /// revoking undelivered credentials (default: 60). Set to 0 to disable
    /// the background sweep; poll and preview still clean up expired exchanges.
    pub agent_key_login_sweep_interval_secs: u64,

    /// Interval in seconds between proactive OAuth token-refresh sweeps
    /// (default: 600 = 10 min). Set to 0 to disable the sweep entirely
    /// (lazy proxy-time refresh still applies). The sweep refreshes
    /// multi-connection OAuth access tokens that expire within
    /// `oauth_refresh_sweep_window_secs` so a token stays warm even for
    /// services that aren't proxied frequently.
    pub oauth_refresh_sweep_interval_secs: u64,

    /// How far ahead (seconds) the proactive refresh sweep looks for
    /// expiring OAuth access tokens (default: 900 = 15 min). Must be
    /// larger than the proxy-time 5-min buffer so the sweep wins the
    /// race for idle services.
    pub oauth_refresh_sweep_window_secs: i64,

    /// Notify users when an OAuth connection changes from healthy to dead.
    /// Audit events remain enabled regardless of this setting. Default: true.
    pub connection_expiry_notifications: bool,

    // -- FCM (Firebase Cloud Messaging) --
    /// Path to FCM service account JSON file.
    pub fcm_service_account_path: Option<String>,

    /// FCM project ID (extracted from service account JSON at startup).
    pub fcm_project_id: Option<String>,

    // -- APNs (Apple Push Notification service) --
    /// Path to APNs .p8 private key file.
    pub apns_key_path: Option<String>,

    /// APNs Key ID (from Apple Developer portal).
    pub apns_key_id: Option<String>,

    /// APNs Team ID (from Apple Developer portal).
    pub apns_team_id: Option<String>,

    /// APNs topic (bundle ID of the iOS app, e.g. "dev.nyxid.app").
    pub apns_topic: Option<String>,

    /// Public Android Digital Asset Links identity (optional).
    pub android_app_package: Option<String>,
    pub android_app_sha256_cert_fingerprints: Vec<String>,
    /// Additional lowercase URL schemes accepted for mobile OAuth returns.
    /// `nyxid` is always accepted implicitly.
    pub mobile_app_return_schemes: Vec<String>,
    pub mobile_social_redirect_uris: Vec<String>,

    /// Use APNs sandbox instead of production.
    /// Default: true in development, false otherwise.
    pub apns_sandbox: bool,

    /// Key provider type for envelope encryption KEK operations.
    /// Supported: "local", "aws-kms" (feature aws-kms), "gcp-kms" (feature gcp-kms).
    pub key_provider: String,

    // AWS KMS (Phase 4)
    /// AWS KMS key ARN for DEK wrapping. Required when KEY_PROVIDER=aws-kms.
    pub aws_kms_key_arn: Option<String>,
    /// Optional previous AWS KMS key ARN for multi-key migration.
    pub aws_kms_key_arn_previous: Option<String>,

    // GCP KMS (Phase 4)
    /// GCP Cloud KMS key resource name. Required when KEY_PROVIDER=gcp-kms.
    pub gcp_kms_key_name: Option<String>,
    /// Optional previous GCP KMS key name for multi-key migration.
    pub gcp_kms_key_name_previous: Option<String>,

    // Node Proxy
    /// Stable pod/host identity. The process generation is created at startup.
    pub instance_name: String,
    /// Enroll new assistant automation runs only after fleet readiness.
    pub automation_continuation_v2_enabled: bool,
    pub security_rollout: crate::services::security_readiness_service::RolloutConfig,
    pub admin_mfa_enforcement: AdminMfaEnforcement,
    pub auth_verification_legacy_cutoff_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Dedicated private listener for inter-replica traffic.
    pub internal_bind_addr: String,
    /// Dedicated private Prometheus listener; never served by the business router.
    pub metrics_bind_addr: Option<String>,
    /// Peer-reachable base URL for this exact replica.
    pub internal_advertise_url: String,
    /// Optional 32-byte hex override for the internal request HMAC key.
    pub internal_dispatch_hmac_key: Option<String>,
    pub internal_auth_max_skew_secs: u64,
    pub internal_nonce_ttl_secs: u64,
    pub internal_duplex_handshake_timeout_secs: u64,
    pub node_owner_lease_ttl_secs: u64,
    pub node_owner_lease_renew_secs: u64,
    pub cluster_lease_ttl_secs: u64,
    pub cluster_lease_renew_secs: u64,
    pub cluster_slot_ttl_secs: u64,
    pub cluster_slot_renew_secs: u64,
    pub mcp_notification_poll_interval_ms: u64,
    pub mcp_notification_ttl_secs: u64,
    /// Heartbeat ping interval in seconds (default: 30)
    pub node_heartbeat_interval_secs: u64,
    /// Mark node offline after this many seconds without heartbeat (default: 90)
    pub node_heartbeat_timeout_secs: u64,
    /// Timeout for proxy requests routed through nodes (default: 30)
    pub node_proxy_timeout_secs: u64,
    /// Registration token validity in seconds (default: 3600 = 1 hour)
    pub node_registration_token_ttl_secs: i64,
    /// Pending node credential metadata TTL in seconds (default: 86400 = 24 hours)
    pub node_pending_credential_ttl_secs: i64,
    /// Maximum nodes per user (default: 10)
    pub node_max_per_user: u32,
    /// Maximum concurrent node WebSocket connections per replica (default: 100)
    pub node_max_ws_connections: usize,
    /// Maximum duration for streaming proxy responses in seconds (default: 300)
    pub node_max_stream_duration_secs: u64,
    /// Enable HMAC request signing for node proxy requests (default: true)
    pub node_hmac_signing_enabled: bool,

    // Proxy streaming
    /// Maximum request body size for proxy routes in bytes (default: 100 MB)
    pub proxy_max_body_size: usize,
    /// Only acknowledges drain of older, unreleased archive draft writers.
    /// An empty/new ledger requires no acknowledgement.
    pub zoho_lark_transfer_prerelease_drained: bool,
    /// Maximum request body size for LLM gateway routes in bytes (default: 10 MiB)
    pub llm_max_body_size: usize,
    /// Idle timeout for proxy streaming responses in seconds (default: 60).
    /// Stream is terminated if no data chunk arrives within this duration.
    pub proxy_stream_idle_timeout_secs: u64,
    /// Maximum concurrent SSH operations per user across the cluster (default: 4)
    pub ssh_max_sessions_per_user: usize,
    /// Timeout for connecting to a downstream SSH target in seconds (default: 10)
    pub ssh_connect_timeout_secs: u64,
    /// Maximum duration for an SSH tunnel session in seconds (default: 3600)
    pub ssh_max_tunnel_duration_secs: u64,
    /// Maximum concurrent WebSocket passthrough connections (default: 200)
    pub ws_passthrough_max_connections: usize,
    /// Maximum request body size for anonymous public proxy/MCP routes.
    pub public_proxy_max_body_size: usize,
    /// Per-IP anonymous public proxy request cap per minute.
    pub public_proxy_rate_limit_per_minute: u32,
    /// Per-IP anonymous public MCP request cap per minute.
    pub public_mcp_rate_limit_per_minute: u32,

    // Channel Bot Relay
    /// Timeout in seconds for delivering inbound messages to agent callback URLs (default: 30)
    pub channel_relay_callback_timeout_secs: u32,
    /// Maximum number of channel bots a single user can register (default: 5)
    pub channel_poll_interval_secs: u64,
    pub channel_relay_max_bots_per_user: u32,
    /// TTL in days for channel messages before automatic expiry (default: 30)
    pub channel_relay_message_ttl_days: u32,
    pub channel_media_max_bytes: u64,
    /// Per-message edit rate limit for channel relay replies (default: 10/s).
    pub channel_relay_edit_rate_limit_per_second: u32,
    /// Burst capacity for per-message edit rate limiting (default: 20).
    pub channel_relay_edit_rate_limit_burst: u32,

    /// Per-conversation unsolicited message rate (default: 1/s).
    pub channel_relay_initiate_rate_limit_per_second: u32,
    /// Unsolicited message burst capacity (default: 5).
    pub channel_relay_initiate_rate_limit_burst: u32,

    // HTTP Event Gateway (NyxID#221 / ADR-013)
    /// Per-channel event rate limit (events per second, default 100).
    pub channel_event_rate_limit_per_second: u32,
    /// Per-channel event rate limit burst capacity (default 200).
    pub channel_event_rate_limit_burst: u32,
    /// Event dedup TTL in seconds (default 300 = 5 minutes).
    pub channel_event_dedup_ttl_secs: u64,
    /// Per-trigger ingress rate limit (events per second, default 10).
    pub trigger_rate_limit_per_second: u32,
    /// Per-trigger ingress burst capacity (default 20).
    pub trigger_rate_limit_burst: u32,
    /// Maximum trigger ingress body size in bytes (default 256 KiB).
    pub trigger_payload_max_bytes: usize,
    /// Hours to retain encrypted webhook-target trigger envelopes (default 72).
    /// Zero keeps bounded metadata but does not persist replayable payloads.
    pub trigger_delivery_retention_hours: u64,

    // Oracle relay (browser worker pools)
    /// Days to retain terminal oracle tasks (prompt + response bodies)
    /// before MongoDB TTL expiry (default: 30).
    pub oracle_task_retention_days: u32,

    /// Response-cache TTL (seconds) for the `aws_sigv4` proxy auth
    /// method. AWS Cost Explorer charges $0.01 per paginated request,
    /// so identical proxy requests in a short window get served from
    /// cache. **Defaults to 0 (disabled).** Operators should review
    /// the cache scoping (per-credential + per-operation-header keying
    /// via `CloudResponseCache::key`) and the bounds below before
    /// enabling. See NyxID#716 + Codex review REC 11.
    pub cloud_response_cache_ttl_secs: u64,
    /// Maximum bytes for a single cacheable response. Larger responses
    /// are forwarded uncached. Default 1 MiB. Override via
    /// `CLOUD_RESPONSE_CACHE_MAX_ENTRY_BYTES`.
    pub cloud_response_cache_max_entry_bytes: usize,
    /// Maximum number of cached entries. LRU-ish eviction by
    /// insertion timestamp when full. Override via
    /// `CLOUD_RESPONSE_CACHE_MAX_ENTRIES`.
    pub cloud_response_cache_max_entries: usize,

    // Billing P1 meter / later Lago configuration
    /// Master billing switch. P1 uses this only as passive configuration;
    /// later phases wire the charging gate behind it.
    pub billing_enabled: bool,
    pub(crate) sandbox_usage: crate::services::billing::sandbox_usage::Config,
    pub billing_stripe_purchases: Option<crate::services::billing::stripe::StripeSettings>,
    pub billing_stripe_checkout_buyer_details: bool,
    pub billing_country_tax: crate::services::billing::country_tax::CountryTaxPolicy,
    /// Enable allocation policy authoring only after every billing writer is upgraded.
    pub billing_allocations_enabled: bool,
    /// Lago API URL for later phases. Empty means no Lago sink configured.
    pub lago_api_url: Option<String>,
    pub lago_wallet_transfer_v1: bool,
    /// Lago API key for later phases. Redacted from Debug.
    pub lago_api_key: Option<String>,
    /// Default Lago plan code used when provisioning an owner subscription.
    pub lago_plan_code: String,
    /// Lago payment provider connection code linked to newly created
    /// customers so top-up checkout URLs can be generated. Unset skips the
    /// billing_configuration block on customer creation.
    pub lago_payment_provider_code: Option<String>,
    /// Lago webhook secret for later phases. Redacted from Debug.
    pub lago_webhook_secret: Option<String>,
    pub billing_fx_max_age_days: u32,
    pub billing_sg_gst_tax_codes: Vec<String>,
    pub billing_sg_entity_codes: Vec<String>,
    pub lago_file_origin_allowlist: Vec<String>,
    pub billing_reconcile_interval_secs: u64,
    pub billing_rate_cache_ttl_secs: u64,
    pub billing_reservation_abandon_secs: u64,
    pub billing_default_overdraft_cap_credits: i64,
    pub billing_fail_closed: bool,
    /// Enables the dormant catalog resale layer. Default false keeps NyxID
    /// platform-only even if legacy catalog records carry resale metadata.
    pub billing_resale_enabled: bool,

    /// When `true`, email/password auth UI is shown on `/login` and
    /// `/register`, and `POST /api/v1/auth/register` accepts new accounts.
    /// Defaults to `false` — the self-host quickstart in `README.md` is the
    /// only path that opts in by writing `EMAIL_AUTH_ENABLED=true` to
    /// `.env.dev`. Production, stock local `cargo run`, and any other
    /// environment without the flag get SSO-only signup. The login endpoint
    /// is NOT gated — existing users can still authenticate via direct API
    /// call even when the UI is hidden.
    pub email_auth_enabled: bool,

    // Dev convenience
    /// When `true`, newly registered users are marked as email-verified
    /// immediately. Only intended for local development — defaults to `false`.
    pub auto_verify_email: bool,
}

impl std::fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppConfig")
            .field("port", &self.port)
            .field("base_url", &self.base_url)
            .field("frontend_url", &self.frontend_url)
            .field("database_url", &self.database_url)
            .field("database_max_connections", &self.database_max_connections)
            .field("environment", &self.environment)
            .field("jwt_private_key_path", &self.jwt_private_key_path)
            .field("jwt_public_key_path", &self.jwt_public_key_path)
            .field("jwt_issuer", &self.jwt_issuer)
            .field("domain_aliases", &self.domain_aliases)
            .field("jwt_access_ttl_secs", &self.jwt_access_ttl_secs)
            .field("jwt_relay_reply_ttl_secs", &self.jwt_relay_reply_ttl_secs)
            .field(
                "jwt_relay_callback_ttl_secs",
                &self.jwt_relay_callback_ttl_secs,
            )
            .field("jwt_relay_access_ttl_secs", &self.jwt_relay_access_ttl_secs)
            .field(
                "jwt_assistant_forward_ttl_secs",
                &self.jwt_assistant_forward_ttl_secs,
            )
            .field("jwt_refresh_ttl_secs", &self.jwt_refresh_ttl_secs)
            .field(
                "release_integrity_manifest_url",
                &self.release_integrity_manifest_url,
            )
            .field(
                "credential_accept_dist_dir",
                &self.credential_accept_dist_dir,
            )
            .field("google_client_id", &self.google_client_id)
            .field("google_client_secret", &"[REDACTED]")
            .field("github_client_id", &self.github_client_id)
            .field("github_client_secret", &"[REDACTED]")
            .field("apple_client_id", &self.apple_client_id)
            .field("apple_team_id", &self.apple_team_id)
            .field("apple_key_id", &self.apple_key_id)
            .field("apple_private_key_path", &self.apple_private_key_path)
            .field("smtp_host", &self.smtp_host)
            .field("smtp_port", &self.smtp_port)
            .field("smtp_username", &self.smtp_username)
            .field("smtp_password", &"[REDACTED]")
            .field("smtp_from_address", &self.smtp_from_address)
            .field(
                "encryption_key",
                if self.encryption_key.is_some() {
                    &"Some([REDACTED])"
                } else {
                    &"None"
                },
            )
            .field(
                "encryption_key_previous",
                if self.encryption_key_previous.is_some() {
                    &"Some([REDACTED])"
                } else {
                    &"None"
                },
            )
            .field("rate_limit_per_second", &self.rate_limit_per_second)
            .field("rate_limit_burst", &self.rate_limit_burst)
            .field(
                "rate_limit_per_ip_per_second",
                &self.rate_limit_per_ip_per_second,
            )
            .field(
                "platform_service_rate_limit_per_second",
                &self.platform_service_rate_limit_per_second,
            )
            .field(
                "platform_service_rate_limit_burst",
                &self.platform_service_rate_limit_burst,
            )
            .field("trusted_proxy_ips", &self.trusted_proxy_ips)
            .field("rate_limit_exempt_ips", &self.rate_limit_exempt_ips)
            .field("mtls_client_cert_header", &self.mtls_client_cert_header)
            .field(
                "broker_require_sender_constraint",
                &self.broker_require_sender_constraint,
            )
            .field(
                "broker_require_admin_capability",
                &self.broker_require_admin_capability,
            )
            .field(
                "cli_pairing_hmac_key",
                if self.cli_pairing_hmac_key.is_some() {
                    &"Some([REDACTED])"
                } else {
                    &"None"
                },
            )
            .field(
                "audit_chain_hmac_key",
                if self.audit_chain_hmac_key.is_some() {
                    &"Some([REDACTED])"
                } else {
                    &"None"
                },
            )
            .field(
                "billing_ledger_hmac_key",
                if self.billing_ledger_hmac_key.is_some() {
                    &"Some([REDACTED])"
                } else {
                    &"None"
                },
            )
            .field("sa_token_ttl_secs", &self.sa_token_ttl_secs)
            .field("cookie_domain", &self.cookie_domain)
            .field("telegram_bot_token", &"[REDACTED]")
            .field("telegram_webhook_secret", &"[REDACTED]")
            .field("telegram_webhook_url", &self.telegram_webhook_url)
            .field("telegram_bot_username", &self.telegram_bot_username)
            .field(
                "openai_apps_challenge_token",
                &self.openai_apps_challenge_token,
            )
            .field(
                "approval_expiry_interval_secs",
                &self.approval_expiry_interval_secs,
            )
            .field(
                "connect_link_expiry_sweep_interval_secs",
                &self.connect_link_expiry_sweep_interval_secs,
            )
            .field(
                "oauth_refresh_sweep_interval_secs",
                &self.oauth_refresh_sweep_interval_secs,
            )
            .field(
                "oauth_refresh_sweep_window_secs",
                &self.oauth_refresh_sweep_window_secs,
            )
            .field(
                "connection_expiry_notifications",
                &self.connection_expiry_notifications,
            )
            .field("fcm_service_account_path", &self.fcm_service_account_path)
            .field("fcm_project_id", &self.fcm_project_id)
            .field("apns_key_path", &self.apns_key_path)
            .field("apns_key_id", &self.apns_key_id)
            .field("apns_team_id", &self.apns_team_id)
            .field("apns_topic", &self.apns_topic)
            .field("apns_sandbox", &self.apns_sandbox)
            .field("key_provider", &self.key_provider)
            .field(
                "aws_kms_key_arn",
                if self.aws_kms_key_arn.is_some() {
                    &"Some([REDACTED])"
                } else {
                    &"None"
                },
            )
            .field(
                "aws_kms_key_arn_previous",
                if self.aws_kms_key_arn_previous.is_some() {
                    &"Some([REDACTED])"
                } else {
                    &"None"
                },
            )
            .field(
                "gcp_kms_key_name",
                if self.gcp_kms_key_name.is_some() {
                    &"Some([REDACTED])"
                } else {
                    &"None"
                },
            )
            .field(
                "gcp_kms_key_name_previous",
                if self.gcp_kms_key_name_previous.is_some() {
                    &"Some([REDACTED])"
                } else {
                    &"None"
                },
            )
            .field("instance_name", &self.instance_name)
            .field("internal_bind_addr", &self.internal_bind_addr)
            .field("metrics_bind_addr", &self.metrics_bind_addr)
            .field("internal_advertise_url", &"[REDACTED]")
            .field(
                "internal_dispatch_hmac_key",
                if self.internal_dispatch_hmac_key.is_some() {
                    &"Some([REDACTED])"
                } else {
                    &"None"
                },
            )
            .field(
                "internal_auth_max_skew_secs",
                &self.internal_auth_max_skew_secs,
            )
            .field("internal_nonce_ttl_secs", &self.internal_nonce_ttl_secs)
            .field(
                "internal_duplex_handshake_timeout_secs",
                &self.internal_duplex_handshake_timeout_secs,
            )
            .field("node_owner_lease_ttl_secs", &self.node_owner_lease_ttl_secs)
            .field(
                "node_owner_lease_renew_secs",
                &self.node_owner_lease_renew_secs,
            )
            .field("cluster_lease_ttl_secs", &self.cluster_lease_ttl_secs)
            .field("cluster_lease_renew_secs", &self.cluster_lease_renew_secs)
            .field("cluster_slot_ttl_secs", &self.cluster_slot_ttl_secs)
            .field("cluster_slot_renew_secs", &self.cluster_slot_renew_secs)
            .field(
                "mcp_notification_poll_interval_ms",
                &self.mcp_notification_poll_interval_ms,
            )
            .field("mcp_notification_ttl_secs", &self.mcp_notification_ttl_secs)
            .field(
                "node_heartbeat_interval_secs",
                &self.node_heartbeat_interval_secs,
            )
            .field(
                "node_heartbeat_timeout_secs",
                &self.node_heartbeat_timeout_secs,
            )
            .field("node_proxy_timeout_secs", &self.node_proxy_timeout_secs)
            .field(
                "node_registration_token_ttl_secs",
                &self.node_registration_token_ttl_secs,
            )
            .field(
                "node_pending_credential_ttl_secs",
                &self.node_pending_credential_ttl_secs,
            )
            .field("node_max_per_user", &self.node_max_per_user)
            .field("node_max_ws_connections", &self.node_max_ws_connections)
            .field(
                "node_max_stream_duration_secs",
                &self.node_max_stream_duration_secs,
            )
            .field("node_hmac_signing_enabled", &self.node_hmac_signing_enabled)
            .field("proxy_max_body_size", &self.proxy_max_body_size)
            .field("llm_max_body_size", &self.llm_max_body_size)
            .field(
                "proxy_stream_idle_timeout_secs",
                &self.proxy_stream_idle_timeout_secs,
            )
            .field("ssh_max_sessions_per_user", &self.ssh_max_sessions_per_user)
            .field("ssh_connect_timeout_secs", &self.ssh_connect_timeout_secs)
            .field(
                "ssh_max_tunnel_duration_secs",
                &self.ssh_max_tunnel_duration_secs,
            )
            .field(
                "ws_passthrough_max_connections",
                &self.ws_passthrough_max_connections,
            )
            .field(
                "public_proxy_max_body_size",
                &self.public_proxy_max_body_size,
            )
            .field(
                "public_proxy_rate_limit_per_minute",
                &self.public_proxy_rate_limit_per_minute,
            )
            .field(
                "public_mcp_rate_limit_per_minute",
                &self.public_mcp_rate_limit_per_minute,
            )
            .field(
                "channel_relay_callback_timeout_secs",
                &self.channel_relay_callback_timeout_secs,
            )
            .field(
                "channel_relay_max_bots_per_user",
                &self.channel_relay_max_bots_per_user,
            )
            .field("channel_media_max_bytes", &self.channel_media_max_bytes)
            .field(
                "channel_relay_message_ttl_days",
                &self.channel_relay_message_ttl_days,
            )
            .field(
                "channel_relay_edit_rate_limit_per_second",
                &self.channel_relay_edit_rate_limit_per_second,
            )
            .field(
                "channel_relay_edit_rate_limit_burst",
                &self.channel_relay_edit_rate_limit_burst,
            )
            .field(
                "channel_relay_initiate_rate_limit_per_second",
                &self.channel_relay_initiate_rate_limit_per_second,
            )
            .field(
                "channel_relay_initiate_rate_limit_burst",
                &self.channel_relay_initiate_rate_limit_burst,
            )
            .field(
                "channel_event_rate_limit_per_second",
                &self.channel_event_rate_limit_per_second,
            )
            .field(
                "channel_event_rate_limit_burst",
                &self.channel_event_rate_limit_burst,
            )
            .field(
                "channel_event_dedup_ttl_secs",
                &self.channel_event_dedup_ttl_secs,
            )
            .field(
                "trigger_rate_limit_per_second",
                &self.trigger_rate_limit_per_second,
            )
            .field("trigger_rate_limit_burst", &self.trigger_rate_limit_burst)
            .field(
                "trigger_delivery_retention_hours",
                &self.trigger_delivery_retention_hours,
            )
            .field("trigger_payload_max_bytes", &self.trigger_payload_max_bytes)
            .field(
                "oracle_task_retention_days",
                &self.oracle_task_retention_days,
            )
            .field("billing_enabled", &self.billing_enabled)
            .field("lago_api_url", &self.lago_api_url)
            .field(
                "lago_api_key",
                if self.lago_api_key.is_some() {
                    &"Some([REDACTED])"
                } else {
                    &"None"
                },
            )
            .field("lago_plan_code", &self.lago_plan_code)
            .field(
                "lago_payment_provider_code",
                &self.lago_payment_provider_code,
            )
            .field(
                "lago_webhook_secret",
                if self.lago_webhook_secret.is_some() {
                    &"Some([REDACTED])"
                } else {
                    &"None"
                },
            )
            .field(
                "billing_reconcile_interval_secs",
                &self.billing_reconcile_interval_secs,
            )
            .field(
                "billing_rate_cache_ttl_secs",
                &self.billing_rate_cache_ttl_secs,
            )
            .field(
                "billing_reservation_abandon_secs",
                &self.billing_reservation_abandon_secs,
            )
            .field(
                "billing_default_overdraft_cap_credits",
                &self.billing_default_overdraft_cap_credits,
            )
            .field("billing_fail_closed", &self.billing_fail_closed)
            .field("billing_resale_enabled", &self.billing_resale_enabled)
            .finish()
    }
}

/// Parse a boolean env var with a default value.
fn parse_bool_env(name: &str, default: bool) -> bool {
    match env::var(name)
        .ok()
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => default,
        Some(v) => matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on"),
    }
}

fn rate_limit_capacities(burst: Option<&str>, per_ip: Option<&str>) -> (u32, u32) {
    let burst = burst.and_then(|v| v.parse().ok()).unwrap_or(30);
    let per_ip = per_ip
        .and_then(|v| v.parse().ok())
        .filter(|&limit| limit > 0)
        .unwrap_or(burst);
    (burst, per_ip)
}

/// Parse the comma-separated `TRUSTED_PROXY_IPS` env var into a Vec of
/// IP addresses. Entries that fail to parse are dropped with a warning
/// so a typo can't silently extend trust to unparsed input; startup
/// still succeeds because direct-exposure deployments are the common
/// case and don't need this set.
fn parse_trusted_proxy_ips(raw: Option<String>) -> Vec<TrustedProxyRange> {
    parse_ip_ranges("TRUSTED_PROXY_IPS", raw)
}

fn parse_ip_ranges(setting: &str, raw: Option<String>) -> Vec<TrustedProxyRange> {
    let Some(raw) = raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let mut ips = Vec::new();
    for entry in raw.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
        match entry.parse::<TrustedProxyRange>() {
            Ok(ip) => ips.push(ip),
            Err(err) => tracing::warn!(
                setting,
                entry = %entry,
                error = %err,
                "IP allowlist entry is not a valid IP address or CIDR range; dropping",
            ),
        }
    }
    ips
}

pub(crate) const DEFAULT_SHUTDOWN_DRAIN_TIMEOUT_SECS: u64 = 25;

fn shutdown_drain_timeout(value: Option<&str>) -> u64 {
    value
        .and_then(|value| value.parse().ok())
        .unwrap_or(DEFAULT_SHUTDOWN_DRAIN_TIMEOUT_SECS)
}

fn parse_android_package(raw: Option<&str>) -> Result<Option<String>, &'static str> {
    let Some(value) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if value.split('.').count() < 2
        || !value.split('.').all(|part| {
            part.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
    {
        return Err("expected an Android application package");
    }
    Ok(Some(value.into()))
}

fn parse_android_fingerprints(raw: Option<&str>) -> Result<Vec<String>, &'static str> {
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Ok(Vec::new());
    };
    let mut result = Vec::new();
    for value in raw
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let bytes: Vec<_> = value.split(':').collect();
        if bytes.len() != 32
            || !bytes
                .iter()
                .all(|byte| byte.len() == 2 && byte.bytes().all(|c| c.is_ascii_hexdigit()))
        {
            return Err("expected comma-separated 32-byte colon-delimited SHA-256 fingerprints");
        }
        let normalized = value.to_ascii_uppercase();
        if !result.contains(&normalized) {
            result.push(normalized);
        }
    }
    Ok(result)
}

fn parse_mobile_social_redirect_uris(raw: Option<&str>) -> Result<Vec<String>, &'static str> {
    let mut uris = Vec::new();
    for uri in raw
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let invalid = "expected an exact mobile social callback URI";
        let url = url::Url::parse(uri).map_err(|_| invalid)?;
        if uri.len() > 512
            || url.as_str() != uri
            || url.host_str().is_none()
            || uri.contains('@')
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(invalid);
        }
        if url.scheme() == "exp" {
            if url.path() != "/--/auth/social/callback" {
                return Err(invalid);
            }
        } else {
            parse_mobile_app_return_schemes(Some(url.scheme()))?;
            if uri != format!("{}://auth/social/callback", url.scheme()) {
                return Err(invalid);
            }
        }
        uris.push(uri.to_owned());
    }
    Ok(uris)
}

fn parse_mobile_app_return_schemes(raw: Option<&str>) -> Result<Vec<String>, &'static str> {
    const RESERVED: &[&str] = &[
        "http",
        "https",
        "ws",
        "wss",
        "ftp",
        "file",
        "data",
        "javascript",
        "vbscript",
        "blob",
        "about",
        "intent",
        "content",
        "exp",
        "exps",
        "mailto",
        "tel",
        "sms",
    ];
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let mut schemes = Vec::new();
    for value in raw
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let value = value.to_ascii_lowercase();
        if value.len() > 32
            || !value.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            || !value.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"+.-".contains(&byte)
            })
            || RESERVED.contains(&value.as_str())
        {
            return Err("expected non-web mobile URL schemes");
        }
        if !schemes.iter().any(|existing| existing == &value) {
            schemes.push(value);
        }
    }
    Ok(schemes)
}

/// Credential lifetimes are validated before issuing any tokens. Stateful
/// refresh retains its configured window; stateless issuers have a 24-hour cap.
fn token_lifetime(name: &str, value: Option<&str>, default: i64, stateless: bool) -> i64 {
    let ttl = value
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
        .map_or(default, |raw| {
            raw.parse::<i64>()
                .unwrap_or_else(|_| panic!("{name} must be an integer number of seconds"))
        });
    assert!(ttl > 0, "{name} must be positive");
    assert!(
        !stateless || ttl <= 86_400,
        "{name} must be at most 86400 seconds"
    );
    let duration = chrono::Duration::try_seconds(ttl)
        .unwrap_or_else(|| panic!("{name} exceeds the supported lifetime"));
    assert!(
        chrono::Utc::now().checked_add_signed(duration).is_some(),
        "{name} exceeds the supported lifetime"
    );
    ttl
}

impl AppConfig {
    /// Load configuration from environment variables.
    /// Panics on missing required variables to fail fast at startup.
    pub fn from_env() -> Self {
        let environment = env::var("ENVIRONMENT").unwrap_or_else(|_| "development".to_string());
        let billing_stripe_purchases = crate::services::billing::stripe::StripeSettings::from_env();
        let is_dev = environment == "development" || environment == "dev";
        let (rate_limit_burst, rate_limit_per_ip_per_second) = rate_limit_capacities(
            env::var("RATE_LIMIT_BURST").ok().as_deref(),
            env::var("RATE_LIMIT_PER_IP_PER_SECOND").ok().as_deref(),
        );

        let base_url = env::var("BASE_URL").unwrap_or_else(|_| "http://localhost:3001".to_string());
        let internal_bind_addr = env::var("INTERNAL_BIND_ADDR")
            .unwrap_or_else(|_| DEFAULT_INTERNAL_BIND_ADDR.to_string());
        let explicit_internal_advertise_url = env::var("INTERNAL_ADVERTISE_URL").ok();
        let pod_ip = env::var("POD_IP").ok();
        let hostname = env::var("HOSTNAME").ok();
        let internal_advertise_url = resolve_internal_advertise_url(
            explicit_internal_advertise_url.as_deref(),
            pod_ip.as_deref(),
            &internal_bind_addr,
            hostname.as_deref(),
            detect_internal_advertise_ip,
        );
        let (allow_legacy_record_reads, contextual_record_writes) = contextual_record_mode(
            env::var("ALLOW_LEGACY_RECORD_READS").ok().as_deref(),
            env::var("CONTEXTUAL_RECORD_WRITES").ok().as_deref(),
            env::var("CONTEXTUAL_RECORD_WRITERS_DRAINED")
                .ok()
                .as_deref(),
        )
        .unwrap_or_else(|message| panic!("{message}"));

        Self {
            crash_reporting: CrashReportingConfig::load(|key| env::var(key))
                .unwrap_or_else(|message| panic!("{message}")),
            resource_request_proof_enabled: parse_bool_env("NYXID_RESOURCE_REQUEST_PROOF_ENABLED", false),
            admin_setup_secret_hash: env::var("NYXID_ADMIN_SETUP_SECRET").ok()
                .map(zeroize::Zeroizing::new)
                .filter(|secret| !secret.trim().is_empty())
                .map(|secret| crate::crypto::token::hash_token(&secret)),
            auth_device_eight_char_codes: env::var("AUTH_DEVICE_EIGHT_CHAR_CODES")
                .map(|v| v.parse::<bool>().expect("AUTH_DEVICE_EIGHT_CHAR_CODES must be true or false"))
                .unwrap_or(true),
            shutdown_drain_timeout_secs: shutdown_drain_timeout(
                env::var("SHUTDOWN_DRAIN_TIMEOUT_SECS").ok().as_deref(),
            ),
            port: env::var("PORT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(3001),
            frontend_url: env::var("FRONTEND_URL")
                .unwrap_or_else(|_| "http://localhost:3000".to_string())
                .trim_end_matches('/')
                .to_owned(),
            cors_allowed_origins: env::var("CORS_ALLOWED_ORIGINS")
                .unwrap_or_default()
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            csrf_trusted_origins: env::var("CSRF_TRUSTED_ORIGINS")
                .unwrap_or_default()
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            database_url: env::var("DATABASE_URL").expect("DATABASE_URL must be set"),
            database_stall_restart_enabled: parse_bool_env("DATABASE_STALL_RESTART_ENABLED", true),
            database_max_connections: env::var("DATABASE_MAX_CONNECTIONS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(10),

            environment,

            jwt_private_key_path: env::var("JWT_PRIVATE_KEY_PATH")
                .unwrap_or_else(|_| "keys/private.pem".to_string()),
            jwt_public_key_path: env::var("JWT_PUBLIC_KEY_PATH")
                .unwrap_or_else(|_| "keys/public.pem".to_string()),
            jwt_retained_public_key_paths: env::var("JWT_RETAINED_PUBLIC_KEY_PATHS")
                .unwrap_or_default().split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect(),
            jwt_issuer: env::var("JWT_ISSUER").unwrap_or_else(|_| base_url.clone()),

            domain_aliases: domain_aliases::DomainAliases::from_env(&base_url),
            base_url,
            chrono_probe_url: env::var("CHRONO_PROBE_URL").ok().map(|value| value.trim().to_owned()).filter(|value| !value.is_empty()),
            invocation_diagnostics_enabled: parse_bool_env("INVOCATION_DIAGNOSTICS_ENABLED", false),
            jwt_access_ttl_secs: token_lifetime("JWT_ACCESS_TTL_SECS", env::var("JWT_ACCESS_TTL_SECS").ok().as_deref(), 900, true),
            jwt_relay_reply_ttl_secs: token_lifetime("JWT_RELAY_REPLY_TTL_SECS", env::var("JWT_RELAY_REPLY_TTL_SECS").ok().as_deref(), 1800, true),
            jwt_relay_callback_ttl_secs: token_lifetime("JWT_RELAY_CALLBACK_TTL_SECS", env::var("JWT_RELAY_CALLBACK_TTL_SECS").ok().as_deref(), 300, true),
            jwt_relay_access_ttl_secs: token_lifetime("JWT_RELAY_ACCESS_TTL_SECS", env::var("JWT_RELAY_ACCESS_TTL_SECS").ok().as_deref(), 300, true),
            jwt_assistant_forward_ttl_secs: token_lifetime("JWT_ASSISTANT_FORWARD_TTL_SECS", env::var("JWT_ASSISTANT_FORWARD_TTL_SECS").ok().as_deref(), 300, true),
            jwt_refresh_ttl_secs: token_lifetime("JWT_REFRESH_TTL_SECS", env::var("JWT_REFRESH_TTL_SECS").ok().as_deref(), 604800, false),
            release_integrity_manifest_url: env::var("RELEASE_INTEGRITY_MANIFEST_URL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            credential_accept_dist_dir: env::var("CREDENTIAL_ACCEPT_DIST_DIR")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "frontend/dist/credential-accept".to_string()),

            google_client_id: env::var("GOOGLE_CLIENT_ID").ok(),
            google_client_secret: env::var("GOOGLE_CLIENT_SECRET").ok(),
            github_client_id: env::var("GITHUB_CLIENT_ID").ok(),
            github_client_secret: env::var("GITHUB_CLIENT_SECRET").ok(),

            apple_client_id: env::var("APPLE_CLIENT_ID").ok().filter(|s| !s.is_empty()),
            apple_team_id: env::var("APPLE_TEAM_ID").ok().filter(|s| !s.is_empty()),
            apple_key_id: env::var("APPLE_KEY_ID").ok().filter(|s| !s.is_empty()),
            apple_private_key_path: env::var("APPLE_PRIVATE_KEY_PATH")
                .ok()
                .filter(|s| !s.is_empty()),

            smtp_host: env::var("SMTP_HOST").ok(),
            smtp_port: env::var("SMTP_PORT").ok().and_then(|v| v.parse().ok()),
            smtp_username: env::var("SMTP_USERNAME").ok(),
            smtp_password: env::var("SMTP_PASSWORD").ok(),
            smtp_from_address: env::var("SMTP_FROM_ADDRESS").ok(),

            encryption_key: env::var("ENCRYPTION_KEY").ok().filter(|s| !s.is_empty()),
            encryption_key_previous: env::var("ENCRYPTION_KEY_PREVIOUS")
                .ok()
                .filter(|s| !s.is_empty()),
            contextual_record_writes,
            allow_legacy_record_reads,

            rate_limit_per_second: env::var("RATE_LIMIT_PER_SECOND")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(10),
            rate_limit_burst,
            rate_limit_per_ip_per_second,
            cma_creation_outcome_epoch: env::var("CMA_CREATION_OUTCOME_EPOCH").ok().filter(|value| !value.is_empty()),
            // Default 0 = disabled. Enabling a per-user cap on a shared platform
            // credential is a deliberate operator decision made after observing real
            // traffic; defaulting it on would throttle existing callers at deploy.
            platform_service_rate_limit_per_second: env::var(
                "PLATFORM_SERVICE_RATE_LIMIT_PER_SECOND",
            )
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0),
            platform_service_rate_limit_burst: env::var("PLATFORM_SERVICE_RATE_LIMIT_BURST")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(10),
            trusted_proxy_ips: parse_trusted_proxy_ips(env::var("TRUSTED_PROXY_IPS").ok()),
            rate_limit_exempt_ips: parse_ip_ranges(
                "RATE_LIMIT_EXEMPT_IPS",
                env::var("RATE_LIMIT_EXEMPT_IPS").ok(),
            ),
            mtls_client_cert_header: env::var("MTLS_CLIENT_CERT_HEADER")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            broker_require_sender_constraint: parse_bool_env(
                "BROKER_REQUIRE_SENDER_CONSTRAINT",
                false,
            ),
            broker_require_admin_capability: parse_bool_env(
                "BROKER_REQUIRE_ADMIN_CAPABILITY",
                false,
            ),
            hmac_keyset_path: env::var("HMAC_KEYSET_PATH").ok().filter(|s| !s.trim().is_empty()),
            cli_pairing_hmac_key: env::var("CLI_PAIRING_HMAC_KEY")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            audit_chain_hmac_key: env::var("AUDIT_CHAIN_HMAC_KEY")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            billing_ledger_hmac_key: env::var("BILLING_LEDGER_HMAC_KEY")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            billing_exact_cutover_drained: env::var("BILLING_EXACT_CUTOVER_DRAINED").is_ok_and(|v| v == "true"),
            chain_verify_interval_secs: env::var("CHAIN_VERIFY_INTERVAL_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(3600),

            sa_token_ttl_secs: token_lifetime("SA_TOKEN_TTL_SECS", env::var("SA_TOKEN_TTL_SECS").ok().as_deref(), 3600, true),

            telemetry_dsn: env::var("NYXID_TELEMETRY_DSN")
                .ok()
                .filter(|s| !s.is_empty()),
            telemetry_host: env::var("NYXID_TELEMETRY_HOST")
                .ok()
                .filter(|s| !s.is_empty()),
            share_analytics: parse_bool_env("NYXID_SHARE_ANALYTICS", false),

            browser_sso: browser_sso::BrowserSso::from_env(),
            cookie_domain: env::var("COOKIE_DOMAIN").ok().filter(|s| !s.is_empty()),

            telegram_bot_token: env::var("TELEGRAM_BOT_TOKEN")
                .ok()
                .filter(|s| !s.is_empty()),
            telegram_webhook_secret: env::var("TELEGRAM_WEBHOOK_SECRET")
                .ok()
                .filter(|s| !s.is_empty()),
            telegram_webhook_url: env::var("TELEGRAM_WEBHOOK_URL")
                .ok()
                .filter(|s| !s.is_empty()),

            telegram_bot_username: env::var("TELEGRAM_BOT_USERNAME")
                .ok()
                .filter(|s| !s.is_empty()),
            openai_apps_challenge_token: env::var("OPENAI_APPS_CHALLENGE_TOKEN")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),

            approval_expiry_interval_secs: env::var("APPROVAL_EXPIRY_INTERVAL_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(5),

            connect_link_expiry_sweep_interval_secs: env::var(
                "CONNECT_LINK_EXPIRY_SWEEP_INTERVAL_SECS",
            )
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(60),

            agent_key_login_sweep_interval_secs: env::var("AGENT_KEY_LOGIN_SWEEP_INTERVAL_SECS")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(60),

            oauth_refresh_sweep_interval_secs: env::var("OAUTH_REFRESH_SWEEP_INTERVAL_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(600),

            oauth_refresh_sweep_window_secs: env::var("OAUTH_REFRESH_SWEEP_WINDOW_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(900),

            connection_expiry_notifications: parse_bool_env(
                "CONNECTION_EXPIRY_NOTIFICATIONS",
                true,
            ),

            fcm_service_account_path: env::var("FCM_SERVICE_ACCOUNT_PATH")
                .ok()
                .filter(|s| !s.is_empty()),
            fcm_project_id: None, // derived from service account JSON at startup

            apns_key_path: env::var("APNS_KEY_PATH").ok().filter(|s| !s.is_empty()),
            apns_key_id: env::var("APNS_KEY_ID").ok().filter(|s| !s.is_empty()),
            apns_team_id: env::var("APNS_TEAM_ID").ok().filter(|s| !s.is_empty()),
            apns_topic: env::var("APNS_TOPIC").ok().filter(|s| !s.is_empty()),
            android_app_package: parse_android_package(env::var("ANDROID_APP_PACKAGE").ok().as_deref()).expect("invalid ANDROID_APP_PACKAGE"),
            android_app_sha256_cert_fingerprints: parse_android_fingerprints(env::var("ANDROID_APP_SHA256_CERT_FINGERPRINTS").ok().as_deref()).expect("invalid ANDROID_APP_SHA256_CERT_FINGERPRINTS"),
            mobile_social_redirect_uris: parse_mobile_social_redirect_uris(env::var("MOBILE_SOCIAL_REDIRECT_URIS").ok().as_deref()).expect("invalid MOBILE_SOCIAL_REDIRECT_URIS"),
            mobile_app_return_schemes: parse_mobile_app_return_schemes(env::var("MOBILE_APP_RETURN_SCHEMES").ok().as_deref()).expect("invalid MOBILE_APP_RETURN_SCHEMES"),
            apns_sandbox: env::var("APNS_SANDBOX")
                .ok()
                .map(|v| v == "true" || v == "1")
                .unwrap_or(is_dev),

            key_provider: env::var("KEY_PROVIDER").unwrap_or_else(|_| "local".to_string()),

            aws_kms_key_arn: env::var("AWS_KMS_KEY_ARN").ok().filter(|s| !s.is_empty()),
            aws_kms_key_arn_previous: env::var("AWS_KMS_KEY_ARN_PREVIOUS")
                .ok()
                .filter(|s| !s.is_empty()),
            gcp_kms_key_name: env::var("GCP_KMS_KEY_NAME").ok().filter(|s| !s.is_empty()),
            gcp_kms_key_name_previous: env::var("GCP_KMS_KEY_NAME_PREVIOUS")
                .ok()
                .filter(|s| !s.is_empty()),

            instance_name: env::var("INSTANCE_NAME")
                .or_else(|_| env::var("POD_NAME"))
                .or_else(|_| env::var("HOSTNAME"))
                .unwrap_or_else(|_| "nyxid-backend".to_string()),
            automation_continuation_v2_enabled: env::var("AUTOMATION_CONTINUATION_V2_ENABLED").is_ok_and(|v| v == "true"),
            admin_mfa_enforcement: AdminMfaEnforcement::from_env(),
            auth_verification_legacy_cutoff_at: env::var("AUTH_VERIFICATION_LEGACY_CUTOFF_AT")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .map(|value| chrono::DateTime::parse_from_rfc3339(value.trim())
                    .expect("AUTH_VERIFICATION_LEGACY_CUTOFF_AT must be an RFC 3339 timestamp")
                    .to_utc()),
            security_rollout: crate::services::security_readiness_service::RolloutConfig::parse(
                &env::var("SECURITY_ROLLOUT_REPLICAS").unwrap_or_default(),
                env::var("SECURITY_ROLLOUT_DRAINED").is_ok_and(|v| v == "true"),
            ).expect("invalid security rollout configuration"),
            internal_bind_addr,
            metrics_bind_addr: env::var("METRICS_BIND_ADDR").ok(),
            internal_advertise_url,
            internal_dispatch_hmac_key: env::var("INTERNAL_DISPATCH_HMAC_KEY")
                .ok()
                .filter(|value| !value.trim().is_empty()),
            internal_auth_max_skew_secs: env::var("INTERNAL_AUTH_MAX_SKEW_SECS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(30),
            internal_nonce_ttl_secs: env::var("INTERNAL_NONCE_TTL_SECS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(120),
            internal_duplex_handshake_timeout_secs: env::var(
                "INTERNAL_DUPLEX_HANDSHAKE_TIMEOUT_SECS",
            )
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(5),
            node_owner_lease_ttl_secs: env::var("NODE_OWNER_LEASE_TTL_SECS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(90),
            node_owner_lease_renew_secs: env::var("NODE_OWNER_LEASE_RENEW_SECS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(30),
            cluster_lease_ttl_secs: env::var("CLUSTER_LEASE_TTL_SECS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(30),
            cluster_lease_renew_secs: env::var("CLUSTER_LEASE_RENEW_SECS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(10),
            cluster_slot_ttl_secs: env::var("CLUSTER_SLOT_TTL_SECS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(30),
            cluster_slot_renew_secs: env::var("CLUSTER_SLOT_RENEW_SECS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(10),
            mcp_notification_poll_interval_ms: env::var("MCP_NOTIFICATION_POLL_INTERVAL_MS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(250),
            mcp_notification_ttl_secs: env::var("MCP_NOTIFICATION_TTL_SECS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(86_400),
            node_heartbeat_interval_secs: env::var("NODE_HEARTBEAT_INTERVAL_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(30),
            node_heartbeat_timeout_secs: env::var("NODE_HEARTBEAT_TIMEOUT_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(90),
            node_proxy_timeout_secs: env::var("NODE_PROXY_TIMEOUT_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(30),
            node_registration_token_ttl_secs: token_lifetime("NODE_REGISTRATION_TOKEN_TTL_SECS", env::var("NODE_REGISTRATION_TOKEN_TTL_SECS").ok().as_deref(),3600,false),
            node_pending_credential_ttl_secs: token_lifetime("NODE_PENDING_CREDENTIAL_TTL_SECS",env::var("NODE_PENDING_CREDENTIAL_TTL_SECS").ok().as_deref(),86_400,false),
            node_max_per_user: env::var("NODE_MAX_PER_USER")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(10),
            node_max_ws_connections: env::var("NODE_MAX_WS_CONNECTIONS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(100),
            node_max_stream_duration_secs: env::var("NODE_MAX_STREAM_DURATION_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(300),
            node_hmac_signing_enabled: env::var("NODE_HMAC_SIGNING_ENABLED")
                .ok()
                .map(|v| v != "false" && v != "0")
                .unwrap_or(true),
            zoho_lark_transfer_prerelease_drained: parse_bool_env(
                "ZOHO_LARK_TRANSFER_PRERELEASE_DRAINED",
                false,
            ),
            proxy_max_body_size: env::var("PROXY_MAX_BODY_SIZE")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(100 * 1024 * 1024),
            llm_max_body_size: env::var("LLM_MAX_BODY_SIZE")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(10 * 1024 * 1024),
            proxy_stream_idle_timeout_secs: env::var("PROXY_STREAM_IDLE_TIMEOUT_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(60),
            ssh_max_sessions_per_user: env::var("SSH_MAX_SESSIONS_PER_USER")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(4),
            ssh_connect_timeout_secs: env::var("SSH_CONNECT_TIMEOUT_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(10),
            ssh_max_tunnel_duration_secs: env::var("SSH_MAX_TUNNEL_DURATION_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(3600),
            ws_passthrough_max_connections: env::var("WS_PASSTHROUGH_MAX_CONNECTIONS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(200),
            public_proxy_max_body_size: env::var("PUBLIC_PROXY_MAX_BODY_SIZE")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(
                    crate::services::anonymous_endpoint_service::DEFAULT_PUBLIC_PROXY_MAX_BODY_SIZE,
                ),
            public_proxy_rate_limit_per_minute: env::var("PUBLIC_PROXY_RATE_LIMIT_PER_MINUTE")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(
                    crate::services::anonymous_endpoint_service::DEFAULT_PUBLIC_PROXY_RATE_LIMIT_PER_MINUTE,
                ),
            public_mcp_rate_limit_per_minute: env::var("PUBLIC_MCP_RATE_LIMIT_PER_MINUTE")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(
                    crate::services::anonymous_endpoint_service::DEFAULT_PUBLIC_MCP_RATE_LIMIT_PER_MINUTE,
                ),
            channel_relay_callback_timeout_secs: env::var("CHANNEL_RELAY_CALLBACK_TIMEOUT_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(30),
            channel_poll_interval_secs: env::var("CHANNEL_POLL_INTERVAL_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(30),
            channel_relay_max_bots_per_user: env::var("CHANNEL_RELAY_MAX_BOTS_PER_USER")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(5),
            channel_media_max_bytes: env::var("CHANNEL_MEDIA_MAX_BYTES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(DEFAULT_CHANNEL_MEDIA_MAX_BYTES),
            channel_relay_message_ttl_days: env::var("CHANNEL_RELAY_MESSAGE_TTL_DAYS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(30),
            channel_relay_edit_rate_limit_per_second: env::var(
                "CHANNEL_RELAY_EDIT_RATE_LIMIT_PER_SECOND",
            )
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(10),
            channel_relay_edit_rate_limit_burst: env::var("CHANNEL_RELAY_EDIT_RATE_LIMIT_BURST")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(20),
            channel_relay_initiate_rate_limit_per_second: env::var(
                "CHANNEL_RELAY_INITIATE_RATE_LIMIT_PER_SECOND",
            )
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1),
            channel_relay_initiate_rate_limit_burst: env::var("CHANNEL_RELAY_INITIATE_RATE_LIMIT_BURST")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(5),
            channel_event_rate_limit_per_second: env::var("CHANNEL_EVENT_RATE_LIMIT_PER_SECOND")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(100),
            channel_event_rate_limit_burst: env::var("CHANNEL_EVENT_RATE_LIMIT_BURST")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(200),
            channel_event_dedup_ttl_secs: env::var("CHANNEL_EVENT_DEDUP_TTL_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(300),
            trigger_rate_limit_per_second: env::var("TRIGGER_RATE_LIMIT_PER_SECOND")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(10),
            trigger_rate_limit_burst: env::var("TRIGGER_RATE_LIMIT_BURST")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(20),
            trigger_payload_max_bytes: env::var("TRIGGER_PAYLOAD_MAX_BYTES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(256 * 1024),
            trigger_delivery_retention_hours: env::var("TRIGGER_DELIVERY_RETENTION_HOURS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(72),
            oracle_task_retention_days: env::var("ORACLE_TASK_RETENTION_DAYS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(30),
            cloud_response_cache_ttl_secs: env::var("CLOUD_RESPONSE_CACHE_TTL_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            cloud_response_cache_max_entry_bytes: env::var("CLOUD_RESPONSE_CACHE_MAX_ENTRY_BYTES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(crate::services::cloud_response_cache::DEFAULT_MAX_ENTRY_BYTES),
            cloud_response_cache_max_entries: env::var("CLOUD_RESPONSE_CACHE_MAX_ENTRIES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(crate::services::cloud_response_cache::DEFAULT_MAX_ENTRIES),
            billing_enabled: parse_bool_env("BILLING_ENABLED", false),
            sandbox_usage: crate::services::billing::sandbox_usage::Config {
                ingest: parse_bool_env("BILLING_SANDBOX_USAGE_INGEST_ENABLED", false),
                debit: parse_bool_env("BILLING_SANDBOX_USAGE_DEBIT_ENABLED", false),
                namespace: env::var("BILLING_SANDBOX_USAGE_PRODUCER_NAMESPACE").ok(),
            },
            billing_stripe_purchases,
            billing_stripe_checkout_buyer_details: parse_bool_env("BILLING_STRIPE_CHECKOUT_BUYER_DETAILS", false),
            billing_country_tax: crate::services::billing::country_tax::CountryTaxPolicy::from_env(),
            billing_allocations_enabled: parse_bool_env("BILLING_ALLOCATIONS_ENABLED", false),
            lago_wallet_transfer_v1: env::var("LAGO_WALLET_TRANSFER_CAPABILITY").is_ok_and(|value| value == "v1"),
            lago_api_url: env::var("LAGO_API_URL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            lago_api_key: env::var("LAGO_API_KEY")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            lago_plan_code: env::var("LAGO_PLAN_CODE")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "starter".to_string()),
            lago_payment_provider_code: env::var("LAGO_PAYMENT_PROVIDER_CODE")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            lago_webhook_secret: env::var("LAGO_WEBHOOK_SECRET")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            billing_fx_max_age_days: env::var("BILLING_FX_MAX_AGE_DAYS").ok().map(|v|v.parse::<u32>().expect("invalid BILLING_FX_MAX_AGE_DAYS")).unwrap_or(90),
            billing_sg_gst_tax_codes: env::var("BILLING_SG_GST_TAX_CODES").unwrap_or_else(|_|"sg_gst_9".into()).split(',').map(str::trim).filter(|s|!s.is_empty()).map(str::to_owned).collect(),
            billing_sg_entity_codes: env::var("BILLING_SG_ENTITY_CODES").unwrap_or_default().split(',').map(str::trim).filter(|s|!s.is_empty()).map(str::to_owned).collect(),
            lago_file_origin_allowlist: env::var("LAGO_FILE_ORIGIN_ALLOWLIST").unwrap_or_default().split(',').map(str::trim).filter(|s|!s.is_empty()).map(str::to_owned).collect(),
            billing_reconcile_interval_secs: env::var("BILLING_RECONCILE_INTERVAL_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(300),
            billing_rate_cache_ttl_secs: env::var("BILLING_RATE_CACHE_TTL_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(900),
            billing_reservation_abandon_secs: env::var("BILLING_RESERVATION_ABANDON_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(600),
            billing_default_overdraft_cap_credits: env::var(
                "BILLING_DEFAULT_OVERDRAFT_CAP_CREDITS",
            )
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0),
            billing_fail_closed: parse_bool_env("BILLING_FAIL_CLOSED", false),
            billing_resale_enabled: parse_bool_env("BILLING_RESALE_ENABLED", false),

            email_auth_enabled: parse_bool_env("EMAIL_AUTH_ENABLED", false),
            auto_verify_email: parse_bool_env("AUTO_VERIFY_EMAIL", false),
        }
    }

    /// Returns true if running in development mode.
    pub fn is_development(&self) -> bool {
        self.environment == "development" || self.environment == "dev"
    }

    /// Returns true if running in production mode.
    pub fn is_production(&self) -> bool {
        self.environment == "production"
    }

    /// Validate the local encryption key at startup.
    /// Panics if the key is missing, invalid, all-zeros, or the wrong length.
    pub fn validate_encryption_key(&self) {
        let encryption_key = self
            .encryption_key
            .as_ref()
            .expect("ENCRYPTION_KEY must be set when KEY_PROVIDER=local");

        if encryption_key.len() != 64 {
            panic!(
                "ENCRYPTION_KEY must be exactly 64 hex characters (32 bytes), got {} characters",
                encryption_key.len()
            );
        }

        let key_bytes =
            hex::decode(encryption_key).expect("ENCRYPTION_KEY is not valid hexadecimal");

        if key_bytes.len() != 32 {
            panic!("ENCRYPTION_KEY must decode to exactly 32 bytes");
        }

        // Reject all-zeros key (likely copied from .env.example)
        if key_bytes.iter().all(|&b| b == 0) {
            panic!(
                "ENCRYPTION_KEY is all zeros. This is insecure. \
                 Generate a proper key with: openssl rand -hex 32"
            );
        }

        // Validate previous key if present
        if let Some(ref prev_key) = self.encryption_key_previous {
            if prev_key.len() != 64 {
                panic!(
                    "ENCRYPTION_KEY_PREVIOUS must be exactly 64 hex characters (32 bytes), got {} characters",
                    prev_key.len()
                );
            }

            let prev_bytes =
                hex::decode(prev_key).expect("ENCRYPTION_KEY_PREVIOUS is not valid hexadecimal");

            if prev_bytes.len() != 32 {
                panic!("ENCRYPTION_KEY_PREVIOUS must decode to exactly 32 bytes");
            }

            if prev_bytes.iter().all(|&b| b == 0) {
                panic!(
                    "ENCRYPTION_KEY_PREVIOUS is all zeros. This is insecure. \
                     Generate a proper key with: openssl rand -hex 32"
                );
            }

            if prev_key == encryption_key {
                tracing::warn!(
                    "ENCRYPTION_KEY_PREVIOUS is the same as ENCRYPTION_KEY. \
                     This is valid but means no rotation is in progress."
                );
            }
        }
    }

    /// Validate the configured key provider at startup.
    /// Panics if an unsupported provider is specified.
    pub fn validate_key_provider(&self) {
        match self.key_provider.as_str() {
            "local" => self.validate_encryption_key(),
            #[cfg(feature = "aws-kms")]
            "aws-kms" => {
                self.aws_kms_key_arn.as_ref().unwrap_or_else(|| {
                    panic!("AWS_KMS_KEY_ARN must be set when KEY_PROVIDER=aws-kms")
                });
                // ENCRYPTION_KEY is optional (for migration fallback)
                if self.encryption_key.is_some() {
                    self.validate_encryption_key();
                }
            }
            #[cfg(feature = "gcp-kms")]
            "gcp-kms" => {
                self.gcp_kms_key_name.as_ref().unwrap_or_else(|| {
                    panic!("GCP_KMS_KEY_NAME must be set when KEY_PROVIDER=gcp-kms")
                });
                if self.encryption_key.is_some() {
                    self.validate_encryption_key();
                }
            }
            other => {
                #[allow(unused_mut, clippy::useless_vec)]
                let mut supported = vec!["local"];
                #[cfg(feature = "aws-kms")]
                supported.push("aws-kms");
                #[cfg(feature = "gcp-kms")]
                supported.push("gcp-kms");
                panic!(
                    "Unsupported KEY_PROVIDER: {other}. Supported providers: {}",
                    supported.join(", ")
                );
            }
        }
    }

    /// Log a warning if the OIDC issuer is not a URL.
    /// The OIDC spec requires the issuer to be an https:// URL
    /// (http:// is acceptable for localhost development).
    pub fn warn_if_non_url_issuer(&self) {
        if !self.jwt_issuer.starts_with("http://") && !self.jwt_issuer.starts_with("https://") {
            tracing::warn!(
                issuer = %self.jwt_issuer,
                "JWT_ISSUER is not a URL. OIDC spec requires the issuer to be an https:// URL \
                 (http:// is acceptable for localhost development). Consider removing JWT_ISSUER \
                 to use BASE_URL as the default, or set it to your public URL."
            );
        }
    }

    /// Returns true if the Secure cookie flag should be set.
    /// Disabled for localhost HTTP development.
    pub fn use_secure_cookies(&self) -> bool {
        !self.base_url.starts_with("http://localhost")
            && !self.base_url.starts_with("http://127.0.0.1")
    }

    /// Returns the configured cookie domain, if any.
    pub fn cookie_domain(&self) -> Option<&str> {
        self.cookie_domain.as_deref()
    }

    /// Broker binding sender-constraint enforcement policy.
    ///
    /// Backed by `BROKER_REQUIRE_SENDER_CONSTRAINT` in this PR; kept as an
    /// accessor so a future runtime policy source can be introduced without
    /// rewriting enforcement sites.
    pub fn broker_require_sender_constraint(&self) -> bool {
        self.broker_require_sender_constraint
    }

    /// Broker capability provisioning policy.
    ///
    /// Backed by `BROKER_REQUIRE_ADMIN_CAPABILITY` in this PR; kept as an
    /// accessor so a future runtime policy source can be introduced without
    /// rewriting enforcement sites.
    pub fn broker_require_admin_capability(&self) -> bool {
        self.broker_require_admin_capability
    }

    /// Returns true if all Apple Sign In credentials are configured.
    pub fn apple_configured(&self) -> bool {
        self.apple_client_id.is_some()
            && self.apple_team_id.is_some()
            && self.apple_key_id.is_some()
            && self.apple_private_key_path.is_some()
    }

    /// Validate and initialize push notification config at startup.
    /// Reads the FCM service account JSON to extract `project_id`.
    /// Verifies APNs key and required companion fields.
    pub fn validate_push_config(&mut self) {
        // FCM validation
        if let Some(path) = &self.fcm_service_account_path {
            let content = std::fs::read_to_string(path)
                .unwrap_or_else(|e| panic!("Failed to read FCM service account at {path}: {e}"));
            let json: serde_json::Value = serde_json::from_str(&content)
                .unwrap_or_else(|e| panic!("Invalid JSON in FCM service account at {path}: {e}"));

            let project_id = json
                .get("project_id")
                .and_then(|v| v.as_str())
                .unwrap_or_else(|| panic!("FCM service account JSON missing 'project_id' field"));

            // Verify required fields exist
            json.get("client_email")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| panic!("FCM service account JSON missing 'client_email' field"));

            json.get("private_key")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| panic!("FCM service account JSON missing 'private_key' field"));

            self.fcm_project_id = Some(project_id.to_string());
            tracing::info!(
                project_id = %project_id,
                "FCM push notifications enabled"
            );
        }

        // APNs validation
        if let Some(path) = &self.apns_key_path {
            std::fs::metadata(path)
                .unwrap_or_else(|e| panic!("APNs key file not readable at {path}: {e}"));

            if self.apns_key_id.is_none() {
                panic!("APNS_KEY_ID is required when APNS_KEY_PATH is set");
            }
            if self.apns_team_id.is_none() {
                panic!("APNS_TEAM_ID is required when APNS_KEY_PATH is set");
            }

            let team_id = self.apns_team_id.as_deref().unwrap();
            let sandbox_label = if self.apns_sandbox {
                "sandbox"
            } else {
                "production"
            };
            tracing::info!(
                team_id = %team_id,
                environment = %sandbox_label,
                "APNs push notifications enabled"
            );
        }
    }

    pub fn validate_ssh_runtime_config(&self) {
        if self.ssh_max_sessions_per_user == 0 {
            panic!("SSH_MAX_SESSIONS_PER_USER must be greater than 0");
        }
        if self.ssh_connect_timeout_secs == 0 {
            panic!("SSH_CONNECT_TIMEOUT_SECS must be greater than 0");
        }
        if self.ssh_max_tunnel_duration_secs == 0 {
            panic!("SSH_MAX_TUNNEL_DURATION_SECS must be greater than 0");
        }
    }

    /// Reject an invalid private metrics address before starting workers.
    pub fn validate_metrics_config(&self) {
        if let Some(address) = self.metrics_bind_addr.as_deref() {
            address
                .parse::<std::net::SocketAddr>()
                .expect("METRICS_BIND_ADDR must be a socket address");
        }
    }

    pub fn validate_cluster_runtime_config(&self) {
        if self.instance_name.trim().is_empty() {
            panic!("INSTANCE_NAME must not be empty");
        }
        self.internal_bind_addr
            .parse::<std::net::SocketAddr>()
            .unwrap_or_else(|_| panic!("INTERNAL_BIND_ADDR must be a socket address"));
        let advertise = url::Url::parse(&self.internal_advertise_url)
            .unwrap_or_else(|_| panic!("INTERNAL_ADVERTISE_URL must be a valid URL"));
        if !matches!(advertise.scheme(), "http" | "https") || advertise.host().is_none() {
            panic!("INTERNAL_ADVERTISE_URL must use http or https and include a host");
        }
        if self.internal_auth_max_skew_secs == 0
            || self.internal_nonce_ttl_secs < self.internal_auth_max_skew_secs.saturating_mul(2)
        {
            panic!("INTERNAL_NONCE_TTL_SECS must be at least twice INTERNAL_AUTH_MAX_SKEW_SECS");
        }
        if self.internal_duplex_handshake_timeout_secs == 0 {
            panic!("INTERNAL_DUPLEX_HANDSHAKE_TIMEOUT_SECS must be greater than 0");
        }
        for (name, ttl, renew) in [
            (
                "NODE_OWNER_LEASE",
                self.node_owner_lease_ttl_secs,
                self.node_owner_lease_renew_secs,
            ),
            (
                "CLUSTER_LEASE",
                self.cluster_lease_ttl_secs,
                self.cluster_lease_renew_secs,
            ),
            (
                "CLUSTER_SLOT",
                self.cluster_slot_ttl_secs,
                self.cluster_slot_renew_secs,
            ),
        ] {
            if renew == 0 || ttl <= renew.saturating_mul(2) {
                panic!("{name}_TTL_SECS must be greater than twice {name}_RENEW_SECS");
            }
        }
        if self.mcp_notification_poll_interval_ms == 0 || self.mcp_notification_ttl_secs == 0 {
            panic!("MCP notification poll interval and TTL must be greater than zero");
        }
        if let Some(key) = self.internal_dispatch_hmac_key.as_deref()
            && (key.len() != 64 || !key.bytes().all(|byte| byte.is_ascii_hexdigit()))
        {
            panic!("INTERNAL_DISPATCH_HMAC_KEY must be 64 hex characters");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn crash_configuration_bounds_destinations_and_redacts_secrets() {
        let load = |key: &str, value: &str| {
            CrashReportingConfig::load(|name| {
                if name == key {
                    Ok(value.into())
                } else {
                    Err(env::VarError::NotPresent)
                }
            })
        };
        let default = CrashReportingConfig::load(|_| Err(env::VarError::NotPresent)).unwrap();
        assert_eq!(default.retention_days, 30);
        assert_eq!(default.export_interval_secs, 10);
        for value in ["0", "31", "bad"] {
            assert!(load("CRASH_REPORTS_RETENTION_DAYS", value).is_err());
        }
        for value in ["86401", "-1", "bad"] {
            assert!(load("CRASH_REPORTS_EXPORT_INTERVAL_SECS", value).is_err());
        }
        assert_eq!(
            load("CRASH_REPORTS_EXPORT_INTERVAL_SECS", "0")
                .unwrap()
                .export_interval_secs,
            0
        );
        assert!(
            load(
                "CRASH_REPORTS_SENTRY_DSN_WEB",
                "http://secret@example.test/1"
            )
            .is_err()
        );
        let config = load(
            "CRASH_REPORTS_SENTRY_DSN_WEB",
            "https://SECRETSENTINEL@example.test/1",
        )
        .unwrap();
        assert!(!format!("{config:?}").contains("SECRETSENTINEL"));
        assert!(
            CrashReportingConfig::load(|_| Err(env::VarError::NotUnicode(
                std::ffi::OsString::from("secret")
            )))
            .is_err()
        );
    }

    #[test]
    fn crash_configuration_empty_and_whitespace_values_use_defaults() {
        for blank in ["", " ", "\t\n"] {
            let config = CrashReportingConfig::load(|_| Ok(blank.into())).unwrap();
            assert_eq!(config.retention_days, 30);
            assert_eq!(config.export_interval_secs, 10);
            assert!(config.web.is_none());
            assert!(config.mobile.is_none());
        }
    }

    #[test]
    fn shutdown_default_fits_kubernetes_and_explicit_budgets_are_preserved() {
        assert_eq!(shutdown_drain_timeout(None), 25);
        assert_eq!(shutdown_drain_timeout(Some("invalid")), 25);
        for budget in [0, 1, 10, 25, 30, 600, u64::MAX] {
            assert_eq!(shutdown_drain_timeout(Some(&budget.to_string())), budget);
        }
    }

    #[test]
    fn internal_advertise_url_prefers_explicit_url() {
        let resolved = resolve_internal_advertise_url(
            Some("https://backend-1.internal:9443"),
            Some("10.42.0.12"),
            "0.0.0.0:4123",
            Some("backend-1"),
            || panic!("detection must not run when an explicit URL is configured"),
        );

        assert_eq!(resolved, "https://backend-1.internal:9443");
    }

    #[test]
    fn internal_advertise_url_prefers_pod_ip_and_uses_bind_port() {
        let resolved = resolve_internal_advertise_url(
            None,
            Some("10.42.0.12"),
            "0.0.0.0:4123",
            Some("backend-1"),
            || panic!("detection must not run when POD_IP is configured"),
        );

        assert_eq!(resolved, "http://10.42.0.12:4123");
    }

    #[test]
    fn internal_advertise_url_uses_detected_ip_before_hostname() {
        let resolved = resolve_internal_advertise_url(
            None,
            None,
            "0.0.0.0:4123",
            Some("unresolvable-pod-name"),
            || Some("10.42.0.27".parse().unwrap()),
        );

        assert_eq!(resolved, "http://10.42.0.27:4123");
    }

    #[test]
    fn internal_advertise_url_skips_detection_for_loopback_bind() {
        let resolved = resolve_internal_advertise_url(
            None,
            None,
            "127.0.0.1:4123",
            Some("backend.local"),
            || panic!("detection must not run for a loopback-only listener"),
        );

        assert_eq!(resolved, "http://backend.local:4123");
    }

    #[test]
    fn internal_advertise_url_uses_hostname_after_detection_failure() {
        let resolved = resolve_internal_advertise_url(
            None,
            None,
            "0.0.0.0:4123",
            Some("backend.local"),
            || None,
        );

        assert_eq!(resolved, "http://backend.local:4123");
    }

    #[test]
    fn internal_advertise_url_falls_back_to_loopback() {
        let resolved = resolve_internal_advertise_url(None, None, "0.0.0.0:4123", None, || None);

        assert_eq!(resolved, "http://127.0.0.1:4123");
    }

    /// Create a minimal AppConfig for testing pure methods.
    fn make_config(base_url: &str, environment: &str, encryption_key: &str) -> AppConfig {
        AppConfig {
            crash_reporting: CrashReportingConfig::default(),
            port: 3001,
            shutdown_drain_timeout_secs: crate::config::DEFAULT_SHUTDOWN_DRAIN_TIMEOUT_SECS,
            admin_setup_secret_hash: None,
            auth_device_eight_char_codes: true,
            resource_request_proof_enabled: false,
            base_url: base_url.to_string(),
            chrono_probe_url: None,
            invocation_diagnostics_enabled: false,
            frontend_url: "http://localhost:3000".to_string(),
            cors_allowed_origins: vec![],
            csrf_trusted_origins: vec![],
            database_url: "mongodb://localhost:27017/nyxid".to_string(),
            database_max_connections: 10,
            database_stall_restart_enabled: true,
            environment: environment.to_string(),
            jwt_private_key_path: "keys/private.pem".to_string(),
            jwt_public_key_path: "keys/public.pem".to_string(),
            jwt_retained_public_key_paths: Vec::new(),
            domain_aliases: Default::default(),
            jwt_issuer: base_url.to_string(),
            jwt_access_ttl_secs: 900,
            jwt_relay_reply_ttl_secs: 1800,
            jwt_relay_callback_ttl_secs: 300,
            jwt_relay_access_ttl_secs: 300,
            jwt_assistant_forward_ttl_secs: 300,
            jwt_refresh_ttl_secs: 604800,
            release_integrity_manifest_url: None,
            credential_accept_dist_dir: "frontend/dist/credential-accept".to_string(),
            google_client_id: None,
            google_client_secret: None,
            github_client_id: None,
            github_client_secret: None,
            apple_client_id: None,
            apple_team_id: None,
            apple_key_id: None,
            apple_private_key_path: None,
            smtp_host: None,
            smtp_port: None,
            smtp_username: None,
            smtp_password: None,
            smtp_from_address: None,
            encryption_key: Some(encryption_key.to_string()),
            encryption_key_previous: None,
            allow_legacy_record_reads: true,
            contextual_record_writes: true,
            rate_limit_per_second: 10,
            rate_limit_burst: 30,
            rate_limit_per_ip_per_second: 30,
            cma_creation_outcome_epoch: None,
            platform_service_rate_limit_per_second: 2,
            platform_service_rate_limit_burst: 10,
            trusted_proxy_ips: vec![],
            rate_limit_exempt_ips: vec![],
            mtls_client_cert_header: None,
            broker_require_sender_constraint: false,
            broker_require_admin_capability: false,
            hmac_keyset_path: None,
            cli_pairing_hmac_key: None,
            audit_chain_hmac_key: None,
            billing_ledger_hmac_key: None,
            billing_exact_cutover_drained: false,
            chain_verify_interval_secs: 3600,
            sa_token_ttl_secs: 3600,
            telemetry_dsn: None,
            telemetry_host: None,
            share_analytics: false,
            cookie_domain: None,
            browser_sso: Default::default(),
            telegram_bot_token: None,
            telegram_webhook_secret: None,
            telegram_webhook_url: None,
            telegram_bot_username: None,
            openai_apps_challenge_token: None,
            approval_expiry_interval_secs: 5,
            connect_link_expiry_sweep_interval_secs: 60,
            agent_key_login_sweep_interval_secs: 60,
            oauth_refresh_sweep_interval_secs: 600,
            oauth_refresh_sweep_window_secs: 900,
            connection_expiry_notifications: true,
            fcm_service_account_path: None,
            fcm_project_id: None,
            apns_key_path: None,
            apns_key_id: None,
            apns_team_id: None,
            apns_topic: None,
            android_app_package: None,
            android_app_sha256_cert_fingerprints: Vec::new(),
            mobile_app_return_schemes: Vec::new(),
            mobile_social_redirect_uris: Vec::new(),
            apns_sandbox: true,
            key_provider: "local".to_string(),
            aws_kms_key_arn: None,
            aws_kms_key_arn_previous: None,
            gcp_kms_key_name: None,
            gcp_kms_key_name_previous: None,
            instance_name: "test-backend".to_string(),
            automation_continuation_v2_enabled: false,
            security_rollout: Default::default(),
            admin_mfa_enforcement: Default::default(),
            auth_verification_legacy_cutoff_at: None,
            internal_bind_addr: "127.0.0.1:3002".to_string(),
            metrics_bind_addr: None,
            internal_advertise_url: "http://127.0.0.1:3002".to_string(),
            internal_dispatch_hmac_key: None,
            internal_auth_max_skew_secs: 30,
            internal_nonce_ttl_secs: 120,
            internal_duplex_handshake_timeout_secs: 5,
            node_owner_lease_ttl_secs: 90,
            node_owner_lease_renew_secs: 30,
            cluster_lease_ttl_secs: 30,
            cluster_lease_renew_secs: 10,
            cluster_slot_ttl_secs: 30,
            cluster_slot_renew_secs: 10,
            mcp_notification_poll_interval_ms: 250,
            mcp_notification_ttl_secs: 86_400,
            node_heartbeat_interval_secs: 30,
            node_heartbeat_timeout_secs: 90,
            node_proxy_timeout_secs: 30,
            node_registration_token_ttl_secs: 3600,
            node_pending_credential_ttl_secs: 86_400,
            node_max_per_user: 10,
            node_max_ws_connections: 100,
            node_max_stream_duration_secs: 300,
            node_hmac_signing_enabled: true,
            zoho_lark_transfer_prerelease_drained: false,
            proxy_max_body_size: 100 * 1024 * 1024,
            llm_max_body_size: 10 * 1024 * 1024,
            proxy_stream_idle_timeout_secs: 60,
            ssh_max_sessions_per_user: 4,
            ssh_connect_timeout_secs: 10,
            ssh_max_tunnel_duration_secs: 3600,
            ws_passthrough_max_connections: 200,
            public_proxy_max_body_size:
                crate::services::anonymous_endpoint_service::DEFAULT_PUBLIC_PROXY_MAX_BODY_SIZE,
            public_proxy_rate_limit_per_minute:
                crate::services::anonymous_endpoint_service::DEFAULT_PUBLIC_PROXY_RATE_LIMIT_PER_MINUTE,
            public_mcp_rate_limit_per_minute:
                crate::services::anonymous_endpoint_service::DEFAULT_PUBLIC_MCP_RATE_LIMIT_PER_MINUTE,
            channel_relay_callback_timeout_secs: 30,
            channel_poll_interval_secs: 30,
            channel_relay_max_bots_per_user: 5,
            channel_relay_message_ttl_days: 30,
            channel_media_max_bytes: DEFAULT_CHANNEL_MEDIA_MAX_BYTES,
            channel_relay_edit_rate_limit_per_second: 10,
            channel_relay_edit_rate_limit_burst: 20,
            channel_relay_initiate_rate_limit_per_second: 1,
            channel_relay_initiate_rate_limit_burst: 5,
            channel_event_rate_limit_per_second: 100,
            channel_event_rate_limit_burst: 200,
            channel_event_dedup_ttl_secs: 300,
            trigger_rate_limit_per_second: 10,
            trigger_rate_limit_burst: 20,
            trigger_payload_max_bytes: 256 * 1024,
            trigger_delivery_retention_hours: 72,
            oracle_task_retention_days: 30,
            cloud_response_cache_ttl_secs: 0,
            cloud_response_cache_max_entry_bytes:
                crate::services::cloud_response_cache::DEFAULT_MAX_ENTRY_BYTES,
            cloud_response_cache_max_entries:
                crate::services::cloud_response_cache::DEFAULT_MAX_ENTRIES,
            billing_enabled: false,
            sandbox_usage: Default::default(),
            billing_allocations_enabled: false,
            billing_stripe_purchases: None,
            billing_stripe_checkout_buyer_details: false,
            billing_country_tax: Default::default(),
            lago_api_url: None,
            lago_wallet_transfer_v1: false,
            lago_api_key: None,
            lago_plan_code: "starter".to_string(),
            lago_payment_provider_code: None,
            lago_webhook_secret: None,
            billing_fx_max_age_days: 90,
            billing_sg_gst_tax_codes: vec!["sg_gst_9".into()],
            billing_sg_entity_codes: vec![],
            lago_file_origin_allowlist: vec![],
            billing_reconcile_interval_secs: 300,
            billing_rate_cache_ttl_secs: 900,
            billing_reservation_abandon_secs: 600,
            billing_default_overdraft_cap_credits: 0,
            billing_fail_closed: false,
            billing_resale_enabled: false,
            email_auth_enabled: false,
            auto_verify_email: false,
        }
    }

    #[test]
    fn is_development_true() {
        let cfg = make_config(
            "http://localhost:3001",
            "development",
            "aa".repeat(32).as_str(),
        );
        assert!(cfg.is_development());
        let cfg2 = make_config("http://localhost:3001", "dev", "aa".repeat(32).as_str());
        assert!(cfg2.is_development());
    }

    #[test]
    fn llm_body_limit_defaults_to_ten_mib() {
        let cfg = make_config(
            "http://localhost:3001",
            "development",
            "aa".repeat(32).as_str(),
        );
        assert_eq!(cfg.llm_max_body_size, 10 * 1024 * 1024);
    }

    #[test]
    fn is_development_false_for_production() {
        let cfg = make_config(
            "https://auth.example.com",
            "production",
            "aa".repeat(32).as_str(),
        );
        assert!(!cfg.is_development());
    }

    #[test]
    fn is_production_true() {
        let cfg = make_config(
            "https://auth.example.com",
            "production",
            "aa".repeat(32).as_str(),
        );
        assert!(cfg.is_production());
    }

    #[test]
    fn is_production_false() {
        let cfg = make_config(
            "http://localhost:3001",
            "development",
            "aa".repeat(32).as_str(),
        );
        assert!(!cfg.is_production());
    }

    #[test]
    fn secure_cookies_for_https() {
        let cfg = make_config(
            "https://auth.example.com",
            "production",
            "aa".repeat(32).as_str(),
        );
        assert!(cfg.use_secure_cookies());
    }

    #[test]
    fn no_secure_cookies_for_localhost() {
        let cfg = make_config(
            "http://localhost:3001",
            "development",
            "aa".repeat(32).as_str(),
        );
        assert!(!cfg.use_secure_cookies());
    }

    #[test]
    fn no_secure_cookies_for_127_0_0_1() {
        let cfg = make_config(
            "http://127.0.0.1:3001",
            "development",
            "aa".repeat(32).as_str(),
        );
        assert!(!cfg.use_secure_cookies());
    }

    #[test]
    fn validate_encryption_key_valid() {
        // 64 hex chars = 32 bytes, not all zeros
        let key = "ab".repeat(32);
        let cfg = make_config("http://localhost:3001", "dev", &key);
        cfg.validate_encryption_key(); // should not panic
    }

    #[test]
    #[should_panic(expected = "ENCRYPTION_KEY must be set when KEY_PROVIDER=local")]
    fn validate_encryption_key_missing() {
        let mut cfg = make_config("http://localhost:3001", "dev", &"ab".repeat(32));
        cfg.encryption_key = None;
        cfg.validate_encryption_key();
    }

    #[test]
    #[should_panic(expected = "must be exactly 64 hex characters")]
    fn validate_encryption_key_too_short() {
        let cfg = make_config("http://localhost:3001", "dev", "abcd");
        cfg.validate_encryption_key();
    }

    #[test]
    #[should_panic(expected = "not valid hexadecimal")]
    fn validate_encryption_key_not_hex() {
        let key = "zz".repeat(32); // not valid hex
        let cfg = make_config("http://localhost:3001", "dev", &key);
        cfg.validate_encryption_key();
    }

    #[test]
    #[should_panic(expected = "all zeros")]
    fn validate_encryption_key_all_zeros() {
        let key = "00".repeat(32);
        let cfg = make_config("http://localhost:3001", "dev", &key);
        cfg.validate_encryption_key();
    }

    #[test]
    fn validate_encryption_key_with_valid_previous() {
        let key = "ab".repeat(32);
        let mut cfg = make_config("http://localhost:3001", "dev", &key);
        cfg.encryption_key_previous = Some("cd".repeat(32));
        cfg.validate_encryption_key(); // should not panic
    }

    #[test]
    #[should_panic(expected = "ENCRYPTION_KEY_PREVIOUS must be exactly 64 hex characters")]
    fn validate_previous_key_too_short() {
        let key = "ab".repeat(32);
        let mut cfg = make_config("http://localhost:3001", "dev", &key);
        cfg.encryption_key_previous = Some("abcd".to_string());
        cfg.validate_encryption_key();
    }

    #[test]
    #[should_panic(expected = "ENCRYPTION_KEY_PREVIOUS is not valid hexadecimal")]
    fn validate_previous_key_not_hex() {
        let key = "ab".repeat(32);
        let mut cfg = make_config("http://localhost:3001", "dev", &key);
        cfg.encryption_key_previous = Some("zz".repeat(32));
        cfg.validate_encryption_key();
    }

    #[test]
    #[should_panic(expected = "ENCRYPTION_KEY_PREVIOUS is all zeros")]
    fn validate_previous_key_all_zeros() {
        let key = "ab".repeat(32);
        let mut cfg = make_config("http://localhost:3001", "dev", &key);
        cfg.encryption_key_previous = Some("00".repeat(32));
        cfg.validate_encryption_key();
    }

    #[test]
    #[should_panic(expected = "SSH_MAX_SESSIONS_PER_USER must be greater than 0")]
    fn validate_ssh_runtime_config_rejects_zero_max_sessions() {
        let mut cfg = make_config("http://localhost:3001", "dev", &"ab".repeat(32));
        cfg.ssh_max_sessions_per_user = 0;
        cfg.validate_ssh_runtime_config();
    }

    #[test]
    #[should_panic(expected = "SSH_CONNECT_TIMEOUT_SECS must be greater than 0")]
    fn validate_ssh_runtime_config_rejects_zero_connect_timeout() {
        let mut cfg = make_config("http://localhost:3001", "dev", &"ab".repeat(32));
        cfg.ssh_connect_timeout_secs = 0;
        cfg.validate_ssh_runtime_config();
    }

    #[test]
    fn validate_ssh_runtime_config_accepts_valid_values() {
        let cfg = make_config("http://localhost:3001", "dev", &"ab".repeat(32));
        cfg.validate_ssh_runtime_config();
    }

    #[test]
    fn per_ip_limit_defaults_to_effective_burst() {
        assert_eq!(rate_limit_capacities(None, None), (30, 30));
        assert_eq!(rate_limit_capacities(Some("invalid"), None), (30, 30));
        assert_eq!(rate_limit_capacities(Some("100"), None), (100, 100));
        assert_eq!(rate_limit_capacities(Some("0"), None), (0, 0));
    }

    #[test]
    fn per_ip_limit_overrides_burst_independently() {
        assert_eq!(rate_limit_capacities(Some("100"), Some("2")), (100, 2));
        assert_eq!(rate_limit_capacities(None, Some("1")), (30, 1));
    }

    #[test]
    fn per_ip_limit_invalid_or_zero_falls_back_to_burst() {
        for value in ["", "invalid", "-1", "0", "4294967296"] {
            assert_eq!(rate_limit_capacities(Some("45"), Some(value)), (45, 45));
        }
    }

    #[test]
    fn rate_limit_exempt_ips_parse_client_cidrs_and_fail_closed_on_invalid_entries() {
        assert!(parse_ip_ranges("RATE_LIMIT_EXEMPT_IPS", None).is_empty());
        assert!(parse_ip_ranges("RATE_LIMIT_EXEMPT_IPS", Some("  ".to_string())).is_empty());
        assert_eq!(
            parse_ip_ranges(
                "RATE_LIMIT_EXEMPT_IPS",
                Some(
                    "192.0.2.0/24, ::ffff:198.51.100.7, 2001:db8::/32, bad, 0.0.0.0/33".to_string()
                )
            ),
            vec![
                "192.0.2.0/24".parse().unwrap(),
                "198.51.100.7".parse().unwrap(),
                "2001:db8::/32".parse().unwrap()
            ]
        );
    }

    #[test]
    fn trusted_proxy_ips_unset_defaults_to_empty() {
        assert!(parse_trusted_proxy_ips(None).is_empty());
        assert!(parse_trusted_proxy_ips(Some(String::new())).is_empty());
        assert!(parse_trusted_proxy_ips(Some("   ".to_string())).is_empty());
    }

    #[test]
    fn trusted_proxy_ips_parses_single_ipv4() {
        let parsed = parse_trusted_proxy_ips(Some("10.0.0.1".to_string()));
        assert_eq!(parsed, vec!["10.0.0.1".parse().unwrap()]);
    }

    #[test]
    fn trusted_proxy_ips_parses_comma_separated_list() {
        let parsed = parse_trusted_proxy_ips(Some("10.0.0.1, 127.0.0.1 ,::1".to_string()));
        assert_eq!(
            parsed,
            vec![
                "10.0.0.1".parse().unwrap(),
                "127.0.0.1".parse().unwrap(),
                "::1".parse().unwrap(),
            ]
        );
    }

    #[test]
    fn trusted_proxy_ips_drops_invalid_entries() {
        let parsed = parse_trusted_proxy_ips(Some("10.0.0.1, not-an-ip, 127.0.0.1".to_string()));
        assert_eq!(
            parsed,
            vec!["10.0.0.1".parse().unwrap(), "127.0.0.1".parse().unwrap(),]
        );
    }

    #[test]
    fn trusted_proxy_cidr_ipv4_matches_boundaries() {
        let range: TrustedProxyRange = "10.2.0.0/16".parse().unwrap();
        assert!(range.contains("10.2.0.0".parse().unwrap()));
        assert!(range.contains("10.2.255.255".parse().unwrap()));
        assert!(!range.contains("10.1.255.255".parse().unwrap()));
        assert!(!range.contains("10.3.0.0".parse().unwrap()));

        let any: TrustedProxyRange = "0.0.0.0/0".parse().unwrap();
        assert!(any.contains("0.0.0.0".parse().unwrap()));
        assert!(any.contains("255.255.255.255".parse().unwrap()));

        let host: TrustedProxyRange = "192.0.2.8/32".parse().unwrap();
        assert!(host.contains("192.0.2.8".parse().unwrap()));
        assert!(!host.contains("192.0.2.9".parse().unwrap()));
    }

    #[test]
    fn trusted_proxy_cidr_ipv6_matches_boundaries() {
        let range: TrustedProxyRange = "fd00::/8".parse().unwrap();
        assert!(range.contains("fd00::".parse().unwrap()));
        assert!(range.contains("fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff".parse().unwrap()));
        assert!(!range.contains("fcff:ffff:ffff:ffff:ffff:ffff:ffff:ffff".parse().unwrap()));
        assert!(!range.contains("fe00::".parse().unwrap()));

        let any: TrustedProxyRange = "::/0".parse().unwrap();
        assert!(any.contains("::".parse().unwrap()));
        assert!(any.contains("ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff".parse().unwrap()));

        let host: TrustedProxyRange = "2001:db8::7/128".parse().unwrap();
        assert!(host.contains("2001:db8::7".parse().unwrap()));
        assert!(!host.contains("2001:db8::8".parse().unwrap()));
        assert!(!host.contains("192.0.2.7".parse().unwrap()));
    }

    #[test]
    fn trusted_proxy_ipv4_ranges_match_ipv4_mapped_ipv6_addresses() {
        let range: TrustedProxyRange = "10.0.0.0/8".parse().unwrap();
        assert!(range.contains("::ffff:10.2.10.22".parse().unwrap()));

        let mapped_range: TrustedProxyRange = "::ffff:10.0.0.0/104".parse().unwrap();
        assert_eq!(mapped_range, range);
        assert!(mapped_range.contains("10.255.255.255".parse().unwrap()));
        assert!(!mapped_range.contains("11.0.0.0".parse().unwrap()));

        let mapped_host: TrustedProxyRange = "::ffff:10.2.10.22".parse().unwrap();
        assert_eq!(mapped_host, "10.2.10.22/32".parse().unwrap());
    }

    #[test]
    fn trusted_proxy_cidr_parser_drops_malformed_prefixes() {
        let parsed = parse_trusted_proxy_ips(Some(
            "10.0.0.0/33,10.0.0.0/not-a-prefix,10.0.0.0/-1,::/129,::ffff:10.0.0.0/95,10.0.0.0/8/4,10.0.0.0/8"
                .to_string(),
        ));
        assert_eq!(parsed, vec!["10.0.0.0/8".parse().unwrap()]);
    }

    #[test]
    fn parse_bool_env_defaults() {
        assert!(parse_bool_env("NONEXISTENT_VAR_XYZZY_12345", true));
        assert!(!parse_bool_env("NONEXISTENT_VAR_XYZZY_12345", false));
    }

    #[test]
    fn cookie_domain_returns_configured_value() {
        let mut cfg = make_config("http://localhost:3001", "dev", &"ab".repeat(32));
        assert!(cfg.cookie_domain().is_none());
        cfg.cookie_domain = Some(".example.com".to_string());
        assert_eq!(cfg.cookie_domain(), Some(".example.com"));
    }

    #[test]
    fn broker_policy_accessors_default_false_and_reflect_config() {
        let mut cfg = make_config("http://localhost:3001", "dev", &"ab".repeat(32));
        assert!(!cfg.broker_require_sender_constraint());
        assert!(!cfg.broker_require_admin_capability());

        cfg.broker_require_sender_constraint = true;
        cfg.broker_require_admin_capability = true;
        assert!(cfg.broker_require_sender_constraint());
        assert!(cfg.broker_require_admin_capability());
    }

    #[test]
    fn apple_configured_requires_all_fields() {
        let mut cfg = make_config("http://localhost:3001", "dev", &"ab".repeat(32));
        assert!(!cfg.apple_configured());
        cfg.apple_client_id = Some("id".to_string());
        cfg.apple_team_id = Some("team".to_string());
        cfg.apple_key_id = Some("key".to_string());
        assert!(!cfg.apple_configured());
        cfg.apple_private_key_path = Some("/path".to_string());
        assert!(cfg.apple_configured());
    }

    #[test]
    fn debug_redacts_secrets() {
        let cfg = make_config("http://localhost:3001", "dev", &"ab".repeat(32));
        let debug = format!("{:?}", cfg);
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains(&"ab".repeat(32)));
    }

    #[test]
    #[should_panic(expected = "SSH_MAX_TUNNEL_DURATION_SECS must be greater than 0")]
    fn validate_ssh_runtime_config_rejects_zero_tunnel_duration() {
        let mut cfg = make_config("http://localhost:3001", "dev", &"ab".repeat(32));
        cfg.ssh_max_tunnel_duration_secs = 0;
        cfg.validate_ssh_runtime_config();
    }

    #[test]
    fn validate_key_provider_local() {
        let cfg = make_config("http://localhost:3001", "dev", &"ab".repeat(32));
        cfg.validate_key_provider();
    }

    #[test]
    #[should_panic(expected = "Unsupported KEY_PROVIDER")]
    fn validate_key_provider_unsupported() {
        let mut cfg = make_config("http://localhost:3001", "dev", &"ab".repeat(32));
        cfg.key_provider = "invalid-provider".to_string();
        cfg.validate_key_provider();
    }

    #[test]
    fn warn_if_non_url_issuer_does_not_panic() {
        let mut cfg = make_config("http://localhost:3001", "dev", &"ab".repeat(32));
        cfg.jwt_issuer = "nyxid".to_string();
        cfg.warn_if_non_url_issuer();
        cfg.jwt_issuer = "https://auth.example.com".to_string();
        cfg.warn_if_non_url_issuer();
    }
}

/// Pure startup preflight; activating incompatible writes requires explicit
/// deployment acknowledgement. This does not discover or stop other binaries.
fn contextual_record_mode(
    legacy_reads: Option<&str>,
    enabled: Option<&str>,
    drained: Option<&str>,
) -> Result<(bool, bool), &'static str> {
    let reads = match legacy_reads {
        None | Some("true" | "1") => true,
        Some("false" | "0") => false,
        _ => return Err("ALLOW_LEGACY_RECORD_READS must be true, false, 1 or 0"),
    };
    let writes = match enabled {
        None | Some("false" | "0") => false,
        Some("true" | "1") if matches!(drained, Some("true" | "1")) => true,
        Some("true" | "1") => {
            return Err(
                "CONTEXTUAL_RECORD_WRITES requires CONTEXTUAL_RECORD_WRITERS_DRAINED=true after old readers/writers are stopped",
            );
        }
        _ => return Err("CONTEXTUAL_RECORD_WRITES must be true, false, 1 or 0"),
    };
    if !reads && !writes {
        return Err(
            "ALLOW_LEGACY_RECORD_READS=false requires CONTEXTUAL_RECORD_WRITES=true; compatible writers would produce unreadable records",
        );
    }
    Ok((reads, writes))
}
#[cfg(test)]
mod contextual_cutover_tests {
    #[test]
    fn record_mode_matrix_rejects_unreadable_writes_and_requires_drained_activation() {
        use super::contextual_record_mode as mode;
        assert_eq!(mode(None, None, None), Ok((true, false)));
        for (reads, writes, expected) in [
            ("true", "false", Some((true, false))),
            ("true", "true", Some((true, true))),
            ("false", "true", Some((false, true))),
            ("false", "false", None),
            ("1", "0", Some((true, false))),
            ("1", "1", Some((true, true))),
            ("0", "1", Some((false, true))),
            ("0", "0", None),
        ] {
            let result = mode(Some(reads), Some(writes), Some("true"));
            assert_eq!(result.ok(), expected, "reads={reads}, writes={writes}");
        }
        assert!(mode(Some("false"), None, Some("true")).is_err());
        for reads in ["true", "false"] {
            for drained in [None, Some("false"), Some("0"), Some("invalid")] {
                assert!(mode(Some(reads), Some("true"), drained).is_err());
            }
            assert!(mode(Some(reads), Some("invalid"), Some("true")).is_err());
        }
        assert!(mode(Some("invalid"), Some("true"), Some("true")).is_err());
        assert_eq!(mode(Some("false"), Some("1"), Some("1")), Ok((false, true)));
    }
}

#[cfg(test)]
mod android_app_link_tests {
    #[test]
    fn android_app_link_identity_validation() {
        use super::{parse_android_fingerprints, parse_android_package};
        assert_eq!(parse_android_package(None).unwrap(), None);
        assert_eq!(
            parse_android_package(Some("fun.chronoai.nyxid"))
                .unwrap()
                .as_deref(),
            Some("fun.chronoai.nyxid")
        );
        for invalid in ["package", "a..b", "a.-b", "a.1b", "a.b/path"] {
            assert!(parse_android_package(Some(invalid)).is_err());
        }
        let lower = ["ab"; 32].join(":");
        let fingerprints =
            parse_android_fingerprints(Some(&format!(" {lower},{} ", lower.to_ascii_uppercase())))
                .unwrap();
        assert_eq!(fingerprints, vec![lower.to_ascii_uppercase()]);
        assert!(parse_android_fingerprints(None).unwrap().is_empty());
        for value in [
            format!("{lower},"),
            format!(",{lower}"),
            format!(", {lower}, ,{},", lower.to_ascii_uppercase()),
        ] {
            assert_eq!(
                parse_android_fingerprints(Some(&value)).unwrap(),
                vec![lower.to_ascii_uppercase()]
            );
        }
        assert!(parse_android_fingerprints(Some(", ,,")).unwrap().is_empty());
        for invalid in [
            "AA:BB",
            "aa".repeat(32).as_str(),
            &format!("{}:GG", ["AA"; 31].join(":")),
        ] {
            assert!(parse_android_fingerprints(Some(invalid)).is_err());
        }
    }
}

#[cfg(test)]
mod mobile_app_return_scheme_tests {
    #[test]
    fn mobile_social_redirect_configuration_accepts_canonical_callbacks() {
        let parse = super::parse_mobile_social_redirect_uris;
        let native = "custom-app://auth/social/callback";
        let expo = "exp://127.0.0.1:8081/--/auth/social/callback";
        assert_eq!(
            parse(Some(&format!("{native}, {expo}"))).unwrap(),
            [native, expo]
        );
        for value in [
            "https://auth/social/callback",
            "custom-app://auth/social/callback?",
            "custom-app://user@auth/social/callback",
            "custom-app://auth/social/callback#x",
            "exp://localhost:8081/--/other",
        ] {
            assert!(parse(Some(value)).is_err());
        }
    }

    use super::parse_mobile_app_return_schemes;

    #[test]
    fn mobile_return_schemes_validate_lowercase_custom_schemes() {
        assert_eq!(
            parse_mobile_app_return_schemes(Some(",acme-nyx,,ACME-NYX,")).unwrap(),
            ["acme-nyx"]
        );
        for empty in ["", " ", ", ,,"] {
            assert!(
                parse_mobile_app_return_schemes(Some(empty))
                    .unwrap()
                    .is_empty()
            );
        }
        assert_eq!(
            parse_mobile_app_return_schemes(Some(" acme-nyx,foo+bar,acme-nyx ")).unwrap(),
            ["acme-nyx", "foo+bar"]
        );
        assert!(parse_mobile_app_return_schemes(None).unwrap().is_empty());
        assert!(
            parse_mobile_app_return_schemes(Some(" "))
                .unwrap()
                .is_empty()
        );
        for invalid in [
            "HTTPS",
            "1acme",
            "acme_nyx",
            "https",
            "exp",
            "javascript",
            "acme nyx",
            "abcdefghijklmnopqrstuvwxyzabcdefg",
        ] {
            assert!(
                parse_mobile_app_return_schemes(Some(invalid)).is_err(),
                "{invalid}"
            );
        }
    }
    #[test]
    fn credential_lifetimes_reject_invalid_configuration() {
        for name in [
            "JWT_ACCESS_TTL_SECS",
            "JWT_RELAY_REPLY_TTL_SECS",
            "JWT_RELAY_CALLBACK_TTL_SECS",
            "JWT_RELAY_ACCESS_TTL_SECS",
            "JWT_ASSISTANT_FORWARD_TTL_SECS",
            "SA_TOKEN_TTL_SECS",
        ] {
            for invalid in ["0", "-1", "86401", "9223372036854775807", "invalid"] {
                assert!(
                    std::panic::catch_unwind(|| super::token_lifetime(
                        name,
                        Some(invalid),
                        900,
                        true
                    ))
                    .is_err(),
                    "{name} {invalid}"
                );
            }
            for valid in ["1", "86400"] {
                assert_eq!(
                    super::token_lifetime(name, Some(valid), 900, true),
                    valid.parse::<i64>().unwrap()
                );
            }
            assert_eq!(super::token_lifetime(name, None, 900, true), 900);
            for blank in ["", "  "] {
                assert_eq!(super::token_lifetime(name, Some(blank), 900, true), 900);
            }
            assert_eq!(super::token_lifetime(name, Some(" 900 "), 1, true), 900);
        }
        assert_eq!(
            super::token_lifetime("JWT_REFRESH_TTL_SECS", Some("604800"), 604800, false),
            604800
        );
        for invalid in ["0", "-1", "9223372036854775807", "invalid"] {
            assert!(
                std::panic::catch_unwind(|| super::token_lifetime(
                    "JWT_REFRESH_TTL_SECS",
                    Some(invalid),
                    604800,
                    false
                ))
                .is_err()
            );
        }
    }
}
