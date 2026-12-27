use std::sync::OnceLock;

use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde::Serialize;

use crate::config::AppConfig;
use crate::errors::{AppError, AppResult};

/// TTL for the generated Apple client secret JWT (5 minutes).
/// Apple allows up to 6 months, but we regenerate per-request.
const CLIENT_SECRET_TTL_SECS: i64 = 300;

const APPLE_AUD: &str = "https://appleid.apple.com";

/// Cached encoding key so we only read and parse the .p8 file once.
/// Wrapped in Result to avoid re-attempting failed initialization.
static APPLE_ENCODING_KEY: OnceLock<Result<EncodingKey, String>> = OnceLock::new();

#[derive(Debug, Serialize)]
struct AppleClientSecretClaims {
    iss: String,
    iat: i64,
    exp: i64,
    aud: String,
    sub: String,
}

/// Get or initialize the cached Apple encoding key from the .p8 file.
fn get_encoding_key(key_path: &str) -> AppResult<&'static EncodingKey> {
    let result = APPLE_ENCODING_KEY.get_or_init(|| {
        let pem = match std::fs::read(key_path) {
            Ok(p) => p,
            Err(e) => {
                tracing::error!(path = %key_path, error = %e, "Failed to read Apple private key");
                return Err("Failed to read Apple private key".to_string());
            }
        };

        EncodingKey::from_ec_pem(&pem).map_err(|e| {
            tracing::error!(error = %e, "Failed to parse Apple private key as EC PEM");
            "Failed to parse Apple private key".to_string()
        })
    });

    result
        .as_ref()
        .map_err(|msg| AppError::Internal(msg.clone()))
}

