use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit},
};
use async_trait::async_trait;
use rand::RngCore;
use zeroize::Zeroizing;

use crate::config::AppConfig;
use crate::errors::AppError;

use super::key_provider::{KeyProvider, WrappedKey, derive_key_id};

/// Nonce size for AES-256-GCM (96 bits / 12 bytes).
const NONCE_SIZE: usize = 12;

/// Local key provider that wraps/unwraps DEKs using in-process AES-256-GCM keys.
///
/// Key material is stored in-process using `Zeroizing` wrappers so it is
/// scrubbed from memory when the provider is dropped. Each key is identified
/// by a stable version string derived from the first byte of its SHA-256 hash.
pub struct LocalKeyProvider {
    current: Zeroizing<[u8; 32]>,
    current_id: u8,
    previous: Option<Zeroizing<[u8; 32]>>,
    previous_id: Option<u8>,
}

impl std::fmt::Debug for LocalKeyProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalKeyProvider")
            .field("current", &"[REDACTED]")
            .field(
                "previous",
                if self.previous.is_some() {
                    &"Some([REDACTED])"
                } else {
                    &"None"
                },
            )
            .finish()
    }
}

impl LocalKeyProvider {
    /// Create a new provider from raw 32-byte keys.
    pub fn new(current: [u8; 32], previous: Option<[u8; 32]>) -> Self {
        let current_id = derive_key_id(&current);
        let previous = previous.filter(|prev| prev != &current);

        let (previous_z, previous_id) = match previous {
            Some(prev) => {
                let prev_id = derive_key_id(&prev);
                if current_id == prev_id {
                    panic!(
                        "ENCRYPTION_KEY and ENCRYPTION_KEY_PREVIOUS produce the same key id; configure distinct noncolliding keys"
                    );
                }
                (Some(Zeroizing::new(prev)), Some(prev_id))
            }
            None => (None, None),
        };

        Self {
            current: Zeroizing::new(current),
            current_id,
            previous: previous_z,
            previous_id,
        }
    }

    /// Build a provider from application config, parsing hex-encoded keys.
    pub fn from_config(config: &AppConfig) -> Self {
        let current_hex = config
            .encryption_key
            .as_deref()
            .expect("ENCRYPTION_KEY must be set when KEY_PROVIDER=local");
        let mut current_bytes = Zeroizing::new([0u8; 32]);
        hex::decode_to_slice(current_hex, current_bytes.as_mut())
            .unwrap_or_else(|_| panic!("ENCRYPTION_KEY must be exactly 32 hexadecimal bytes"));

        let previous_bytes: Option<Zeroizing<[u8; 32]>> = config
            .encryption_key_previous
            .as_ref()
            .filter(|prev| prev.as_str() != current_hex)
            .map(|hex_str| {
                let mut bytes = Zeroizing::new([0u8; 32]);
                hex::decode_to_slice(hex_str, bytes.as_mut()).unwrap_or_else(|_| {
                    panic!("ENCRYPTION_KEY_PREVIOUS must be exactly 32 hexadecimal bytes")
                });
                bytes
            });

        Self::new(*current_bytes, previous_bytes.map(|z| *z))
    }
}

#[async_trait]
impl KeyProvider for LocalKeyProvider {
    fn key_version_retirement_evidence(&self) -> super::key_provider::KeyVersionRetirementEvidence {
        super::key_provider::KeyVersionRetirementEvidence::ExactCurrentVersion
    }
    async fn wrap_dek(&self, plaintext_dek: &[u8]) -> Result<WrappedKey, AppError> {
        let cipher = Aes256Gcm::new_from_slice(self.current.as_ref())
            .map_err(|e| AppError::Internal(format!("Failed to create KEK cipher: {e}")))?;

        let mut nonce_bytes = [0u8; NONCE_SIZE];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);

        let encrypted = cipher
            .encrypt(nonce, plaintext_dek)
            .map_err(|e| AppError::Internal(format!("AES DEK wrapping failed: {e}")))?;

