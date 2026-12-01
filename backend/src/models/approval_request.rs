use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::bson_datetime;
use crate::models::service_approval_config::{ApprovalMode, legacy_approval_mode_default};

pub const COLLECTION_NAME: &str = "approval_requests";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExactServiceRedemptionStatus {
    Executing,
    Completed,
    Drifted,
    Revoked,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExactServiceApprovalReceipt {
    pub http_status: u16,
    pub response_body: String,
    pub response_digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExactServiceApprovalRedemption {
    pub status: ExactServiceRedemptionStatus,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub admitted_at: DateTime<Utc>,
    #[serde(default, with = "bson_datetime::optional")]
    pub completed_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<ExactServiceApprovalReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_code: Option<String>,
}

/// Server-only actor and message-chain binding for organization group cards.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupApprovalBinding {
    pub group_id: String,
    pub conversation_id: String,
    pub actor_user_id: String,
    pub request_id: String,
}

/// Versioned producer projection bound to an exact-service approval.
///
/// The version is stored beside the digest so a redeemer never guesses which
/// projection produced an otherwise opaque hash during a rolling deployment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExactServiceExecutionAuthorityBinding {
    pub projection_version: String,
    pub digest: String,
}

/// Server-authoritative binding for a connected-service approval.
///
/// This is deliberately absent on generic tool approvals. Redemption requires
/// every field in this binding, so a `tool_approval` sentinel request can never
/// authorize a connected-service effect.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExactServiceApprovalBinding {
    /// Stable hash over requester + operation identity. Uniquely indexed.
    pub request_key: String,
    pub actor_user_id: String,
    pub user_service_id: String,
    pub endpoint_id: String,
    pub catalog_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact_view_digest: Option<String>,
    /// Current additive v2 projection digest. During the bounded rolling
    /// window, `exact_view_digest` retains the pre-additive v2 value for old
    /// replicas while current replicas enforce this slot as well.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact_view_digest_binding: Option<String>,
    pub endpoint_contract_digest: String,
    pub operation_digest: String,
    pub operation_id: String,
    pub operation_generation: i64,
    /// True only when NyxID resolved and persisted the generation from a live
    /// producer referent. Dynamic instance-spec operations and legacy
    /// caller-owned generations have no producer generation to compare.
    #[serde(default)]
    pub producer_generation_bound: bool,
    pub effect_idempotency_key: String,
    pub arguments: serde_json::Value,
    /// Legacy v1 execution-authority slot. New rows retain a real v1 digest so
    /// v1 and v2 replicas can safely validate their respective projections
    /// during a rolling deployment.
    #[serde(default)]
    pub execution_authority_digest: Option<String>,
    /// Explicitly versioned execution-authority binding. Its absence selects
    /// the legacy v1 digest when present; rows predating authority digests skip
    /// this gate and remain bounded by approval expiry and the other fences.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_authority_binding: Option<ExactServiceExecutionAuthorityBinding>,
    /// Separate authority for automatic no-auth optional legacy delegation.
    /// Missing historical bindings cannot authorize newly inherited credentials.
    /// This additive slot does not redefine either execution-authority projection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optional_provider_authority_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redemption: Option<ExactServiceApprovalRedemption>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct GrantExpiryDefault {
    pub days: u32,
    pub policy_override: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApprovalRequest {
    /// Dedicated originating-owner DM review; never a legacy grant or proposal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor_write: Option<Box<SupervisorWrite>>,
    /// An explicit key-specific Ask must remain available even in Full access.
    #[serde(default)]
    pub fresh_decision: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_api_key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_protocol: Option<String>,
    /// Remembered-approval default captured when this request was issued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_expiry_days_snapshot: Option<GrantExpiryDefault>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_policy: Option<super::service_approval_config::OrgPolicyStamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_execution: Option<super::assistant_conversation::ActivityExecution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_proposal: Option<super::execution_proposal::ExecutionProposal>,
    #[serde(default)]
    pub assistant_group: Option<GroupApprovalBinding>,
    /// UUID v4 string
    #[serde(rename = "_id")]
    pub id: String,

    /// The user who must approve this request
    pub user_id: String,

    /// The downstream service being accessed
    pub service_id: String,

    /// Human-readable service name (denormalized for Telegram message)
    pub service_name: String,

    /// The service slug (denormalized for display)
    pub service_slug: String,

    /// Who is making the request: "user", "service_account", or "delegated"
    pub requester_type: String,

    /// ID of the requester (user_id, service_account_id, or client_id)
    pub requester_id: String,

    /// Human-readable requester label (e.g. SA name, OAuth client name)
    pub requester_label: Option<String>,

    /// What operation is being performed (e.g. "proxy:GET /v1/chat/completions")
    pub operation_summary: String,

    /// Rich human-readable description of what the API request does.
    /// e.g., "POST /v1/chat/completions (model: gpt-4, max_tokens: 1000)"
    /// Falls back to operation_summary if not generated.
    #[serde(default)]
    pub action_description: Option<String>,

    /// Structured operation identity captured from OperationDescriptor.
    #[serde(default)]
    pub http_method: Option<String>,

    /// Normalized resource path/tool/command for display and grant scoping.
    #[serde(default)]
    pub resource: Option<String>,

    /// Semantic operation verb: "read", "write", or "destructive".
    #[serde(default)]
    pub verb: Option<String>,

    /// Internal grant scope minted if a grant-mode request is approved.
    #[serde(default)]
    pub grant_scope: Option<String>,

    /// Tool approval fields (set when created via POST /api/v1/approvals/requests).
    /// All optional -- `None` for proxy-initiated approval requests.

    /// Name of the agent tool requesting approval (e.g. "invoke_service")
    #[serde(default)]
    pub tool_name: Option<String>,

    /// LLM-generated tool call ID for correlation
    #[serde(default)]
    pub tool_call_id: Option<String>,

    /// Serialized JSON of tool arguments
    #[serde(default)]
    pub tool_arguments: Option<String>,

    /// Whether the tool performs irreversible operations
    #[serde(default)]
    pub is_destructive: Option<bool>,

    /// Approval semantics captured at request creation time.
    /// Legacy requests created before this field existed default to grant mode
    /// so their original behavior is preserved when decided later.
    #[serde(default = "legacy_approval_mode_default")]
    pub approval_mode: ApprovalMode,

    /// "pending" | "approved" | "rejected" | "expired"
    pub status: String,

    /// Pending request dedupe key.
    /// Grant mode uses a stable hash for `(user, service, requester)`;
    /// per-request mode uses a unique value per incoming API call.
    pub idempotency_key: String,

    /// Which notification channel delivered this request (e.g. "telegram")
    #[serde(default)]
    pub notification_channel: Option<String>,

    /// Telegram message_id for editing the message after decision
    #[serde(default)]
    pub telegram_message_id: Option<i64>,

    /// Telegram chat_id where the notification was sent
    #[serde(default)]
    pub telegram_chat_id: Option<i64>,

    /// When the approval request expires (auto-reject after this time)
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub expires_at: DateTime<Utc>,

    /// When the user made their decision (approved/rejected)
    #[serde(default, with = "bson_datetime::optional")]
    pub decided_at: Option<DateTime<Utc>>,

    /// Channel through which the decision was made (e.g. "telegram", "web")
    #[serde(default)]
    pub decision_channel: Option<String>,

    /// Idempotency key used for the final decision submission.
    /// System-generated expiry sweeps may also stamp an internal marker here
    /// to identify the rows they expired.
    #[serde(default)]
    pub decision_idempotency_key: Option<String>,

    /// Delivery snapshot. For an organization, recheck the person's live Admin
    /// role, service scope and approval policy before disclosure or decision.
    #[serde(default)]
    pub notify_user_ids: Vec<String>,

    /// Whether this request was created under an org's per-service approval
    /// policy (rather than the actor's personal policy). When true, `user_id`
    /// is the org_id, `notify_user_ids` holds the org's admin list, and any
    /// resulting grant is reusable by every member of that org (see #364).
    ///
    /// Default `false` so legacy rows (created before the org cascade was
    /// introduced) keep their original per-actor semantics on decision.
    #[serde(default)]
    pub from_org_policy: bool,

    /// Exact connected-service approval authority. `None` for every legacy,
    /// proxy-blocking, and generic tool approval request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact_service: Option<ExactServiceApprovalBinding>,

    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_name() {
        assert_eq!(COLLECTION_NAME, "approval_requests");
    }

    fn make_approval_request() -> ApprovalRequest {
        ApprovalRequest {
            fresh_decision: false,
            caller_api_key_id: None,
            approval_protocol: None,
            grant_expiry_days_snapshot: None,
            org_policy: None,
            activity_outcome: None,
            activity_execution: None,
            execution_proposal: None,
            supervisor_write: None,
            assistant_group: None,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            service_id: uuid::Uuid::new_v4().to_string(),
            service_name: "OpenAI API".to_string(),
            service_slug: "openai".to_string(),
            requester_type: "service_account".to_string(),
            requester_id: uuid::Uuid::new_v4().to_string(),
            requester_label: Some("CI Pipeline".to_string()),
            operation_summary: "proxy:POST /v1/chat/completions".to_string(),
            action_description: Some(
                "POST /v1/chat/completions (model: gpt-4, 3 messages)".to_string(),
            ),
            http_method: Some("POST".to_string()),
            resource: Some("/v1/chat/completions".to_string()),
            verb: Some("write".to_string()),
            grant_scope: Some("v1:http:post:write:/v1/chat/completions".to_string()),
            tool_name: None,
            tool_call_id: None,
            tool_arguments: None,
            is_destructive: None,
            approval_mode: ApprovalMode::PerRequest,
            status: "pending".to_string(),
            idempotency_key: "abc123".to_string(),
            notification_channel: Some("telegram".to_string()),
            telegram_message_id: Some(12345),
            telegram_chat_id: Some(67890),
            expires_at: Utc::now(),
            decided_at: None,
            decision_channel: None,
            decision_idempotency_key: None,
            notify_user_ids: vec![],
            from_org_policy: false,
            exact_service: None,
            created_at: Utc::now(),
        }
    }

    #[test]
    fn bson_roundtrip() {
        let req = make_approval_request();
        let doc = bson::to_document(&req).expect("serialize");
        assert!(doc.get_str("_id").is_ok());
        assert!(doc.get("id").is_none(), "raw 'id' should not exist in bson");
        let restored: ApprovalRequest = bson::from_document(doc).expect("deserialize");
        assert_eq!(req.id, restored.id);
        assert_eq!(req.user_id, restored.user_id);
        assert_eq!(req.status, restored.status);
    }

    #[test]
    fn bson_roundtrip_with_optional_datetime() {
        let mut req = make_approval_request();
        req.decided_at = Some(Utc::now());
        req.decision_channel = Some("telegram".to_string());
        let doc = bson::to_document(&req).expect("serialize");
        let restored: ApprovalRequest = bson::from_document(doc).expect("deserialize");
        assert!(restored.decided_at.is_some());
    }

    #[test]
    fn missing_action_description_defaults_to_none() {
        let req = make_approval_request();
        let mut doc = bson::to_document(&req).expect("serialize");
        doc.remove("action_description");
        let restored: ApprovalRequest = bson::from_document(doc).expect("deserialize");
        assert!(restored.action_description.is_none());
    }

    #[test]
    fn missing_exact_view_digest_defaults_to_none_for_legacy_rows() {
        let mut binding = ExactServiceApprovalBinding {
            request_key: "request-key".to_string(),
            actor_user_id: "actor".to_string(),
            user_service_id: "service".to_string(),
            endpoint_id: "endpoint".to_string(),
            catalog_digest: "sha256:catalog".to_string(),
            exact_view_digest: Some("sha256:exact-view".to_string()),
            exact_view_digest_binding: Some("sha256:additive-exact-view".to_string()),
            endpoint_contract_digest: "sha256:endpoint".to_string(),
            operation_digest: "sha256:operation".to_string(),
            operation_id: "operation".to_string(),
            operation_generation: 1,
            producer_generation_bound: true,
            effect_idempotency_key: "effect".to_string(),
            arguments: serde_json::json!({}),
            execution_authority_digest: None,
            execution_authority_binding: None,
            optional_provider_authority_digest: None,
            redemption: None,
        };
        let mut doc = bson::to_document(&binding).expect("serialize exact binding");
        doc.remove("exact_view_digest");
        doc.remove("exact_view_digest_binding");
        binding = bson::from_document(doc).expect("deserialize legacy exact binding");
        assert!(binding.exact_view_digest.is_none());
        assert!(binding.exact_view_digest_binding.is_none());
    }

    #[test]
    fn missing_execution_authority_digest_defaults_to_none_for_legacy_rows() {
        let mut binding = ExactServiceApprovalBinding {
            request_key: "request-key".to_string(),
            actor_user_id: "actor".to_string(),
            user_service_id: "service".to_string(),
            endpoint_id: "endpoint".to_string(),
            catalog_digest: "sha256:catalog".to_string(),
            exact_view_digest: None,
            exact_view_digest_binding: None,
            endpoint_contract_digest: "sha256:endpoint".to_string(),
            operation_digest: "sha256:operation".to_string(),
            operation_id: "operation".to_string(),
            operation_generation: 1,
            producer_generation_bound: true,
            effect_idempotency_key: "effect".to_string(),
            arguments: serde_json::json!({}),
            execution_authority_digest: Some("sha256:exec".to_string()),
            execution_authority_binding: Some(ExactServiceExecutionAuthorityBinding {
                projection_version: "nyxid-exact-execution-authority.v2".to_string(),
                digest: "sha256:exec-v2".to_string(),
            }),
            optional_provider_authority_digest: None,
            redemption: None,
        };
        let mut doc = bson::to_document(&binding).expect("serialize exact binding");
        doc.remove("execution_authority_digest");
        binding = bson::from_document(doc).expect("deserialize legacy execution-authority binding");
        assert!(binding.execution_authority_digest.is_none());
    }

    #[test]
    fn missing_versioned_execution_authority_remains_deserializable_but_unbound() {
        let mut binding = ExactServiceApprovalBinding {
            request_key: "request-key".to_string(),
            actor_user_id: "actor".to_string(),
            user_service_id: "service".to_string(),
            endpoint_id: "endpoint".to_string(),
            catalog_digest: "sha256:catalog".to_string(),
            exact_view_digest: None,
            exact_view_digest_binding: None,
            endpoint_contract_digest: "sha256:endpoint".to_string(),
            operation_digest: "sha256:operation".to_string(),
            operation_id: "operation".to_string(),
            operation_generation: 1,
            producer_generation_bound: true,
            effect_idempotency_key: "effect".to_string(),
            arguments: serde_json::json!({}),
            execution_authority_digest: Some("sha256:legacy-v1".to_string()),
            execution_authority_binding: Some(ExactServiceExecutionAuthorityBinding {
                projection_version: "nyxid-exact-execution-authority.v2".to_string(),
                digest: "sha256:current-v2".to_string(),
            }),
            optional_provider_authority_digest: None,
            redemption: None,
        };
        let mut doc = bson::to_document(&binding).expect("serialize exact binding");
        doc.remove("execution_authority_binding");
        doc.remove("optional_provider_authority_digest");
        binding = bson::from_document(doc).expect("deserialize legacy v1 authority binding");
        assert!(binding.optional_provider_authority_digest.is_none());
        assert!(binding.execution_authority_binding.is_none());
        assert_eq!(
            binding.execution_authority_digest.as_deref(),
            Some("sha256:legacy-v1")
        );
    }

    #[test]
    fn action_description_roundtrips() {
        let req = make_approval_request();
        let doc = bson::to_document(&req).expect("serialize");
        let restored: ApprovalRequest = bson::from_document(doc).expect("deserialize");
        assert_eq!(
            restored.action_description.as_deref(),
            Some("POST /v1/chat/completions (model: gpt-4, 3 messages)")
        );
    }

    #[test]
    fn missing_operation_identity_defaults_to_none() {
        let req = make_approval_request();
        let mut doc = bson::to_document(&req).expect("serialize");
        doc.remove("http_method");
        doc.remove("resource");
        doc.remove("verb");
        doc.remove("grant_scope");
        let restored: ApprovalRequest = bson::from_document(doc).expect("deserialize");
        assert!(restored.http_method.is_none());
        assert!(restored.resource.is_none());
        assert!(restored.verb.is_none());
        assert!(restored.grant_scope.is_none());
    }

    #[test]
    fn missing_from_org_policy_defaults_to_false_for_legacy_rows() {
        // Legacy approval_requests documents predate from_org_policy (added
        // as part of the org grant reuse fix for ChronoAIProject/NyxID#364
        // and ChronoAIProject/NyxID#370). They must still deserialize, and
        // process_decision must treat them as personal requests so a grant
        // created from one does not silently become org-reusable.
        let req = make_approval_request();
        let mut doc = bson::to_document(&req).expect("serialize");
        doc.remove("from_org_policy");
        let restored: ApprovalRequest = bson::from_document(doc).expect("deserialize");
        assert!(!restored.from_org_policy);
    }

    #[test]
    fn from_org_policy_roundtrips() {
        let mut req = make_approval_request();
        req.from_org_policy = true;
        let doc = bson::to_document(&req).expect("serialize");
        assert!(doc.get_bool("from_org_policy").unwrap());
        let restored: ApprovalRequest = bson::from_document(doc).expect("deserialize");
        assert!(restored.from_org_policy);
    }

    #[test]
    fn missing_approval_mode_defaults_to_grant_for_legacy_requests() {
        let req = make_approval_request();
        let mut doc = bson::to_document(&req).expect("serialize");
        doc.remove("approval_mode");
        let restored: ApprovalRequest = bson::from_document(doc).expect("deserialize");
        assert_eq!(restored.approval_mode, ApprovalMode::Grant);
    }

    #[test]
    fn bson_roundtrip_with_tool_fields() {
        let mut req = make_approval_request();
        req.tool_name = Some("invoke_service".to_string());
        req.tool_call_id = Some("call_abc123".to_string());
        req.tool_arguments = Some(r#"{"service_id":"svc_1","endpoint_id":"ep_1"}"#.to_string());
        req.is_destructive = Some(true);

        let doc = bson::to_document(&req).expect("serialize");
        assert_eq!(doc.get_str("tool_name").unwrap(), "invoke_service");
        assert!(doc.get_bool("is_destructive").unwrap());

        let restored: ApprovalRequest = bson::from_document(doc).expect("deserialize");
        assert_eq!(restored.tool_name.as_deref(), Some("invoke_service"));
        assert_eq!(restored.tool_call_id.as_deref(), Some("call_abc123"));
        assert!(restored.tool_arguments.is_some());
        assert_eq!(restored.is_destructive, Some(true));
    }

    #[test]
    fn missing_tool_fields_default_to_none() {
        let req = make_approval_request();
        let mut doc = bson::to_document(&req).expect("serialize");
        // Remove all tool fields (simulates old document without them)
        doc.remove("tool_name");
        doc.remove("tool_call_id");
        doc.remove("tool_arguments");
        doc.remove("is_destructive");

        let restored: ApprovalRequest = bson::from_document(doc).expect("deserialize");
        assert!(restored.tool_name.is_none());
        assert!(restored.tool_call_id.is_none());
        assert!(restored.tool_arguments.is_none());
        assert!(restored.is_destructive.is_none());
    }

    #[test]
    fn bson_all_fields_serialized() {
        let req = make_approval_request();
        let doc = bson::to_document(&req).expect("serialize");
        let keys: Vec<&str> = doc.keys().map(|k| k.as_str()).collect();
        assert!(keys.contains(&"_id"));
        assert!(keys.contains(&"user_id"));
        assert!(keys.contains(&"service_id"));
        assert!(keys.contains(&"service_name"));
        assert!(keys.contains(&"service_slug"));
        assert!(keys.contains(&"requester_type"));
        assert!(keys.contains(&"requester_id"));
        assert!(keys.contains(&"operation_summary"));
        assert!(keys.contains(&"approval_mode"));
        assert!(keys.contains(&"status"));
        assert!(keys.contains(&"idempotency_key"));
        assert!(keys.contains(&"expires_at"));
        assert!(keys.contains(&"created_at"));
    }
}

/// Server-created exact connected occurrence. No raw tool arguments or credentials.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct SupervisorWrite {
    pub version: u32,
    /// Version 2 keeps this independent of execution-permission coverage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marked: Option<Box<SupervisorTask>>,
    pub source: SupervisorSource,
    pub catalog_service: String,
    pub specialist_agent: String,
    pub specialist_conversation: String,
    pub specialist_turn: String,
    pub specialist_key: String,
    pub connection: String,
    pub authority: String,
    pub url_digest: String,
    pub body_digest: String,
    #[serde(default)]
    pub effect_digest: Option<String>,
    pub code_digest: String,
    pub review_confirmed: bool,
    pub dispatching: bool,
    #[serde(default)]
    pub dm_decision_receipt: Option<String>,
}
impl std::fmt::Debug for SupervisorWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SupervisorWrite { [REDACTED] }")
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SupervisorSource {
    pub channel: super::execution_permission_channel::ChannelSource,
    pub assigning_turn: String,
    #[serde(default, with = "super::bson_datetime::optional")]
    pub reset_at: Option<DateTime<Utc>>,
}

/// Server-authored lineage retained inside the encrypted prepared effect.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct SupervisorOrigin {
    pub source: SupervisorSource,
    pub agent: String,
    pub conversation: String,
    pub key: String,
    pub connection: String,
    pub catalog: String,
    pub url_digest: String,
    pub body_digest: String,
    pub effect_digest: String,
    pub marked: SupervisorTask,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct SupervisorTask {
    pub operation_id: String,
    pub origin_turn: String,
    pub task: super::execution_permission::TaskAdmission,
}

impl std::fmt::Debug for SupervisorOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SupervisorOrigin { [REDACTED] }")
    }
}