/// Generate an Apple client_secret JWT (ES256-signed).
///
/// The JWT contains:
/// - iss: Apple Team ID
/// - sub: Apple Services ID (client_id)
/// - aud: https://appleid.apple.com
/// - iat/exp: current time + 5 minutes
///
/// Header includes kid (Apple Key ID) and alg (ES256).
/// The .p8 private key is read once and cached for the process lifetime.
pub fn generate_apple_client_secret(config: &AppConfig) -> AppResult<String> {
    let team_id = config.apple_team_id.as_deref().ok_or_else(|| {
        AppError::ExternalProviderNotConfigured(
            "Apple provider not configured (missing APPLE_TEAM_ID)".to_string(),
        )
    })?;
    let client_id = config.apple_client_id.as_deref().ok_or_else(|| {
        AppError::ExternalProviderNotConfigured(
            "Apple provider not configured (missing APPLE_CLIENT_ID)".to_string(),
        )
    })?;
    let key_id = config.apple_key_id.as_deref().ok_or_else(|| {
        AppError::ExternalProviderNotConfigured(
            "Apple provider not configured (missing APPLE_KEY_ID)".to_string(),
        )
    })?;
    let key_path = config.apple_private_key_path.as_deref().ok_or_else(|| {
        AppError::ExternalProviderNotConfigured(
            "Apple provider not configured (missing APPLE_PRIVATE_KEY_PATH)".to_string(),
        )
    })?;

    let encoding_key = get_encoding_key(key_path)?;

    let now = chrono::Utc::now().timestamp();
    let claims = AppleClientSecretClaims {
        iss: team_id.to_string(),
        iat: now,
        exp: now + CLIENT_SECRET_TTL_SECS,
        aud: APPLE_AUD.to_string(),
        sub: client_id.to_string(),
    };

    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some(key_id.to_string());

    encode(&header, &claims, encoding_key).map_err(|e| {
        tracing::error!(error = %e, "Failed to sign Apple client secret JWT");
        AppError::Internal("Failed to generate Apple client secret".to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use serde::Deserialize;
    use uuid::Uuid;

    const TEST_APPLE_P8: &str = "-----BEGIN PRIVATE KEY-----\n\
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg+X37GqD34I6Hski4\n\
OBTYEbs17zyU5fioiG0K2vj9+2qhRANCAASOPZbqdBl6KWu50dBPA6B8Z3htIql2\n\
ci0O2dgc19c2/sLtanU7P2KAzhEo8O0tIc0Dwe/nMqKfue82eGVL3DqM\n\
-----END PRIVATE KEY-----\n";

    #[derive(Debug, Deserialize)]
    struct ParsedClaims {
        iss: String,
        sub: String,
        aud: String,
        iat: i64,
        exp: i64,
    }

    fn make_test_config(private_key_path: Option<String>) -> AppConfig {
        AppConfig {
            crash_reporting: Default::default(),
            port: 3001,
            shutdown_drain_timeout_secs: crate::config::DEFAULT_SHUTDOWN_DRAIN_TIMEOUT_SECS,
            admin_setup_secret_hash: None,
            auth_device_eight_char_codes: false,
            resource_request_proof_enabled: false,
            base_url: "https://auth.example.com".to_string(),
            chrono_probe_url: None,
            invocation_diagnostics_enabled: false,
            frontend_url: "https://app.example.com".to_string(),
            database_url: "mongodb://localhost:27017/nyxid".to_string(),
            database_max_connections: 10,
            database_stall_restart_enabled: true,
            environment: "test".to_string(),
            jwt_private_key_path: "keys/private.pem".to_string(),
            jwt_public_key_path: "keys/public.pem".to_string(),
            jwt_retained_public_key_paths: Vec::new(),
            domain_aliases: Default::default(),
            jwt_issuer: "https://auth.example.com".to_string(),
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
            apple_client_id: Some("com.example.nyxid".to_string()),
            apple_team_id: Some("TEAM123".to_string()),
            apple_key_id: Some("KEY123".to_string()),
            apple_private_key_path: private_key_path,
            smtp_host: None,
            smtp_port: None,
            smtp_username: None,
            smtp_password: None,
            smtp_from_address: None,
            encryption_key: Some("ab".repeat(32)),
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
            chain_verify_interval_secs: 0,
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
            cors_allowed_origins: vec![],
            csrf_trusted_origins: vec![],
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
            channel_media_max_bytes: 20 * 1024 * 1024,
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
            cloud_response_cache_max_entry_bytes: 1024 * 1024,
            cloud_response_cache_max_entries: 256,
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

    fn parse_claims_unverified(jwt: &str) -> ParsedClaims {
        let payload = jwt
            .split('.')
            .nth(1)
            .expect("JWT should have payload segment");
        let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload)
            .expect("payload should be base64url");
        serde_json::from_slice(&decoded).expect("payload should be valid JSON claims")
    }

    #[test]
    fn generate_client_secret_includes_expected_header_and_claims() {
        let key_path = std::env::temp_dir().join(format!("nyxid-apple-{}.p8", Uuid::new_v4()));
        std::fs::write(&key_path, TEST_APPLE_P8).expect("failed to write test key");

        let config = make_test_config(Some(
            key_path
                .to_str()
                .expect("tmp key path should be UTF-8")
                .to_string(),
        ));
        let jwt = generate_apple_client_secret(&config).expect("client secret should generate");

        let header = jsonwebtoken::decode_header(&jwt).expect("header should decode");
        assert_eq!(header.alg, Algorithm::ES256);
        assert_eq!(header.kid.as_deref(), Some("KEY123"));

        let claims = parse_claims_unverified(&jwt);
        assert_eq!(claims.iss, "TEAM123");
        assert_eq!(claims.sub, "com.example.nyxid");
        assert_eq!(claims.aud, APPLE_AUD);
        assert!(claims.exp > claims.iat);
        assert!(claims.exp - claims.iat <= CLIENT_SECRET_TTL_SECS + 1);

        let _ = std::fs::remove_file(key_path);
    }

    #[test]
    fn generate_client_secret_fails_when_key_path_missing() {
        let config = make_test_config(None);
        let err = generate_apple_client_secret(&config).expect_err("missing key path should fail");
        assert!(matches!(err, AppError::ExternalProviderNotConfigured(_)));
    }

    #[test]
    fn generate_client_secret_fails_when_required_apple_config_is_missing() {
        let mut config = make_test_config(Some("/unused/key.p8".to_string()));
        config.apple_team_id = None;
        let err =
            generate_apple_client_secret(&config).expect_err("missing team id should fail first");
        assert!(
            matches!(err, AppError::ExternalProviderNotConfigured(message) if message.contains("APPLE_TEAM_ID"))
        );

        let mut config = make_test_config(Some("/unused/key.p8".to_string()));
        config.apple_client_id = None;
        let err = generate_apple_client_secret(&config)
            .expect_err("missing client id should fail before key read");
        assert!(
            matches!(err, AppError::ExternalProviderNotConfigured(message) if message.contains("APPLE_CLIENT_ID"))
        );

        let mut config = make_test_config(Some("/unused/key.p8".to_string()));
        config.apple_key_id = None;
        let err = generate_apple_client_secret(&config)
            .expect_err("missing key id should fail before key read");
        assert!(
            matches!(err, AppError::ExternalProviderNotConfigured(message) if message.contains("APPLE_KEY_ID"))
        );
    }
}
