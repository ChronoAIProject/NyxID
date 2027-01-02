use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::bson_datetime;

pub const COLLECTION_NAME: &str = "api_keys";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyPurpose {
    #[default]
    General,
    ScheduledInvocation,
    PermissionBound,
    /// Server-issued, session-bound public runtime capability. Never a general key.
    PublicNyxbot,
    /// Dedicated primary transport capability; accepted only by shared entry ingress.
    SharedEntryTransport,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientOwnership {
    pub client_id: String,
    pub slot: String,
    pub attempt: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predecessor_id: Option<String>,
    pub idempotency_hash: String,
    #[serde(default, with = "bson_datetime::optional")]
    pub confirmed_at: Option<DateTime<Utc>>,
    #[serde(
        default,
        with = "bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub issued_at: Option<DateTime<Utc>>,
    /// Only predecessors in the overlap have a retirement deadline.
    #[serde(
        default,
        with = "bson_datetime::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub retire_at: Option<DateTime<Utc>>,
    #[serde(default, with = "bson_datetime::optional")]
    pub ended_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiKey {
    /// Issued only through the confidential client's key endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_ownership: Option<ClientOwnership>,
    /// Reader-only native policy indirection; issuance/enforcement is a later step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_policy_id: Option<String>,
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub name: String,
    /// First 8+ characters of the key, used for identification in the UI
    pub key_prefix: String,
    /// SHA-256 hash of the full API key
    pub key_hash: String,
    pub scopes: String,
    #[serde(default, with = "bson_datetime::optional")]
    pub last_used_at: Option<DateTime<Utc>>,
    #[serde(default, with = "bson_datetime::optional")]
    pub expires_at: Option<DateTime<Utc>>,
    pub is_active: bool,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,

    /// Immutable lineage edge for a rotated successor. Directly-created and
    /// legacy keys have no predecessor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation_predecessor_id: Option<String>,

    /// Authoritative monotonic version for this key row. Legacy rows without
    /// the field deserialize as zero; every newly-created key starts at one.
    #[serde(default)]
    pub state_version: i64,

    /// Sticky server-owned discovery hint, set with the first Machine grant.
    /// Never grants execution authority. New and rotated keys start false.
    #[serde(default)]
    pub machine_external_grants_present: bool,

    /// Authoritative timestamp of the latest committed mutation. Legacy rows
    /// without the field deserialize as `None`.
    #[serde(default, with = "bson_datetime::optional")]
    pub updated_at: Option<DateTime<Utc>>,

    // --- Service Scope (absorbed from AgentGroup) ---
    /// Optional description of what this key is used for
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// List of UserService IDs this key can access via proxy.
    /// Only checked when `allow_all_services` is false.
    #[serde(default)]
    pub allowed_service_ids: Vec<String>,

    /// Platform-provided catalog services (DownstreamService IDs) an assistant
    /// chat key may call after the owner allowed them from a chat card. Only
    /// assistant chat keys hold entries; ignored when `allow_all_services`.
    #[serde(default)]
    pub allowed_platform_service_ids: Vec<String>,
    /// Server-owned specialist owner binding; keys still belong to the acting person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_agent_owner_id: Option<String>,
    #[serde(default)]
    pub assistant_group_id: Option<String>,
    /// Server-only mirror of specialist operation authority.
    #[serde(default)]
    pub assistant_operation_scopes: super::agent_operation_scope::OperationScopes,

    /// List of Node IDs this key can route through.
    /// Only checked when `allow_all_nodes` is false.
    #[serde(default)]
    pub allowed_node_ids: Vec<String>,

    /// If true, key can access ALL of the user's external services.
    /// Default: true (backward compatible -- existing keys have no restrictions).
    #[serde(default = "default_true")]
    pub allow_all_services: bool,
    /// Also grant active auto-provisioned services owned by this key owner.
    /// Applies only when allow_all_services is false; legacy rows opt out.
    #[serde(default)]
    pub allow_auto_connected_services: bool,

    /// If true, key can route through ALL of the user's nodes.
    /// Default: true (backward compatible).
    #[serde(default = "default_true")]
    pub allow_all_nodes: bool,

    /// Per-agent rate limit override: max requests per second.
    /// When set, this key gets its own rate limit bucket.
    /// When None, falls back to user-level rate limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_per_second: Option<u32>,

    /// Per-agent burst capacity override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_burst: Option<u32>,

    /// Platform label for this key (e.g. "claude-code", "codex", "openclaw", "generic").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,

    /// Callback URL for channel bot relay: the agent receives inbound messages here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_url: Option<String>,

    /// Security class for the key. Legacy rows default to `general` and never
    /// gain durable-write authority.
    #[serde(default)]
    pub purpose: ApiKeyPurpose,

    /// Fail-closed activation fence for scheduled keys. Provisioning creates
    /// the key with this false and enables it only after every grant is stored.
    #[serde(default)]
    pub scheduled_write_enabled: bool,
}

impl ApiKey {
    pub fn issued_at(&self) -> DateTime<Utc> {
        self.client_ownership
            .as_ref()
            .and_then(|app| app.issued_at)
            .unwrap_or(self.created_at)
    }
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn execution_policy_reference_is_optional_and_roundtrips() {
        let mut key = make_api_key();
        let legacy = bson::to_document(&key).unwrap();
        assert!(!legacy.contains_key("permission_policy_id"));
        assert!(
            bson::from_document::<ApiKey>(legacy)
                .unwrap()
                .permission_policy_id
                .is_none()
        );
        key.permission_policy_id = Some("immutable-policy".into());
        let decoded: ApiKey = bson::from_document(bson::to_document(&key).unwrap()).unwrap();
        assert_eq!(
            decoded.permission_policy_id.as_deref(),
            Some("immutable-policy")
        );
    }

    #[test]
    fn collection_name() {
        assert_eq!(COLLECTION_NAME, "api_keys");
    }

    fn make_api_key() -> ApiKey {
        ApiKey {
            permission_policy_id: None,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            name: "My Key".to_string(),
            key_prefix: "abcdef01".to_string(),
            key_hash: "deadbeef".repeat(8),
            scopes: "read write".to_string(),
            last_used_at: None,
            expires_at: None,
            is_active: true,
            created_at: Utc::now(),
            rotation_predecessor_id: None,
            client_ownership: None,
            machine_external_grants_present: false,
            state_version: 1,
            updated_at: Some(Utc::now()),
            description: None,
            allowed_service_ids: vec![],
            allowed_platform_service_ids: Vec::new(),
            assistant_group_id: None,
            assistant_agent_owner_id: None,
            assistant_operation_scopes: Default::default(),
            allowed_node_ids: vec![],
            allow_all_services: true,
            allow_auto_connected_services: false,
            allow_all_nodes: true,
            rate_limit_per_second: None,
            rate_limit_burst: None,
            platform: None,
            callback_url: None,
            purpose: ApiKeyPurpose::General,
            scheduled_write_enabled: false,
        }
    }

    #[test]
    fn bson_roundtrip() {
        let key = make_api_key();
        let doc = bson::to_document(&key).expect("serialize");
        assert!(!doc.contains_key("client_ownership"));
        let restored: ApiKey = bson::from_document(doc).expect("deserialize");
        assert!(restored.client_ownership.is_none());
        assert_eq!(key.id, restored.id);
        assert_eq!(key.name, restored.name);
        assert_eq!(key.scopes, restored.scopes);
    }

    #[test]
    fn bson_roundtrip_with_optional_dates() {
        let mut key = make_api_key();
        key.last_used_at = Some(Utc::now());
        key.expires_at = Some(Utc::now());
        let doc = bson::to_document(&key).expect("serialize");
        let restored: ApiKey = bson::from_document(doc).expect("deserialize");
        assert!(restored.last_used_at.is_some());
        assert!(restored.expires_at.is_some());
    }

    #[test]
    fn bson_roundtrip_with_rate_limit_and_platform() {
        let mut key = make_api_key();
        key.rate_limit_per_second = Some(10);
        key.rate_limit_burst = Some(20);
        key.platform = Some("claude-code".to_string());
        let doc = bson::to_document(&key).expect("serialize");
        let restored: ApiKey = bson::from_document(doc).expect("deserialize");
        assert_eq!(restored.rate_limit_per_second, Some(10));
        assert_eq!(restored.rate_limit_burst, Some(20));
        assert_eq!(restored.platform.as_deref(), Some("claude-code"));
    }

    #[test]
    fn bson_backward_compat_missing_rate_limit_fields() {
        let key = make_api_key();
        let mut doc = bson::to_document(&key).expect("serialize");
        // Simulate old document without the new fields
        doc.remove("rate_limit_per_second");
        doc.remove("rate_limit_burst");
        doc.remove("platform");
        doc.remove("allow_auto_connected_services");
        doc.remove("callback_url");
        doc.remove("purpose");
        doc.remove("scheduled_write_enabled");
        doc.remove("rotation_predecessor_id");
        doc.remove("state_version");
        doc.remove("machine_external_grants_present");
        doc.remove("updated_at");
        let restored: ApiKey = bson::from_document(doc).expect("deserialize");
        assert_eq!(restored.rate_limit_per_second, None);
        assert_eq!(restored.rate_limit_burst, None);
        assert_eq!(restored.platform, None);
        assert!(!restored.allow_auto_connected_services);
        assert_eq!(restored.callback_url, None);
        assert_eq!(restored.purpose, ApiKeyPurpose::General);
        assert!(!restored.scheduled_write_enabled);
        assert_eq!(restored.rotation_predecessor_id, None);
        assert_eq!(restored.state_version, 0);
        assert!(!restored.machine_external_grants_present);
        assert_eq!(restored.updated_at, None);
    }

    #[test]
    fn legacy_missing_grants_and_missing_or_null_expiry_keep_stored_policy() {
        for missing_expiry in [false, true] {
            let mut document = bson::to_document(&make_api_key()).unwrap();
            if missing_expiry {
                document.remove("expires_at");
            }
            for field in [
                "allow_all_services",
                "allow_all_nodes",
                "allowed_service_ids",
                "allowed_node_ids",
            ] {
                document.remove(field);
            }
            let key: ApiKey = bson::from_document(document).unwrap();
            assert!(key.expires_at.is_none());
            assert!(key.allow_all_services && key.allow_all_nodes);
            assert!(key.allowed_service_ids.is_empty() && key.allowed_node_ids.is_empty());
        }
    }

    #[test]
    fn bson_roundtrip_with_callback_url() {
        let mut key = make_api_key();
        key.callback_url = Some("https://agent.example.com/callback".to_string());
        let doc = bson::to_document(&key).expect("serialize");
        let restored: ApiKey = bson::from_document(doc).expect("deserialize");
        assert_eq!(
            restored.callback_url.as_deref(),
            Some("https://agent.example.com/callback")
        );
    }

    #[test]
    fn bson_null_callback_url_deserializes_to_none() {
        let mut key = make_api_key();
        key.callback_url = Some("https://old.example.com/hook".to_string());
        let mut doc = bson::to_document(&key).expect("serialize");
        doc.insert("callback_url", bson::Bson::Null);
        let restored: ApiKey = bson::from_document(doc).expect("deserialize");
        assert_eq!(restored.callback_url, None);
    }
}