        // ciphertext = nonce(12) || encrypted_dek(32) || tag(16) = 60 bytes
        let mut ciphertext = Vec::with_capacity(NONCE_SIZE + encrypted.len());
        ciphertext.extend_from_slice(&nonce_bytes);
        ciphertext.extend_from_slice(&encrypted);

        Ok(WrappedKey {
            key_id: self.current_id,
            ciphertext: Zeroizing::new(ciphertext),
        })
    }

    async fn unwrap_dek(&self, wrapped: &WrappedKey) -> Result<Zeroizing<Vec<u8>>, AppError> {
        // Find the matching key for the version
        let key = if wrapped.key_id == self.current_id {
            &self.current
        } else if self.previous_id == Some(wrapped.key_id) {
            self.previous.as_ref().ok_or_else(|| {
                AppError::Internal("Previous key id matched but key is missing".to_string())
            })?
        } else {
            return Err(AppError::Internal(
                "No key available for key id".to_string(),
            ));
        };

        if wrapped.ciphertext.len() < NONCE_SIZE {
            return Err(AppError::Internal(
                "Wrapped DEK ciphertext too short".to_string(),
            ));
        }

        let (nonce_bytes, encrypted) = wrapped.ciphertext.split_at(NONCE_SIZE);
        let nonce = Nonce::from_slice(nonce_bytes);

        let cipher = Aes256Gcm::new_from_slice(key.as_ref())
            .map_err(|e| AppError::Internal(format!("Failed to create KEK cipher: {e}")))?;

        cipher
            .decrypt(nonce, encrypted)
            .map(Zeroizing::new)
            .map_err(|e| AppError::Internal(format!("DEK unwrap failed: {e}")))
    }

    async fn unwrap_for_observation(
        &self,
        wrapped: &WrappedKey,
    ) -> Result<super::key_provider::Unwrapped, AppError> {
        use super::record_field::authenticated::{LogicalKey, Slot};
        let dek = self.unwrap_dek(wrapped).await?;
        let slot = if wrapped.key_id == self.current_id {
            Slot::Current
        } else {
            Slot::Previous
        };
        Ok(super::key_provider::Unwrapped {
            dek,
            key: Some((slot, LogicalKey::Local)),
        })
    }

    fn current_key_id(&self) -> u8 {
        self.current_id
    }

    fn has_key_id(&self, key_id: u8) -> bool {
        key_id == self.current_id || self.previous_id == Some(key_id)
    }

    fn has_previous_key(&self) -> bool {
        self.previous.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_key_a() -> [u8; 32] {
        [0xAAu8; 32]
    }

    fn test_key_b() -> [u8; 32] {
        [0xBBu8; 32]
    }

    #[tokio::test]
    async fn roundtrip_wrap_unwrap() {
        let provider = LocalKeyProvider::new(test_key_a(), None);
        let dek = [0x42u8; 32];

        let wrapped = provider.wrap_dek(&dek).await.unwrap();
        assert_eq!(wrapped.key_id, provider.current_key_id());

        let unwrapped = provider.unwrap_dek(&wrapped).await.unwrap();
        assert_eq!(unwrapped.as_slice(), &dek);
    }

    #[tokio::test]
    async fn different_ciphertext_on_same_dek() {
        let provider = LocalKeyProvider::new(test_key_a(), None);
        let dek = [0x42u8; 32];

        let wrapped1 = provider.wrap_dek(&dek).await.unwrap();
        let wrapped2 = provider.wrap_dek(&dek).await.unwrap();

        // Different nonces produce different ciphertexts
        assert_ne!(wrapped1.ciphertext, wrapped2.ciphertext);

        // Both unwrap to same DEK
        assert_eq!(
            provider.unwrap_dek(&wrapped1).await.unwrap().as_slice(),
            &dek
        );
        assert_eq!(
            provider.unwrap_dek(&wrapped2).await.unwrap().as_slice(),
            &dek
        );
    }

    #[tokio::test]
    async fn wrong_version_fails() {
        let provider = LocalKeyProvider::new(test_key_a(), None);
        let dek = [0x42u8; 32];

        let mut wrapped = provider.wrap_dek(&dek).await.unwrap();
        wrapped.key_id = 0xFF; // nonexistent key id

        assert!(provider.unwrap_dek(&wrapped).await.is_err());
    }

    #[tokio::test]
    async fn previous_key_unwrap() {
        let provider = LocalKeyProvider::new(test_key_b(), Some(test_key_a()));
        let dek = [0x42u8; 32];

        // Wrap with key A (simulate old data)
        let provider_a = LocalKeyProvider::new(test_key_a(), None);
        let wrapped = provider_a.wrap_dek(&dek).await.unwrap();

        // Unwrap with provider that has key A as previous
        let unwrapped = provider.unwrap_dek(&wrapped).await.unwrap();
        assert_eq!(unwrapped.as_slice(), &dek);
    }

    #[test]
    fn has_previous_version_flag() {
        let no_prev = LocalKeyProvider::new(test_key_a(), None);
        assert!(!no_prev.has_previous_key());

        let with_prev = LocalKeyProvider::new(test_key_a(), Some(test_key_b()));
        assert!(with_prev.has_previous_key());
    }

    #[test]
    fn debug_redacts_keys() {
        let provider = LocalKeyProvider::new(test_key_a(), Some(test_key_b()));
        let debug_str = format!("{:?}", provider);

        assert!(debug_str.contains("REDACTED"));
        assert!(!debug_str.contains("aa"));
        assert!(!debug_str.contains("bb"));
    }

    #[tokio::test]
    async fn from_config_builds_correctly() {
        let config = crate::config::AppConfig {
            crash_reporting: Default::default(),
            port: 3001,
            shutdown_drain_timeout_secs: crate::config::DEFAULT_SHUTDOWN_DRAIN_TIMEOUT_SECS,
            admin_setup_secret_hash: None,
            auth_device_eight_char_codes: false,
            resource_request_proof_enabled: false,
            base_url: "http://localhost:3001".to_string(),
            chrono_probe_url: None,
            invocation_diagnostics_enabled: false,
            frontend_url: "http://localhost:3000".to_string(),
            database_url: "mongodb://localhost:27017/nyxid".to_string(),
            database_max_connections: 10,
            database_stall_restart_enabled: true,
            environment: "test".to_string(),
            jwt_private_key_path: "keys/private.pem".to_string(),
            jwt_public_key_path: "keys/public.pem".to_string(),
            jwt_retained_public_key_paths: Vec::new(),
            domain_aliases: Default::default(),
            jwt_issuer: "http://localhost:3001".to_string(),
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
            encryption_key: Some("aa".repeat(32)),
            encryption_key_previous: Some("bb".repeat(32)),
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
        };

        let provider = LocalKeyProvider::from_config(&config);
        assert!(provider.has_previous_key());

        // Verify roundtrip works
        let dek = [0x42u8; 32];
        let wrapped = provider.wrap_dek(&dek).await.unwrap();
        let unwrapped = provider.unwrap_dek(&wrapped).await.unwrap();
        assert_eq!(unwrapped.as_slice(), &dek);
    }

    #[tokio::test]
    async fn wrapped_dek_size() {
        let provider = LocalKeyProvider::new(test_key_a(), None);
        let dek = [0x42u8; 32];

        let wrapped = provider.wrap_dek(&dek).await.unwrap();
        // nonce(12) + encrypted_dek(32) + tag(16) = 60 bytes
        assert_eq!(wrapped.ciphertext.len(), 60);
    }

    #[test]
    fn same_previous_key_is_ignored() {
        let provider = LocalKeyProvider::new(test_key_a(), Some(test_key_a()));
        assert!(!provider.has_previous_key());
    }

    #[test]
    #[should_panic(expected = "same key id")]
    fn key_id_collision_panics() {
        // Brute-force two 32-byte keys with the same SHA-256 first byte.
        use super::super::key_provider::derive_key_id;
        let base = test_key_a();
        let base_id = derive_key_id(&base);

        let mut colliding = [0u8; 32];
        for i in 0u32.. {
            colliding[..4].copy_from_slice(&i.to_le_bytes());
            if derive_key_id(&colliding) == base_id && colliding != base {
                break;
            }
        }
        // This should panic with the collision message
        LocalKeyProvider::new(base, Some(colliding));
    }
}
