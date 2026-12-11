use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::bson_datetime;

pub const COLLECTION_NAME: &str = "user_api_keys";

/// App actually used by a successful OAuth exchange or refresh. This is
/// descriptive metadata; `credential_source` remains the routing choice.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OAuthAppObservation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuing_app: Option<OAuthIssuingApp>,
    pub source: String,
    pub credential_epoch: i64,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub observed_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct OAuthIssuingApp {
    pub configuration_revision: i64,
    #[serde(default)]
    pub catalog_service_id: Option<String>,
    pub provider_config_id: String,
    pub client_fingerprint: String,
    pub environment: super::provider_config::ApexEnvironment,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct UserApiKey {
    /// Explicit field storage dispatch. Missing entries use the documented
    /// legacy decoder only while trusted legacy reads remain enabled.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub secret_context_versions: std::collections::BTreeMap<String, u8>,
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub label: String,

    /// "api_key" | "oauth2" | "bearer" | "basic" | "node_managed" | "ssh_certificate"
    pub credential_type: String,

    // --- Primary credential (encrypted) ---
    /// For api_key/bearer/basic: the raw credential
    #[serde(default, with = "crate::models::bson_bytes::optional")]
    pub credential_encrypted: Option<Vec<u8>>,

    // --- OAuth2 tokens (encrypted) ---
    #[serde(default, with = "crate::models::bson_bytes::optional")]
    pub access_token_encrypted: Option<Vec<u8>>,
    #[serde(default, with = "crate::models::bson_bytes::optional")]
    pub refresh_token_encrypted: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_scopes: Option<String>,
    #[serde(default, with = "bson_datetime::optional")]
    pub expires_at: Option<DateTime<Utc>>,

    /// Optional: link to ProviderConfig for OAuth refresh
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_config_id: Option<String>,
    /// Optional: which `UserProviderToken.connection_id` this key is bound to.
    /// `None` for non-OAuth keys (api_key/bearer/basic/ssh_certificate/
    /// node_managed) and for pre-migration OAuth rows. After backfill, all
    /// OAuth-backed keys have a `connection_id` so token sync can scope by
    /// connection rather than by `(user_id, provider_config_id)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    /// Current chat-popup OAuth attempt allowed to mutate this connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_attempt_nonce: Option<String>,

    // --- User-owned OAuth app credentials (merged from UserProviderCredentials) ---
    #[serde(default, with = "crate::models::bson_bytes::optional")]
    pub user_oauth_client_id_encrypted: Option<Vec<u8>>,
    #[serde(default, with = "crate::models::bson_bytes::optional")]
    pub user_oauth_client_secret_encrypted: Option<Vec<u8>>,

    /// Which OAuth client authorizes this connection, set at creation and
    /// authoritative for initiation/reconnect/refresh:
    /// - `"platform"` -- NyxID's shared OAuth app; resolution MUST use the
    ///   provider's current (centrally-rotatable) credentials and MUST NOT
    ///   fall through to the user's own BYO credentials.
    /// - `"byo"` -- the user's own OAuth app; creds are embedded on this row.
    /// - `None` -- legacy/pre-feature row; resolution keeps the historical
    ///   `credential_mode`-based precedence.
    ///
    /// This makes the managed-vs-BYO choice durable so a user with legacy
    /// provider-level BYO credentials who picked "NyxID managed" is not
    /// silently routed through their own app (and reconnect can't flip it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_source: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_app_observation: Option<OAuthAppObservation>,

    /// "active" | "expired" | "revoked" | "failed" | "refresh_failed" | "pending_auth"
    pub status: String,
    #[serde(default, with = "bson_datetime::optional")]
    pub last_used_at: Option<DateTime<Utc>>,
    /// When a fresh OAuth authorization last wrote a token onto this
    /// connection (set by `write_oauth_tokens_to_key`, NOT by token refresh).
    /// The manage-scopes re-auth flow uses this as its completion signal: an
    /// already-active connection's re-auth is "done" when this advances past
    /// the value captured at re-auth start — robust even when the granted
    /// scopes don't change (provider ignored a removal, user re-auth'd with
    /// the same set, etc.). NyxID#917 follow-up.
    #[serde(default, with = "bson_datetime::optional")]
    pub last_authorized_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,

    /// Source tracking for migration: "migration_provider_token" | "migration_connection" | "user_created"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Original record ID from migration (for idempotency)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,

    /// Monotonic epoch bumped only on user-initiated credential-material
    /// replacement. Not bumped on background or lazy OAuth token refresh.
    /// Legacy rows without the field deserialize as `1`.
    #[serde(default = "default_credential_epoch")]
    pub credential_epoch: i64,

    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
}

pub fn default_credential_epoch() -> i64 {
    1
}

impl std::fmt::Debug for UserApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserApiKey")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("credential_type", &self.credential_type)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_name() {
        assert_eq!(COLLECTION_NAME, "user_api_keys");
    }

    #[test]
    fn bson_roundtrip_api_key() {
        let key = UserApiKey {
            secret_context_versions: Default::default(),
            oauth_app_observation: None,
            credential_source: None,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            label: "Production Key".to_string(),
            credential_type: "api_key".to_string(),
            credential_encrypted: Some(vec![1, 2, 3]),
            access_token_encrypted: None,
            refresh_token_encrypted: None,
            token_scopes: None,
            expires_at: None,
            provider_config_id: None,
            connection_id: None,
            oauth_attempt_nonce: None,
            user_oauth_client_id_encrypted: None,
            user_oauth_client_secret_encrypted: None,
            status: "active".to_string(),
            last_used_at: None,
            last_authorized_at: None,
            error_message: None,
            source: Some("user_created".to_string()),
            source_id: None,
            credential_epoch: 1,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let doc = bson::to_document(&key).expect("serialize");
        let restored: UserApiKey = bson::from_document(doc).expect("deserialize");
        assert_eq!(key.id, restored.id);
        assert_eq!(key.credential_type, restored.credential_type);
        assert_eq!(key.status, restored.status);
        assert!(restored.connection_id.is_none());
        assert_eq!(restored.credential_epoch, 1);
    }

    #[test]
    fn missing_credential_epoch_defaults_to_one() {
        let key = UserApiKey {
            secret_context_versions: Default::default(),
            oauth_app_observation: None,
            credential_source: None,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            label: "Legacy".to_string(),
            credential_type: "api_key".to_string(),
            credential_encrypted: Some(vec![1]),
            access_token_encrypted: None,
            refresh_token_encrypted: None,
            token_scopes: None,
            expires_at: None,
            provider_config_id: None,
            connection_id: None,
            oauth_attempt_nonce: None,
            user_oauth_client_id_encrypted: None,
            user_oauth_client_secret_encrypted: None,
            status: "active".to_string(),
            last_used_at: None,
            last_authorized_at: None,
            error_message: None,
            source: None,
            source_id: None,
            credential_epoch: 1,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let mut doc = bson::to_document(&key).expect("serialize");
        doc.remove("credential_epoch");
        let restored: UserApiKey = bson::from_document(doc).expect("deserialize legacy key");
        assert_eq!(restored.credential_epoch, 1);
    }

    #[test]
    fn bson_roundtrip_oauth2() {
        let conn_id = uuid::Uuid::new_v4().to_string();
        let key = UserApiKey {
            secret_context_versions: Default::default(),
            oauth_app_observation: None,
            credential_source: None,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            label: "GitHub OAuth".to_string(),
            credential_type: "oauth2".to_string(),
            credential_encrypted: None,
            access_token_encrypted: Some(vec![4, 5, 6]),
            refresh_token_encrypted: Some(vec![7, 8, 9]),
            token_scopes: Some("repo read:user".to_string()),
            expires_at: Some(Utc::now()),
            provider_config_id: Some("github-provider-id".to_string()),
            connection_id: Some(conn_id.clone()),
            oauth_attempt_nonce: None,
            user_oauth_client_id_encrypted: Some(vec![10, 11]),
            user_oauth_client_secret_encrypted: Some(vec![12, 13]),
            status: "active".to_string(),
            last_used_at: Some(Utc::now()),
            last_authorized_at: None,
            error_message: None,
            source: Some("migration_provider_token".to_string()),
            source_id: Some("old-token-id".to_string()),
            credential_epoch: 1,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let doc = bson::to_document(&key).expect("serialize");
        let restored: UserApiKey = bson::from_document(doc).expect("deserialize");
        assert_eq!(key.id, restored.id);
        assert_eq!(restored.credential_type, "oauth2");
        assert!(restored.access_token_encrypted.is_some());
        assert!(restored.refresh_token_encrypted.is_some());
        assert!(restored.token_scopes.is_some());
        assert!(restored.expires_at.is_some());
        assert_eq!(restored.source.as_deref(), Some("migration_provider_token"));
        assert_eq!(restored.source_id.as_deref(), Some("old-token-id"));
        assert_eq!(restored.connection_id.as_deref(), Some(conn_id.as_str()));
    }

    #[test]
    fn bson_backward_compat_missing_connection_id() {
        // Pre-migration documents have no `connection_id` field at all.
        // The deserializer must tolerate the missing field so a freshly
        // deployed backend can read existing rows before the backfill
        // migration runs.
        let doc = bson::doc! {
            "_id": uuid::Uuid::new_v4().to_string(),
            "user_id": uuid::Uuid::new_v4().to_string(),
            "label": "Pre-migration OAuth Key",
            "credential_type": "oauth2",
            "status": "active",
            "provider_config_id": "github-provider-id",
            "created_at": bson::DateTime::from_chrono(Utc::now()),
            "updated_at": bson::DateTime::from_chrono(Utc::now()),
        };
        let restored: UserApiKey = bson::from_document(doc).expect("deserialize");
        assert!(restored.connection_id.is_none());
        assert!(restored.oauth_attempt_nonce.is_none());
        let reserialized = bson::to_document(&restored).expect("reserialize legacy document");
        assert!(!reserialized.contains_key("oauth_attempt_nonce"));
    }
}
