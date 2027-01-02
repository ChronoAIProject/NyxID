use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::bson_datetime;

pub const COLLECTION_NAME: &str = "oauth_states";

#[derive(Clone, Serialize, Deserialize)]
pub struct PendingOAuthCallback {
    pub id: String,
    pub encrypted_code: String,
    /// Unmarked persisted callbacks use the contextual v3 format.
    #[serde(default = "pending_callback_context_version")]
    pub context_version: i32,
    /// Normalized RFC 6749 error; no provider-controlled description is retained.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_error: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expires_at: DateTime<Utc>,
}

fn pending_callback_context_version() -> i32 {
    3
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ImageConsent {
    pub service_id: String,
    pub key_id: String,
    pub credential_epoch: i64,
    pub key_updated_ms: i64,
    pub client_fingerprint: String,
    pub account_fingerprint: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct OAuthState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_consent: Option<ImageConsent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apex_issuing_app: Option<super::user_api_key::OAuthIssuingApp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apex_revision: Option<i64>,
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_context: Option<crate::models::service_change_event::HistoryContext>,
    pub provider_config_id: String,
    /// Absent for device flows and launches from older replicas.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_proof_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_callback: Option<PendingOAuthCallback>,
    pub code_verifier: Option<String>,
    /// Outbound provider authorization parameter; independent of popup correlation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_nonce: Option<String>,
    /// Encrypted device_auth_id (OpenAI) or device_code (RFC 8628) for polling
    #[serde(default)]
    pub device_code_encrypted: Option<String>,
    /// Encrypted user_code needed for OpenAI-style device code polling
    #[serde(default)]
    pub user_code_encrypted: Option<String>,
    /// Polling interval in seconds for device code flow
    #[serde(default)]
    pub poll_interval: Option<i32>,
    /// Last time the upstream device token endpoint was contacted.
    #[serde(default, with = "bson_datetime::optional")]
    pub last_polled_at: Option<DateTime<Utc>>,
    /// When an admin initiates a flow on behalf of a service account,
    /// this holds the SA ID. Tokens are stored under this ID instead of user_id.
    #[serde(default)]
    pub target_user_id: Option<String>,
    /// If the flow was initiated with user-provided OAuth app credentials,
    /// this records the credential owner's user ID so later steps keep using
    /// the same OAuth client even if provider config changes.
    #[serde(default)]
    pub credential_user_id: Option<String>,
    /// The `UserProviderToken.connection_id` (and matching
    /// `UserApiKey.connection_id`) this OAuth flow will write to on
    /// callback. Set when the flow is initiated for a fresh "add" so the
    /// callback's token write is scoped to one connection instead of
    /// every token under `(user, provider)`. `None` only for legacy
    /// states created before the multi-connection rollout — those fall
    /// back to the old `(user, provider)` write scope.
    #[serde(default)]
    pub connection_id: Option<String>,
    /// Hosted connect link completed after this OAuth state writes an active
    /// token. Set only by the connect-link completion flow.
    #[serde(default)]
    pub connect_link_id: Option<String>,
    /// Custom frontend redirect path after OAuth callback completes.
    /// e.g., "/admin/service-accounts/{sa_id}" for admin flows.
    #[serde(default)]
    pub redirect_path: Option<String>,
    /// Mobile destination for a service authorization result; never contains credentials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_return_uri: Option<String>,
    /// NyxID-owned wire token for the surface that initiated this flow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow_kind: Option<String>,
    /// Per-attempt UUID used to correlate and generation-guard popup flows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_nonce: Option<String>,
    /// Atomic-claim flag set by `handle_oauth_callback` when it begins the
    /// token exchange. Replaces the previous `find_one_and_delete` claim
    /// pattern: keeping the row alive (just marked consumed) during the
    /// in-flight token-exchange window prevents
    /// `reconcile_pending_oauth_placeholder`'s "no live OAuth state ⇒
    /// abandoned ⇒ fail placeholder" inference from racing the in-progress
    /// token insertion (issue #653). The row is deleted only AFTER the
    /// callback finishes (success or recorded failure), or expires
    /// naturally via `expires_at`.
    #[serde(default)]
    pub consumed: bool,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expires_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_name() {
        assert_eq!(COLLECTION_NAME, "oauth_states");
    }

    #[test]
    fn bson_roundtrip() {
        let state = OAuthState {
            image_consent: None,
            apex_issuing_app: None,
            apex_revision: None,
            history_context: None,
            launch_proof_hash: None,
            pending_callback: None,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            provider_config_id: uuid::Uuid::new_v4().to_string(),
            code_verifier: Some("verifier123".to_string()),
            device_code_encrypted: None,
            user_code_encrypted: None,
            poll_interval: None,
            last_polled_at: None,
            target_user_id: None,
            credential_user_id: None,
            redirect_path: None,
            app_return_uri: None,
            flow_kind: Some("cc".to_string()),
            attempt_nonce: Some(uuid::Uuid::new_v4().to_string()),
            connection_id: None,
            connect_link_id: None,
            authorization_nonce: Some("provider-nonce".to_string()),
            consumed: false,
            expires_at: Utc::now(),
            created_at: Utc::now(),
        };
        let doc = bson::to_document(&state).expect("serialize");
        let restored: OAuthState = bson::from_document(doc).expect("deserialize");
        assert_eq!(state.id, restored.id);
        assert_eq!(
            restored.authorization_nonce.as_deref(),
            Some("provider-nonce")
        );
        assert_ne!(restored.authorization_nonce, restored.attempt_nonce);
        assert_eq!(state.code_verifier, restored.code_verifier);
        assert!(restored.target_user_id.is_none());
        assert!(restored.credential_user_id.is_none());
        assert!(restored.redirect_path.is_none());
        assert_eq!(restored.flow_kind.as_deref(), Some("cc"));
        assert!(restored.attempt_nonce.is_some());
    }

    #[test]
    fn bson_roundtrip_device_code_flow() {
        let state = OAuthState {
            image_consent: None,
            apex_issuing_app: None,
            apex_revision: None,
            history_context: None,
            launch_proof_hash: None,
            pending_callback: None,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            provider_config_id: uuid::Uuid::new_v4().to_string(),
            code_verifier: None,
            device_code_encrypted: Some("encrypted_device_code".to_string()),
            user_code_encrypted: Some("encrypted_user_code".to_string()),
            poll_interval: Some(5),
            last_polled_at: None,
            target_user_id: None,
            credential_user_id: Some(uuid::Uuid::new_v4().to_string()),
            redirect_path: None,
            app_return_uri: None,
            flow_kind: None,
            attempt_nonce: None,
            connection_id: None,
            connect_link_id: None,
            authorization_nonce: None,
            consumed: false,
            expires_at: Utc::now(),
            created_at: Utc::now(),
        };
        let doc = bson::to_document(&state).expect("serialize");
        let restored: OAuthState = bson::from_document(doc).expect("deserialize");
        assert_eq!(restored.poll_interval, Some(5));
        assert!(restored.device_code_encrypted.is_some());
        assert!(restored.credential_user_id.is_some());
    }

    #[test]
    fn bson_roundtrip_on_behalf_of() {
        let sa_id = uuid::Uuid::new_v4().to_string();
        let redirect = "/admin/service-accounts/some-sa-id".to_string();
        let state = OAuthState {
            image_consent: None,
            apex_issuing_app: None,
            apex_revision: None,
            history_context: None,
            launch_proof_hash: None,
            pending_callback: None,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            provider_config_id: uuid::Uuid::new_v4().to_string(),
            code_verifier: Some("verifier456".to_string()),
            device_code_encrypted: None,
            user_code_encrypted: None,
            poll_interval: None,
            last_polled_at: None,
            target_user_id: Some(sa_id.clone()),
            credential_user_id: Some(uuid::Uuid::new_v4().to_string()),
            redirect_path: Some(redirect.clone()),
            app_return_uri: None,
            flow_kind: None,
            attempt_nonce: None,
            connection_id: None,
            connect_link_id: None,
            authorization_nonce: None,
            consumed: false,
            expires_at: Utc::now(),
            created_at: Utc::now(),
        };
        let doc = bson::to_document(&state).expect("serialize");
        let restored: OAuthState = bson::from_document(doc).expect("deserialize");
        assert_eq!(restored.target_user_id, Some(sa_id));
        assert_eq!(restored.redirect_path, Some(redirect));
        assert!(restored.credential_user_id.is_some());
    }

    #[test]
    fn bson_backward_compat_missing_new_fields() {
        // Simulate a document from before the new fields were added
        let doc = bson::doc! {
            "_id": "state-123",
            "user_id": "user-456",
            "provider_config_id": "prov-789",
            "expires_at": bson::DateTime::from_chrono(Utc::now()),
            "created_at": bson::DateTime::from_chrono(Utc::now()),
        };
        let restored: OAuthState = bson::from_document(doc).expect("deserialize");
        assert!(restored.target_user_id.is_none());
        assert!(restored.credential_user_id.is_none());
        assert!(restored.redirect_path.is_none());
        assert!(restored.code_verifier.is_none());
        // `consumed` defaults to false on legacy documents that predate
        // the field — the in-flight-callback race fix in `handle_oauth_
        // callback` tolerates either shape.
        assert!(!restored.consumed);
        // Pre-multi-connection states have no `connection_id`; the
        // callback path treats `None` as "use the legacy
        // (user, provider) write scope".
        assert!(restored.connection_id.is_none());
        assert!(restored.connect_link_id.is_none());
        assert!(restored.flow_kind.is_none());
        assert!(restored.attempt_nonce.is_none());
        assert!(restored.authorization_nonce.is_none());

        let reserialized = bson::to_document(&restored).expect("reserialize legacy document");
        assert!(!reserialized.contains_key("flow_kind"));
        assert!(!reserialized.contains_key("attempt_nonce"));
        assert!(!reserialized.contains_key("authorization_nonce"));
    }
}

crate::errors::redacted_debug!(OAuthState);
