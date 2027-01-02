use axum::{
    Json,
    extract::{Path, Query, State},
    http::Method,
};
use chrono::{DateTime, NaiveDate, Utc};
use futures::TryStreamExt;
use mongodb::bson::{DateTime as BsonDateTime, doc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::handlers::creation::Creation;
use crate::models::agent_service_binding::{
    AgentServiceBinding, COLLECTION_NAME as AGENT_SERVICE_BINDINGS,
};
use crate::models::api_key::{ApiKey, ApiKeyPurpose, COLLECTION_NAME as API_KEYS};
use crate::models::audit_log::{AuditLog, COLLECTION_NAME as AUDIT_LOG};
use crate::models::downstream_service::{
    COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService,
};
use crate::models::durable_operation_grant::{
    DurableClientAuditBinding, DurableOperationConstraints, DurableOperationGrant,
    DurableOperationSelection, DurableReplayPolicy, DurableUsageWindow,
};
use crate::models::node::{COLLECTION_NAME as NODES, Node};
use crate::models::user_endpoint::{COLLECTION_NAME as USER_ENDPOINTS, UserEndpoint};
use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};
use crate::mw::auth::AuthUser;
use crate::services::api_key_validation::{parse_expires_at, resolve_create_allow_all};
use crate::services::idempotency_service;
use crate::services::{
    api_key_scope_service, audit_service, durable_operation_grant_service, key_service, org_service,
};
use crate::telemetry::{TelemetryContext, TelemetryEvent, emit_event};

// --- Request / Response types ---

/// Resolve the effective owner for an ApiKey mutation. Returns the owner's
/// user_id so the caller passes it to `key_service::*` for downstream
/// filtering. Blocks non-admin org members (who get
/// `OrgRoleInsufficient`).
///
/// `OrgMembership.allowed_service_ids` is keyed by `UserService.id`, but
/// a NyxID `ApiKey` is an *agent identity*, not a service -- it has its
/// own `allowed_service_ids` scope that bounds which services its
/// bearer can call at runtime. The membership scope is therefore not
/// applied at the resource level here; org admins manage every
/// org-owned API key as a unit.
///
/// Used by update / delete / rotate / per-key read handlers.
pub(super) async fn resolve_api_key_write_owner(
    state: &AppState,
    actor: &str,
    key_id: &str,
) -> AppResult<String> {
    let key = state
        .db
        .collection::<ApiKey>(API_KEYS)
        .find_one(doc! { "_id": key_id, "purpose": {"$nin": ["public_nyxbot", "shared_entry_transport"]} })
        .await?
        .ok_or_else(|| AppError::NotFound("API key not found".to_string()))?;

    let access = org_service::resolve_owner_access(&state.db, actor, &key.user_id).await?;
    if !access.can_read() {
        return Err(AppError::NotFound("API key not found".to_string()));
    }
    if !access.can_write() {
        return Err(AppError::OrgRoleInsufficient(
            "you do not have permission to modify this API key".to_string(),
        ));
    }
    Ok(key.user_id)
}

fn is_caller_access(auth: &AuthUser) -> bool {
    auth.token_jti
        .as_deref()
        .and_then(crate::services::oauth_broker_service::caller::binding_hash)
        .is_some()
}

async fn check_organization_management(
    state: &AppState,
    auth: &AuthUser,
    method: Method,
    route: &str,
) -> AppResult<()> {
    if !is_caller_access(auth) {
        return Ok(());
    }
    let client_id = auth
        .oauth_client_id
        .as_deref()
        .ok_or(AppError::OAuthAuthorityUnavailable)?;
    let client = crate::services::oauth_client_service::get_client(&state.db, client_id).await?;
    if !client.is_active {
        return Err(AppError::Unauthorized("Inactive client".into()));
    }
    if !client.first_party_management {
        crate::mw::auth::enforce_app_management(state, client_id, &method, route).await?;
    }
    Ok(())
}

async fn require_caller_key(
    state: &AppState,
    auth: &AuthUser,
    owner: &str,
    id: &str,
    method: Method,
) -> AppResult<()> {
    if owner != auth.user_id.to_string() {
        return check_organization_management(state, auth, method, "/api/v1/api-keys/{key_id}")
            .await;
    }
    if is_caller_access(auth) {
        let key = key_service::get_api_key(&state.db, owner, id).await?;
        if !key
            .client_ownership
            .is_some_and(|o| Some(&o.client_id) == auth.oauth_client_id.as_ref())
        {
            return Err(AppError::NotFound("API key not found".into()));
        }
    }
    Ok(())
}

/// Read variant: allows all active members (not just admins) to view an
/// org-owned ApiKey's metadata. See `resolve_api_key_write_owner` for
/// why the membership scope is not applied at the resource level.
async fn resolve_api_key_read_owner(
    state: &AppState,
    actor: &str,
    key_id: &str,
) -> AppResult<String> {
    let key = state
        .db
        .collection::<ApiKey>(API_KEYS)
        .find_one(doc! { "_id": key_id, "purpose": {"$nin": ["public_nyxbot", "shared_entry_transport"]} })
        .await?
        .ok_or_else(|| AppError::NotFound("API key not found".to_string()))?;

    let access = org_service::resolve_owner_access(&state.db, actor, &key.user_id).await?;
    if !access.can_read() {
        return Err(AppError::NotFound("API key not found".to_string()));
    }
    Ok(key.user_id)
}

#[derive(Debug, Deserialize, ToSchema, Serialize)]
pub struct CreateApiKeyRequest {
    pub name: String,
    pub scopes: Option<String>,
    /// Accepts RFC 3339 ("2026-04-01T00:00:00Z") or date-only ("2026-04-01").
    pub expires_at: Option<String>,
    /// Explicitly create a nonexpiring key; conflicts with expires_at. Omission defaults to 90 days.
    #[serde(default)]
    pub never_expires: bool,
    pub description: Option<String>,
    /// UserService IDs this key can access via proxy.
    /// A non-empty list implies `allow_all_services: false` when that gate is
    /// omitted.
    #[serde(default)]
    pub allowed_service_ids: Vec<String>,
    /// Node IDs this key can route through.
    /// A non-empty list implies `allow_all_nodes: false` when that gate is
    /// omitted.
    #[serde(default)]
    pub allowed_node_ids: Vec<String>,
    /// If true, key can access ALL of the user's external services.
    /// When omitted, defaults to `false`, including when `allowed_service_ids` is empty.
    /// An explicit `true` conflicts with a non-empty restriction list.
    pub allow_all_services: Option<bool>,
    pub allow_auto_connected_services: Option<bool>,
    /// If true, key can route through ALL of the user's nodes.
    /// When omitted, defaults to `false`, including when `allowed_node_ids` is empty.
    /// An explicit `true` conflicts with a non-empty restriction list.
    pub allow_all_nodes: Option<bool>,
    pub rate_limit_per_second: Option<u32>,
    pub rate_limit_burst: Option<u32>,
    pub platform: Option<String>,
    pub callback_url: Option<String>,
    /// When set, create this NyxID agent API key under the given org. The
    /// resulting `ApiKey.user_id` is the org's user id, making the key
    /// visible to every org admin for management. Callers using the key
    /// (via `NYXID_ACCESS_TOKEN`) authenticate as the org -- proxy calls
    /// see org-owned services directly. The caller must be an admin of
    /// the target org.
    pub target_org_id: Option<String>,
    /// Snapshot precondition returned by `POST /api/v1/api-keys/scope-plan`.
    /// When present, the grants must exactly match the current plan and both
    /// `allow_all_*` flags must be false.
    pub scope_plan_digest: Option<String>,
    /// Exact PublishedEndpoint operations for a `scheduled_invocation` key.
    /// Non-empty input selects scope-plan v2 and the fail-closed provisioning
    /// path; ordinary key creation must leave this empty.
    #[serde(default)]
    pub selected_operations: Vec<DurableOperationSelection>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateApiKeyRequest {
    pub name: Option<String>,
    pub description: Option<String>,
    pub scopes: Option<String>,
    pub allowed_service_ids: Option<Vec<String>>,
    pub allowed_node_ids: Option<Vec<String>>,
    pub allow_all_services: Option<bool>,
    pub allow_auto_connected_services: Option<bool>,
    pub allow_all_nodes: Option<bool>,
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub rate_limit_per_second: Option<Option<u32>>,
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub rate_limit_burst: Option<Option<u32>>,
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub platform: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub callback_url: Option<Option<String>>,
    /// Snapshot precondition returned by `POST /api/v1/api-keys/scope-plan`.
    /// The update is rejected if authorization or configured routes changed.
    pub scope_plan_digest: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ApiKeyScopePlanRequest {
    /// Exact `UserService.id` values to grant. Duplicates are rejected.
    pub selected_service_ids: Vec<String>,
    #[serde(default)]
    pub allow_auto_connected_services: bool,
    /// Intended organization key owner. Omit for a personal key owned by the
    /// authenticated actor. The actor must be an admin of this exact org.
    pub target_org_id: Option<String>,
    /// Exact durable operations to preview. Non-empty input returns a v2 plan.
    #[serde(default)]
    pub selected_operations: Vec<DurableOperationSelection>,
    /// Finite key expiry bound by the v2 plan. Required with operations.
    pub key_expires_at: Option<String>,
}

crate::errors::redacted_debug!(CreateApiKeyResponse);
#[derive(Serialize, ToSchema)]
pub struct CreateApiKeyResponse {
    pub id: String,
    pub name: String,
    #[schema(required)]
    pub description: Option<String>,
    pub key_prefix: String,
    /// The full API key. Shown only once at creation time.
    pub full_key: String,
    pub scopes: String,
    pub created_at: String,
    /// Authoritative stored expiry, including the resolved default.
    #[schema(required)]
    pub expires_at: Option<String>,
    #[schema(required)]
    pub rotation_predecessor_id: Option<String>,
    pub state_version: i64,
    pub updated_at: String,
    pub allowed_service_ids: Vec<String>,
    pub allowed_node_ids: Vec<String>,
    pub allow_all_services: bool,
    pub allow_auto_connected_services: bool,
    pub allow_all_nodes: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub rate_limit_per_second: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub rate_limit_burst: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub platform: Option<String>,
    pub purpose: ApiKeyPurpose,
    pub scheduled_write_enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schema(required = false)]
    pub durable_grants: Vec<DurableGrantReceipt>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DurableGrantReceipt {
    pub id: String,
    pub api_key_id: String,
    pub user_service_id: String,
    pub endpoint_id: String,
    pub method: String,
    pub normalized_path_template: String,
    pub contract_digest: String,
    pub constraints: DurableOperationConstraints,
    pub valid_from: String,
    pub expires_at: String,
    pub total_limit: i64,
    pub total_used: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub window: Option<DurableUsageWindow>,
    pub window_used: i64,
    pub replay_policy: DurableReplayPolicy,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub client_audit_binding: Option<DurableClientAuditBinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub revoked_at: Option<String>,
    pub state_version: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub reauthorized_from: Option<String>,
    pub created_at: String,
}

impl From<DurableOperationGrant> for DurableGrantReceipt {
    fn from(grant: DurableOperationGrant) -> Self {
        Self {
            id: grant.id,
            api_key_id: grant.api_key_id,
            user_service_id: grant.user_service_id,
            endpoint_id: grant.endpoint_id,
            method: grant.method,
            normalized_path_template: grant.normalized_path_template,
            contract_digest: grant.contract_digest,
            constraints: grant.constraints,
            valid_from: grant.valid_from.to_rfc3339(),
            expires_at: grant.expires_at.to_rfc3339(),
            total_limit: grant.total_limit,
            total_used: grant.total_used,
            window: grant.window,
            window_used: grant.window_used,
            replay_policy: grant.replay_policy,
            client_audit_binding: grant.client_audit_binding,
            revoked_at: grant.revoked_at.map(|value| value.to_rfc3339()),
            state_version: grant.state_version,
            reauthorized_from: grant.reauthorized_from,
            created_at: grant.created_at.to_rfc3339(),
        }
    }
}

#[derive(Debug, Deserialize, IntoParams, ToSchema, Default)]
pub struct DurableGrantListQuery {
    #[serde(default)]
    pub include_revoked: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DurableGrantListResponse {
    pub grants: Vec<DurableGrantReceipt>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ReauthorizeDurableGrantsRequest {
    pub selected_operations: Vec<DurableOperationSelection>,
    pub scope_plan_digest: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AllowedServiceInfo {
    pub id: String,
    pub slug: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub catalog_service_name: Option<String>,
    pub auto_connected: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AllowedNodeInfo {
    pub id: String,
    pub name: String,
    pub status: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CreatedByApp {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub predecessor_id: Option<String>,
    pub client_id: String,
    pub name: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ApiKeyResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub created_by_app: Option<CreatedByApp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub renewable_until: Option<String>,
    pub id: String,
    /// Conversation metadata only; never encrypted or raw credential material.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub assistant_conversation_id: Option<String>,
    pub name: String,
    #[schema(required)]
    pub description: Option<String>,
    pub key_prefix: String,
    pub scopes: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub last_used_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub expires_at: Option<String>,
    pub is_active: bool,
    pub created_at: String,
    #[schema(required)]
    pub rotation_predecessor_id: Option<String>,
    pub state_version: i64,
    #[schema(required)]
    pub updated_at: Option<String>,
    pub allowed_service_ids: Vec<String>,
    pub allowed_node_ids: Vec<String>,
    pub allow_all_services: bool,
    pub allow_auto_connected_services: bool,
    pub allow_all_nodes: bool,
    pub allowed_services: Vec<AllowedServiceInfo>,
    pub allowed_nodes: Vec<AllowedNodeInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub rate_limit_per_second: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub rate_limit_burst: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub platform: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub callback_url: Option<String>,
    pub purpose: ApiKeyPurpose,
    pub scheduled_write_enabled: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    #[schema(required = false)]
    pub bindings_count: u64,
    /// Provenance: whether this key is owned directly by the caller or
    /// inherited from an org the caller is a member of. Mirrors the
    /// `credential_source` field on `/user-services`. Used by the frontend
    /// to filter the binding/scope pickers to services owned by the same
    /// owner (personal agent keys bind to personal services, org agent
    /// keys bind to the same org's services).
    pub credential_source: crate::handlers::user_services_handler::CredentialSourceResponse,
}

/// Authorization evidence for one agent API key — the minimal projection of
/// `ApiKeyResponse` that an assistant-action postcondition reader consumes,
/// for the `key.create` and `key.rotate` verbs.
///
/// Exists for the same reason as `KeyAuthorizationEvidenceResponse` in
/// `handlers::keys`: the evidence reader runs a recursive secret-shape scan
/// over the whole document it receives, and `ApiKeyResponse` carries
/// user-controlled free text that legitimately matches it — `description`,
/// `allowed_services[].label` (the user's own service label), and
/// `allowed_nodes[].name`. None of those three are evidence, so projecting
/// them away removes the tripwire surface.
///
/// `name` is the irreducible remainder: the reader both requires it and scans
/// it, so a key named e.g. `Bearer Bot` stays unverifiable no matter what
/// NyxID serves. Closing that needs either a write-time restriction on key
/// names or a reader that excludes its own required evidence properties from
/// the scan; it cannot be closed by a projection.
#[derive(Debug, Serialize, ToSchema)]
pub struct ApiKeyAuthorizationEvidenceResponse {
    pub id: String,
    pub name: String,
    pub scopes: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub platform: Option<String>,
    pub is_active: bool,
    pub allowed_service_ids: Vec<String>,
    pub allow_all_services: bool,
    pub allow_auto_connected_services: bool,
    pub allowed_node_ids: Vec<String>,
    pub allow_all_nodes: bool,
    pub created_at: String,
    /// Rotation lineage. Emitted as a trio or not at all: the reader treats
    /// all three absent as "no lineage evidence" but all three present with
    /// `state_version <= 0` as a malformed document. Pre-lineage rows
    /// (`state_version` 0) therefore have to omit the trio rather than
    /// serialize a zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub rotation_predecessor_id: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub state_version: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub updated_at: Option<Option<String>>,
}

impl ApiKeyAuthorizationEvidenceResponse {
    /// Project the full detail response down to authorization evidence.
    ///
    /// Derived from `ApiKeyResponse` so the two representations report the
    /// same values for every shared property.
    fn from_api_key_response(response: ApiKeyResponse) -> Self {
        // A row written before rotation lineage existed has no lineage to
        // report. Serializing `state_version: 0` alongside two nulls is worse
        // than silence: the reader reads it as a present-but-invalid trio and
        // rejects the whole document.
        let has_lineage = response.state_version >= 1;
        Self {
            id: response.id,
            name: response.name,
            scopes: response.scopes,
            platform: response.platform,
            is_active: response.is_active,
            allowed_service_ids: response.allowed_service_ids,
            allow_all_services: response.allow_all_services,
            allow_auto_connected_services: response.allow_auto_connected_services,
            allowed_node_ids: response.allowed_node_ids,
            allow_all_nodes: response.allow_all_nodes,
            created_at: response.created_at,
            rotation_predecessor_id: has_lineage.then_some(response.rotation_predecessor_id),
            state_version: has_lineage.then_some(response.state_version),
            updated_at: has_lineage.then_some(response.updated_at),
        }
    }
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ApiKeyListResponse {
    pub keys: Vec<ApiKeyResponse>,
}

fn default_usage_days() -> u32 {
    7
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ApiKeyUsageQuery {
    #[serde(default = "default_usage_days")]
    pub days: u32,
}

#[derive(Debug, Deserialize, ToSchema, Default)]
pub struct ApiKeyUsageListQuery {
    #[serde(default = "default_usage_days")]
    pub days: u32,
    /// When set, return aggregate usage for keys owned by the given org
    /// instead of the caller's personal scope. The caller must be an admin
    /// of that org. Mirrors the gating on `ApiKeyListQuery::org_id` so the
    /// Usage Dashboard can fan out the same way the Agent Keys table does
    /// (see ChronoAIProject/NyxID#542).
    pub org_id: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema, Default)]
pub struct ApiKeyListQuery {
    /// When set, list keys owned by the given org instead of the caller's
    /// personal scope. The caller must be an admin of that org.
    pub org_id: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ApiKeyServiceUsage {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub service_id: Option<String>,
    pub service_slug: String,
    pub service_label: String,
    pub request_count: u64,
    pub error_count: u64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ApiKeyUsageBucket {
    pub date: String,
    pub request_count: u64,
    pub error_count: u64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ApiKeyUsageResponse {
    pub api_key_id: String,
    pub api_key_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub platform: Option<String>,
    pub request_count: u64,
    pub success_count: u64,
    pub error_count: u64,
    pub error_rate: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub last_used_at: Option<String>,
    pub top_services: Vec<ApiKeyServiceUsage>,
    pub daily_buckets: Vec<ApiKeyUsageBucket>,
    /// Provenance: Personal vs Org. Lets the dashboard render the same
    /// owner badge the Agent Keys table renders, so org admins see whose
    /// keys each card belongs to (ChronoAIProject/NyxID#542). Mirrors
    /// `ApiKeyResponse::credential_source`.
    pub credential_source: crate::handlers::user_services_handler::CredentialSourceResponse,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ApiKeyUsageListResponse {
    pub usage: Vec<ApiKeyUsageResponse>,
    pub since: String,
    pub days: u32,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DeleteApiKeyResponse {
    pub message: String,
}

// --- Enrichment ---

/// Batch-enrich a list of API keys by loading all referenced UserServices and
/// Nodes in two `$in` queries instead of N+1 individual lookups.
async fn enrich_api_keys_batch(
    state: &AppState,
    actor_user_id: &str,
    keys: &[ApiKey],
) -> AppResult<Vec<ApiKeyResponse>> {
    use crate::handlers::user_services_handler::CredentialSourceResponse;

    let mut app_names = HashMap::new();
    let mut enabled = HashSet::new();
    let mut confirmed = HashSet::new();
    let mut clients = HashSet::new();
    let mut slots = Vec::new();
    for key in keys {
        if let Some(app) = &key.client_ownership {
            clients.insert(app.client_id.clone());
            slots.push(key.id.clone());
        }
    }
    if !slots.is_empty() {
        use mongodb::bson::Document;
        let mut names = state
            .db
            .collection::<Document>(crate::models::oauth_client::COLLECTION_NAME)
            .find(doc! {"_id":{"$in":clients.into_iter().collect::<Vec<_>>()}})
            .projection(doc! {"client_name":1,"client_key_renewal_enabled":1,"is_active":1})
            .await?;
        while let Some(row) = names.try_next().await? {
            if let (Ok(id), Ok(name)) = (row.get_str("_id"), row.get_str("client_name")) {
                if matches!(row.get_bool("client_key_renewal_enabled"), Ok(true))
                    && matches!(row.get_bool("is_active"), Ok(true))
                {
                    enabled.insert(id.to_owned());
                }
                app_names.insert(id.to_owned(), name.to_owned());
            }
        }
        let mut successors = state.db.collection::<Document>(API_KEYS)
            .find(doc!{"client_ownership.slot":{"$type":"string","$in":slots},"client_ownership.confirmed_at":{"$ne":null}})
            .projection(doc!{"client_ownership.slot":1}).await?;
        while let Some(row) = successors.try_next().await? {
            if let Ok(slot) = row
                .get_document("client_ownership")
                .and_then(|app| app.get_str("slot"))
            {
                confirmed.insert(slot.to_owned());
            }
        }
    }

    // Compute credential_source per key. Most batches contain keys from a
    // single owner (personal OR a single org), so cache by owner id to
    // avoid quadratic resolve_owner_access calls.
    let unique_owners: Vec<String> = keys
        .iter()
        .map(|k| k.user_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let mut source_cache: HashMap<String, CredentialSourceResponse> = HashMap::new();
    for owner in &unique_owners {
        let source = resolve_credential_source(state, actor_user_id, owner).await?;
        source_cache.insert(owner.clone(), source);
    }

    let key_ids: Vec<&str> = keys.iter().map(|k| k.id.as_str()).collect();
    let mut assistant_chats = HashMap::new();
    let mut cursor = state
        .db
        .collection::<mongodb::bson::Document>(
            crate::models::assistant_agent_credential::COLLECTION_NAME,
        )
        .find(doc! {"api_key_id": {"$in": &key_ids}, "user_id": actor_user_id})
        .projection(doc! {"api_key_id": 1, "conversation_id": 1})
        .await?;
    while let Some(row) = cursor.try_next().await? {
        if let (Ok(key), Ok(chat)) = (row.get_str("api_key_id"), row.get_str("conversation_id")) {
            assistant_chats.insert(key.to_owned(), chat.to_owned());
        }
    }

    // Collect all referenced IDs across all keys
    let all_service_ids: Vec<&str> = keys
        .iter()
        .flat_map(|k| k.allowed_service_ids.iter().map(|s| s.as_str()))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let all_node_ids: Vec<&str> = keys
        .iter()
        .flat_map(|k| k.allowed_node_ids.iter().map(|s| s.as_str()))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    // Batch-load UserServices
    let service_map: HashMap<String, UserService> = if all_service_ids.is_empty() {
        HashMap::new()
    } else {
        let services: Vec<UserService> =
            crate::services::service_history::collection::<UserService>(&state.db, USER_SERVICES)
                .find(doc! { "_id": { "$in": &all_service_ids } })
                .await?
                .try_collect()
                .await?;
        services.into_iter().map(|s| (s.id.clone(), s)).collect()
    };

    // Collect catalog_service_ids for name resolution
    let catalog_ids: Vec<&str> = service_map
        .values()
        .filter_map(|s| s.catalog_service_id.as_deref())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let catalog_name_map: HashMap<String, String> = if catalog_ids.is_empty() {
        HashMap::new()
    } else {
        let catalog_services: Vec<DownstreamService> = state
            .db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find(doc! { "_id": { "$in": &catalog_ids } })
            .await?
            .try_collect()
            .await?;
        catalog_services
            .into_iter()
            .map(|ds| (ds.id.clone(), ds.name))
            .collect()
    };

    // Collect endpoint_ids for label resolution
    let endpoint_ids: Vec<&str> = service_map
        .values()
        .map(|s| s.endpoint_id.as_str())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let endpoint_label_map: HashMap<String, String> = if endpoint_ids.is_empty() {
        HashMap::new()
    } else {
        let endpoints: Vec<UserEndpoint> =
            crate::services::service_history::collection::<UserEndpoint>(&state.db, USER_ENDPOINTS)
                .find(doc! { "_id": { "$in": &endpoint_ids } })
                .await?
                .try_collect()
                .await?;
        endpoints
            .into_iter()
            .map(|ep| (ep.id.clone(), ep.label))
            .collect()
    };

    // Batch-load Nodes
    let node_map: HashMap<String, Node> = if all_node_ids.is_empty() {
        HashMap::new()
    } else {
        let nodes: Vec<Node> = state
            .db
            .collection::<Node>(NODES)
            .find(doc! { "_id": { "$in": &all_node_ids } })
            .await?
            .try_collect()
            .await?;
        nodes.into_iter().map(|n| (n.id.clone(), n)).collect()
    };

    let binding_counts: HashMap<String, u64> = if key_ids.is_empty() {
        HashMap::new()
    } else {
        let bindings: Vec<AgentServiceBinding> = state
            .db
            .collection::<AgentServiceBinding>(AGENT_SERVICE_BINDINGS)
            .find(doc! { "api_key_id": { "$in": &key_ids } })
            .await?
            .try_collect()
            .await?;

        let mut counts = HashMap::new();
        for binding in bindings {
            *counts.entry(binding.api_key_id).or_insert(0) += 1;
        }
        counts
    };

    // Build responses
    let items = keys
        .iter()
        .map(|key| {
            let allowed_services: Vec<AllowedServiceInfo> = key
                .allowed_service_ids
                .iter()
                .filter_map(|sid| {
                    service_map.get(sid).map(|svc| {
                        let label = endpoint_label_map
                            .get(&svc.endpoint_id)
                            .cloned()
                            .unwrap_or_else(|| svc.slug.clone());
                        let catalog_service_name = svc
                            .catalog_service_id
                            .as_ref()
                            .and_then(|cid| catalog_name_map.get(cid).cloned());
                        AllowedServiceInfo {
                            id: svc.id.clone(),
                            slug: svc.slug.clone(),
                            label,
                            catalog_service_name,
                            auto_connected: svc.source.as_deref()
                                == Some(crate::models::user_service::AUTO_PROVISION_SOURCE),
                        }
                    })
                })
                .collect();

            let allowed_nodes: Vec<AllowedNodeInfo> = key
                .allowed_node_ids
                .iter()
                .filter_map(|nid| {
                    node_map.get(nid).map(|node| AllowedNodeInfo {
                        id: node.id.clone(),
                        name: node.name.clone(),
                        status: node.status.as_str().to_string(),
                    })
                })
                .collect();

            ApiKeyResponse {
                created_by_app: key.client_ownership.as_ref().map(|app| CreatedByApp {
                    predecessor_id: app.predecessor_id.clone(),
                    client_id: app.client_id.clone(),
                    name: app_names
                        .get(&app.client_id)
                        .unwrap_or(&app.client_id)
                        .clone(),
                }),
                renewable_until: key
                    .client_ownership
                    .as_ref()
                    .filter(|app| {
                        key.is_active
                            && enabled.contains(&app.client_id)
                            && app.ended_at.is_none()
                            && !confirmed.contains(&key.id)
                    })
                    .and(key.expires_at)
                    .map(|expiry| (expiry + key_service::client_keys::WINDOW).to_rfc3339()),
                assistant_conversation_id: assistant_chats.get(&key.id).cloned(),
                id: key.id.clone(),
                name: key.name.clone(),
                description: key.description.clone(),
                key_prefix: key.key_prefix.clone(),
                scopes: key.scopes.clone(),
                last_used_at: key.last_used_at.map(|dt| dt.to_rfc3339()),
                expires_at: key.expires_at.map(|dt| dt.to_rfc3339()),
                is_active: key.is_active,
                created_at: key.issued_at().to_rfc3339(),
                rotation_predecessor_id: key.rotation_predecessor_id.clone(),
                state_version: key.state_version,
                updated_at: key.updated_at.map(|value| value.to_rfc3339()),
                allowed_service_ids: key.allowed_service_ids.clone(),
                allowed_node_ids: key.allowed_node_ids.clone(),
                allow_all_services: key.allow_all_services,
                allow_auto_connected_services: key.allow_auto_connected_services,
                allow_all_nodes: key.allow_all_nodes,
                allowed_services,
                allowed_nodes,
                rate_limit_per_second: key.rate_limit_per_second,
                rate_limit_burst: key.rate_limit_burst,
                platform: key.platform.clone(),
                callback_url: key.callback_url.clone(),
                purpose: key.purpose,
                scheduled_write_enabled: key.scheduled_write_enabled,
                bindings_count: binding_counts.get(&key.id).copied().unwrap_or(0),
                credential_source: source_cache
                    .get(&key.user_id)
                    .cloned()
                    .unwrap_or(CredentialSourceResponse::Personal),
            }
        })
        .collect();

    Ok(items)
}

#[derive(Default)]
struct ServiceUsageAccumulator {
    service_id: Option<String>,
    service_slug: String,
    service_label: String,
    request_count: u64,
    error_count: u64,
}

struct ApiKeyUsageAccumulator {
    api_key_id: String,
    api_key_name: String,
    platform: Option<String>,
    request_count: u64,
    error_count: u64,
    last_used_at: Option<DateTime<Utc>>,
    top_services: HashMap<String, ServiceUsageAccumulator>,
    daily_buckets: BTreeMap<String, (u64, u64)>,
}

impl ApiKeyUsageAccumulator {
    fn new(key: &ApiKey) -> Self {
        Self {
            api_key_id: key.id.clone(),
            api_key_name: key.name.clone(),
            platform: key.platform.clone(),
            request_count: 0,
            error_count: 0,
            last_used_at: key.last_used_at,
            top_services: HashMap::new(),
            daily_buckets: BTreeMap::new(),
        }
    }
}

async fn load_user_service_info_map(
    state: &AppState,
    user_id: &str,
) -> AppResult<HashMap<String, (String, String)>> {
    let services: Vec<UserService> =
        crate::services::service_history::collection::<UserService>(&state.db, USER_SERVICES)
            .find(doc! { "user_id": user_id })
            .await?
            .try_collect()
            .await?;

    let endpoint_ids: Vec<&str> = services
        .iter()
        .map(|service| service.endpoint_id.as_str())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let endpoint_label_map: HashMap<String, String> = if endpoint_ids.is_empty() {
        HashMap::new()
    } else {
        let endpoints: Vec<UserEndpoint> =
            crate::services::service_history::collection::<UserEndpoint>(&state.db, USER_ENDPOINTS)
                .find(doc! { "_id": { "$in": &endpoint_ids } })
                .await?
                .try_collect()
                .await?;
        endpoints
            .into_iter()
            .map(|endpoint| (endpoint.id, endpoint.label))
            .collect()
    };

    let mut map: HashMap<String, (String, String)> = services
        .into_iter()
        .map(|service| {
            let label = endpoint_label_map
                .get(&service.endpoint_id)
                .cloned()
                .unwrap_or_else(|| service.slug.clone());
            (service.id, (service.slug, label))
        })
        .collect();

    // Include DownstreamService (catalog) records as fallback for audit logs
    // that reference old-path service IDs not in the user's UserService collection.
    let catalog_services: Vec<DownstreamService> = state
        .db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find(doc! {})
        .await?
        .try_collect()
        .await?;
    for ds in catalog_services {
        map.entry(ds.id).or_insert_with(|| (ds.slug, ds.name));
    }

    Ok(map)
}

fn extract_response_status(event_data: Option<&serde_json::Value>) -> Option<u16> {
    event_data
        .and_then(|value| value.get("response_status"))
        .and_then(|value| value.as_u64())
        .and_then(|status| u16::try_from(status).ok())
}

/// Classify an audit event as an error for Usage aggregation.
///
/// `proxy_request_denied` events are always errors (emitted for pre-proxy
/// failures like 403 scope-forbidden and 429 rate-limited — see
/// ChronoAIProject/NyxID#341). For other event types (e.g. `proxy_request`),
/// we fall back to the downstream response status.
fn is_error_event(event_type: &str, event_data: Option<&serde_json::Value>) -> bool {
    matches!(event_type, "proxy_request_denied")
        || extract_response_status(event_data).is_some_and(|status| status >= 400)
}

fn extract_service_usage_info(
    event_data: Option<&serde_json::Value>,
    service_info_map: &HashMap<String, (String, String)>,
) -> (String, Option<String>, String, String) {
    if let Some(provider_slug) = event_data
        .and_then(|value| value.get("provider_slug"))
        .and_then(|value| value.as_str())
    {
        return (
            format!("provider:{provider_slug}"),
            None,
            provider_slug.to_string(),
            provider_slug.to_string(),
        );
    }

    if let Some(service_id) = event_data
        .and_then(|value| value.get("service_id"))
        .and_then(|value| value.as_str())
    {
        if let Some((slug, label)) = service_info_map.get(service_id) {
            return (
                format!("service:{service_id}"),
                Some(service_id.to_string()),
                slug.clone(),
                label.clone(),
            );
        }

        return (
            format!("service:{service_id}"),
            Some(service_id.to_string()),
            service_id.to_string(),
            service_id.to_string(),
        );
    }

    (
        "unknown".to_string(),
        None,
        "unknown".to_string(),
        "Unknown".to_string(),
    )
}

/// Build the contiguous UTC date range (oldest first) that the usage chart
/// should cover. Always returns exactly `days` entries, ending on `today`.
fn usage_date_range(today: NaiveDate, days: u32) -> Vec<String> {
    let count = days.max(1);
    (0..count)
        .rev()
        .map(|offset| {
            let date = today - chrono::Duration::days(i64::from(offset));
            date.format("%Y-%m-%d").to_string()
        })
        .collect()
}

/// Resolve the wire-format `CredentialSourceResponse` for a single owner
/// from the perspective of the actor. The actor's own owner_id resolves to
/// `Personal`; an org owner resolves to `Org { name, avatar, role }` after
/// looking up display_name + avatar_url from the users collection.
///
/// Mirrors the resolution loop inside `enrich_api_keys_batch` but for a
/// single owner. The handler is expected to have already authorized the
/// access; if `resolve_owner_access` returns `Forbidden`, this function
/// falls back to `Personal` rather than error so the response shape stays
/// stable (the keys list will be empty anyway in that case).
async fn resolve_credential_source(
    state: &AppState,
    actor_user_id: &str,
    owner_user_id: &str,
) -> AppResult<crate::handlers::user_services_handler::CredentialSourceResponse> {
    use crate::handlers::user_services_handler::CredentialSourceResponse;
    use crate::services::user_service_service::CredentialSource;

    if owner_user_id == actor_user_id {
        return Ok(CredentialSourceResponse::Personal);
    }

    let access = org_service::resolve_owner_access(&state.db, actor_user_id, owner_user_id).await?;
    let source: CredentialSource = match access {
        org_service::OwnerAccess::Direct => CredentialSource::Personal,
        org_service::OwnerAccess::AsOrgAdmin { org_user_id, .. } => {
            let org = state
                .db
                .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
                .find_one(doc! { "_id": &org_user_id })
                .await?;
            let (org_name, org_avatar_url) = org
                .map(|u| (u.display_name, u.avatar_url))
                .unwrap_or((None, None));
            let org_name = org_name.unwrap_or_else(|| "Unnamed Org".to_string());
            CredentialSource::Org {
                org_user_id,
                org_name,
                org_avatar_url,
                role: crate::models::org_membership::OrgRole::Admin,
                allowed: true,
            }
        }
        org_service::OwnerAccess::AsOrgMember {
            org_user_id, role, ..
        } => {
            let org = state
                .db
                .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
                .find_one(doc! { "_id": &org_user_id })
                .await?;
            let (org_name, org_avatar_url) = org
                .map(|u| (u.display_name, u.avatar_url))
                .unwrap_or((None, None));
            let org_name = org_name.unwrap_or_else(|| "Unnamed Org".to_string());
            let allowed = role.can_proxy();
            CredentialSource::Org {
                org_user_id,
                org_name,
                org_avatar_url,
                role,
                allowed,
            }
        }
        org_service::OwnerAccess::Forbidden => CredentialSource::Personal,
    };
    Ok(source.into())
}

async fn build_api_key_usage(
    state: &AppState,
    actor_user_id: &str,
    owner_user_id: &str,
    keys: &[ApiKey],
    days: u32,
) -> AppResult<Vec<ApiKeyUsageResponse>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }

    let clamped_days = days.clamp(1, 30);
    let today = Utc::now().date_naive();
    let bucket_dates = usage_date_range(today, clamped_days);
    let start_date = today - chrono::Duration::days(i64::from(clamped_days - 1));
    let since = start_date
        .and_hms_opt(0, 0, 0)
        .expect("midnight is always valid")
        .and_utc();
    let since_bson = BsonDateTime::from_millis(since.timestamp_millis());
    let key_ids: Vec<&str> = keys.iter().map(|key| key.id.as_str()).collect();

    let service_info_map = load_user_service_info_map(state, owner_user_id).await?;
    let credential_source = resolve_credential_source(state, actor_user_id, owner_user_id).await?;

    let entries: Vec<AuditLog> = state
        .db
        .collection::<AuditLog>(AUDIT_LOG)
        .find(doc! {
            "user_id": owner_user_id,
            "api_key_id": { "$in": &key_ids },
            "event_type": {
                "$in": [
                    "proxy_request",
                    "proxy_request_denied",
                    "llm_proxy_request",
                    "llm_gateway_request",
                ]
            },
            "created_at": { "$gte": since_bson },
        })
        .sort(doc! { "created_at": 1 })
        .await?
        .try_collect()
        .await?;

    let mut usage_map: HashMap<String, ApiKeyUsageAccumulator> = keys
        .iter()
        .map(|key| (key.id.clone(), ApiKeyUsageAccumulator::new(key)))
        .collect();

    for entry in entries {
        let Some(api_key_id) = entry.api_key_id.as_ref() else {
            continue;
        };
        let Some(accumulator) = usage_map.get_mut(api_key_id) else {
            continue;
        };

        let is_error = is_error_event(entry.event_type.as_str(), entry.event_data.as_ref());

        accumulator.request_count += 1;
        if is_error {
            accumulator.error_count += 1;
        }
        accumulator.last_used_at = accumulator
            .last_used_at
            .map(|current| current.max(entry.created_at))
            .or(Some(entry.created_at));

        let bucket_key = entry.created_at.format("%Y-%m-%d").to_string();
        let bucket = accumulator
            .daily_buckets
            .entry(bucket_key)
            .or_insert((0, 0));
        bucket.0 += 1;
        if is_error {
            bucket.1 += 1;
        }

        let (service_key, service_id, service_slug, service_label) =
            extract_service_usage_info(entry.event_data.as_ref(), &service_info_map);
        let service_usage = accumulator
            .top_services
            .entry(service_key)
            .or_insert_with(|| ServiceUsageAccumulator {
                service_id,
                service_slug,
                service_label,
                ..ServiceUsageAccumulator::default()
            });
        service_usage.request_count += 1;
        if is_error {
            service_usage.error_count += 1;
        }
    }

    let mut usage: Vec<ApiKeyUsageResponse> = usage_map
        .into_values()
        .map(|accumulator| {
            let mut top_services: Vec<ApiKeyServiceUsage> = accumulator
                .top_services
                .into_values()
                .map(|service| ApiKeyServiceUsage {
                    service_id: service.service_id,
                    service_slug: service.service_slug,
                    service_label: service.service_label,
                    request_count: service.request_count,
                    error_count: service.error_count,
                })
                .collect();
            top_services.sort_by(|left, right| {
                right
                    .request_count
                    .cmp(&left.request_count)
                    .then_with(|| left.service_slug.cmp(&right.service_slug))
            });
            top_services.truncate(5);

            let mut bucket_map = accumulator.daily_buckets;
            for date in &bucket_dates {
                bucket_map.entry(date.clone()).or_insert((0, 0));
            }
            let daily_buckets = bucket_map
                .into_iter()
                .map(|(date, (request_count, error_count))| ApiKeyUsageBucket {
                    date,
                    request_count,
                    error_count,
                })
                .collect::<Vec<_>>();

            let success_count = accumulator
                .request_count
                .saturating_sub(accumulator.error_count);
            let error_rate = if accumulator.request_count == 0 {
                0.0
            } else {
                accumulator.error_count as f64 / accumulator.request_count as f64
            };

            ApiKeyUsageResponse {
                api_key_id: accumulator.api_key_id,
                api_key_name: accumulator.api_key_name,
                platform: accumulator.platform,
                request_count: accumulator.request_count,
                success_count,
                error_count: accumulator.error_count,
                error_rate,
                last_used_at: accumulator.last_used_at.map(|dt| dt.to_rfc3339()),
                top_services,
                daily_buckets,
                credential_source: credential_source.clone(),
            }
        })
        .collect();

    usage.sort_by(|left, right| {
        right
            .request_count
            .cmp(&left.request_count)
            .then_with(|| left.api_key_name.cmp(&right.api_key_name))
    });

    Ok(usage)
}

// --- Handlers ---

#[utoipa::path(
    get, operation_id = "list_api_keys",
    path = "/api/v1/api-keys",
    params(("org_id" = Option<String>, Query, description = "List keys as an organization administrator")),
    responses(
        (status = 200, description = "List of NyxID API keys", body = ApiKeyListResponse),
        (status = 401, description = "Unauthorized", body = crate::errors::ErrorResponse)
    ),
    tag = "API Keys"
)]
/// GET /api/v1/api-keys
///
/// Defaults to listing the caller's personal API keys. Pass `?org_id=X`
/// to list keys owned by an org (the caller must be an admin of that org).
pub async fn list_keys(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Query(query): Query<ApiKeyListQuery>,
) -> AppResult<Json<ApiKeyListResponse>> {
    let actor = auth_user.user_id.to_string();
    let user_id_str = if let Some(target_org_id) = query.org_id.as_deref() {
        check_organization_management(&state, &auth_user, Method::GET, "/api/v1/api-keys").await?;
        let access = org_service::resolve_owner_access(&state.db, &actor, target_org_id).await?;
        if !access.can_write() {
            return Err(AppError::OrgRoleInsufficient(
                "admin access to the target org is required to list its API keys".to_string(),
            ));
        }
        target_org_id.to_string()
    } else {
        actor.clone()
    };
    let mut keys = key_service::list_api_keys(&state.db, &user_id_str).await?;
    if user_id_str == actor && is_caller_access(&auth_user) {
        keys.retain(|key| {
            key.client_ownership
                .as_ref()
                .is_some_and(|o| Some(&o.client_id) == auth_user.oauth_client_id.as_ref())
        });
    }
    let items = enrich_api_keys_batch(&state, &actor, &keys).await?;
    Ok(Json(ApiKeyListResponse { keys: items }))
}

#[utoipa::path(
    get, operation_id = "get_api_key",
    path = "/api/v1/api-keys/{key_id}",
    params(
        ("key_id" = String, Path, description = "API key ID")
    ),
    responses(
        (status = 200, description = "API key details", body = ApiKeyResponse),
        (status = 401, description = "Unauthorized", body = crate::errors::ErrorResponse),
        (status = 404, description = "API key not found", body = crate::errors::ErrorResponse)
    ),
    tag = "API Keys"
)]
/// GET /api/v1/api-keys/{key_id}
pub async fn get_key(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(key_id): Path<String>,
) -> AppResult<Json<ApiKeyResponse>> {
    let actor = auth_user.user_id.to_string();
    if is_caller_access(&auth_user) {
        let owner = resolve_api_key_read_owner(&state, &actor, &key_id).await?;
        require_caller_key(&state, &auth_user, &owner, &key_id, Method::GET).await?;
    }
    Ok(Json(
        resolve_api_key_response(&state, &actor, &key_id).await?,
    ))
}

#[utoipa::path(
    get, operation_id = "get_api_key_authorization",
    path = "/api/v1/api-keys/{key_id}/authorization",
    params(
        ("key_id" = String, Path, description = "API key ID")
    ),
    responses(
        (status = 200, description = "Authorization evidence", body = ApiKeyAuthorizationEvidenceResponse),
        (status = 401, description = "Unauthorized", body = crate::errors::ErrorResponse),
        (status = 404, description = "API key not found", body = crate::errors::ErrorResponse)
    ),
    tag = "API Keys"
)]
/// GET /api/v1/api-keys/{key_id}/authorization
///
/// Same resolution and ACL as `GET /api/v1/api-keys/{key_id}`, projected to
/// the properties an assistant-action postcondition reader consumes.
pub async fn get_key_authorization(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(key_id): Path<String>,
) -> AppResult<Json<ApiKeyAuthorizationEvidenceResponse>> {
    let actor = auth_user.user_id.to_string();
    let response = resolve_api_key_response(&state, &actor, &key_id).await?;
    Ok(Json(
        ApiKeyAuthorizationEvidenceResponse::from_api_key_response(response),
    ))
}

/// Shared body of the two API key detail reads.
async fn resolve_api_key_response(
    state: &AppState,
    actor: &str,
    key_id: &str,
) -> AppResult<ApiKeyResponse> {
    let user_id_str = resolve_api_key_read_owner(state, actor, key_id).await?;
    let key = key_service::get_api_key(&state.db, &user_id_str, key_id).await?;
    let enriched = enrich_api_keys_batch(state, actor, &[key]).await?;
    Ok(enriched.into_iter().next().unwrap())
}

#[utoipa::path(
    get,
    path = "/api/v1/api-keys/usage",
    params(
        ("days" = Option<u32>, Query, description = "Number of trailing days to aggregate (1-30)"),
        ("org_id" = Option<String>, Query, description = "Org owner scope. When set, returns usage for org-owned keys; caller must be admin of that org.")
    ),
    responses(
        (status = 200, description = "Usage summary for the user's API keys", body = ApiKeyUsageListResponse),
        (status = 401, description = "Unauthorized", body = crate::errors::ErrorResponse),
        (status = 403, description = "Caller is not an admin of the requested org", body = crate::errors::ErrorResponse)
    ),
    tag = "API Keys"
)]
/// GET /api/v1/api-keys/usage
///
/// Defaults to aggregating usage for the caller's personal API keys. Pass
/// `?org_id=X` to aggregate usage for keys owned by an org (the caller must
/// be an admin of that org). The frontend Usage Dashboard fans out one
/// request per scope (personal + each admined org) and merges by
/// `api_key_id`, mirroring the Agent Keys table on the same page
/// (ChronoAIProject/NyxID#542).
pub async fn list_key_usage(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Query(query): Query<ApiKeyUsageListQuery>,
) -> AppResult<Json<ApiKeyUsageListResponse>> {
    let actor = auth_user.user_id.to_string();
    let owner_id = if let Some(target_org_id) = query.org_id.as_deref() {
        let access = org_service::resolve_owner_access(&state.db, &actor, target_org_id).await?;
        if !access.can_write() {
            return Err(AppError::OrgRoleInsufficient(
                "admin access to the target org is required to list its API key usage".to_string(),
            ));
        }
        target_org_id.to_string()
    } else {
        actor.clone()
    };
    let days = query.days.clamp(1, 30);
    let keys = key_service::list_api_keys(&state.db, &owner_id).await?;
    let usage = build_api_key_usage(&state, &actor, &owner_id, &keys, days).await?;
    let since = (Utc::now() - chrono::Duration::days(i64::from(days))).to_rfc3339();

    Ok(Json(ApiKeyUsageListResponse { usage, since, days }))
}

#[utoipa::path(
    get,
    path = "/api/v1/api-keys/{key_id}/usage",
    params(
        ("key_id" = String, Path, description = "API key ID"),
        ("days" = Option<u32>, Query, description = "Number of trailing days to aggregate (1-30)")
    ),
    responses(
        (status = 200, description = "Usage summary for a specific API key", body = ApiKeyUsageResponse),
        (status = 401, description = "Unauthorized", body = crate::errors::ErrorResponse),
        (status = 404, description = "API key not found", body = crate::errors::ErrorResponse)
    ),
    tag = "API Keys"
)]
/// GET /api/v1/api-keys/{key_id}/usage
pub async fn get_key_usage(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(key_id): Path<String>,
    Query(query): Query<ApiKeyUsageQuery>,
) -> AppResult<Json<ApiKeyUsageResponse>> {
    let actor = auth_user.user_id.to_string();
    let owner_id = resolve_api_key_read_owner(&state, &actor, &key_id).await?;
    let days = query.days.clamp(1, 30);
    let key = key_service::get_api_key(&state.db, &owner_id, &key_id).await?;
    let mut usage = build_api_key_usage(&state, &actor, &owner_id, &[key], days).await?;
    let response = usage
        .pop()
        .ok_or_else(|| AppError::NotFound("API key usage not found".to_string()))?;
    Ok(Json(response))
}

#[utoipa::path(
    post,
    path = "/api/v1/api-keys/scope-plan",
    request_body = ApiKeyScopePlanRequest,
    responses(
        (status = 200, description = "Complete effective grants for the selected UserService resources", body = api_key_scope_service::EffectiveScopePlan),
        (status = 400, description = "Duplicate input or unsupported owner", body = crate::errors::ErrorResponse),
        (status = 401, description = "Authentication required", body = crate::errors::ErrorResponse),
        (status = 403, description = "Selected resource or intended owner is denied", body = crate::errors::ErrorResponse),
        (status = 404, description = "Selected resource or intended owner was not found", body = crate::errors::ErrorResponse),
        (status = 409, description = "A configured route cannot be resolved", body = crate::errors::ErrorResponse)
    ),
    security(("bearer_auth" = [])),
    tag = "API Keys"
)]
/// POST /api/v1/api-keys/scope-plan
///
/// Returns a caller-scoped snapshot of the exact constrained Agent Key
/// service and node sets. The snapshot includes every active configured node
/// candidate, regardless of current online or WebSocket state. Pass its
/// `normalized_grant_digest` as `scope_plan_digest` when creating or updating
/// the key so NyxID revalidates authorization and route configuration. When
/// `selected_operations` is non-empty, the response is a v2 durable plan and
/// also binds endpoint contracts, constraints, key purpose, and finite expiry.
pub async fn plan_key_scope(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<ApiKeyScopePlanRequest>,
) -> AppResult<Json<api_key_scope_service::EffectiveScopePlan>> {
    let actor = auth_user.user_id.to_string();
    if body.target_org_id.is_some() {
        check_organization_management(
            &state,
            &auth_user,
            Method::POST,
            "/api/v1/api-keys/scope-plan",
        )
        .await?;
    } else if is_caller_access(&auth_user)
        && (body.allow_auto_connected_services
            || !body.selected_operations.is_empty()
            || body
                .selected_service_ids
                .iter()
                .any(|id| !auth_user.allowed_service_ids.contains(id)))
    {
        return Err(AppError::Forbidden(
            "Select only services approved for this app".into(),
        ));
    }
    let key_expires_at = body
        .key_expires_at
        .as_deref()
        .map(parse_expires_at)
        .transpose()?;
    let plan = if body.selected_operations.is_empty() {
        if key_expires_at.is_some() {
            return Err(AppError::ValidationError(
                "key_expires_at is only valid with selected_operations".to_string(),
            ));
        }
        api_key_scope_service::build_scope_plan(
            &state.db,
            &actor,
            body.target_org_id.as_deref(),
            &body.selected_service_ids,
            body.allow_auto_connected_services,
        )
        .await?
    } else {
        api_key_scope_service::build_scope_plan_with_operations(
            &state.db,
            &state.node_ws_manager,
            &actor,
            body.target_org_id.as_deref(),
            &body.selected_service_ids,
            &body.selected_operations,
            key_expires_at,
            body.allow_auto_connected_services,
        )
        .await?
    };
    Ok(Json(plan))
}

#[utoipa::path(
    post, operation_id = "create_api_key",
    description = "With Idempotency-Key a completed retry returns 409 with the original Agent Key ID. The full key is shown once. If lost, explicitly rotate or replace it.",
    path = "/api/v1/api-keys",
    request_body = CreateApiKeyRequest,
    params(("Idempotency-Key" = Option<String>, Header, description = "One unique key per creation. Retry the same request for 24 hours. See HTTP 409.")),
    responses(
        (status = 200, description = "Created NyxID API key (full key shown once)", body = CreateApiKeyResponse),
        (status = 400, description = "Validation error", body = crate::errors::ErrorResponse),
        (status = 401, description = "Unauthorized", body = crate::errors::ErrorResponse)
    ),
    tag = "API Keys"
)]
/// POST /api/v1/api-keys
pub async fn create_key(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    Creation(body, attempt): Creation<CreateApiKeyRequest>,
) -> AppResult<Json<CreateApiKeyResponse>> {
    auth_user.ensure_write_scope()?;
    if body.target_org_id.is_some() {
        check_organization_management(&state, &auth_user, Method::POST, "/api/v1/api-keys").await?;
    }

    if body.name.is_empty() {
        return Err(AppError::ValidationError(
            "API key name is required".to_string(),
        ));
    }

    let scheduled = !body.selected_operations.is_empty();
    let scopes = if scheduled {
        if body.scopes.as_deref().is_some_and(|value| value != "proxy") {
            return Err(AppError::ValidationError(
                "scheduled_invocation keys require scopes='proxy'".to_string(),
            ));
        }
        if body.callback_url.is_some() {
            return Err(AppError::ValidationError(
                "scheduled_invocation keys do not support callback_url".to_string(),
            ));
        }
        "proxy"
    } else {
        body.scopes.as_deref().unwrap_or("read")
    };

    let expiry = crate::services::api_key_validation::NewKeyExpiry::from_request(
        body.expires_at.as_deref(),
        body.never_expires,
    )?;

    let allow_all_services = resolve_create_allow_all(
        &body.allowed_service_ids,
        body.allow_all_services,
        "allow_all_services",
        "allowed_service_ids",
    )?;
    let allow_all_nodes = resolve_create_allow_all(
        &body.allowed_node_ids,
        body.allow_all_nodes,
        "allow_all_nodes",
        "allowed_node_ids",
    )?;

    let actor = auth_user.user_id.to_string();

    // Resolve the intended storage owner through the same typed authority as
    // scope planning. In particular, `target_org_id` must identify an org and
    // the actor must have admin access to that exact owner.
    let user_id_str = api_key_scope_service::resolve_scope_owner_id(
        &state.db,
        &actor,
        body.target_org_id.as_deref(),
    )
    .await?;

    let claim = Box::pin(idempotency_service::begin(
        &state.db,
        "api-keys",
        &auth_user,
        &user_id_str,
        attempt,
    ))
    .await?;
    let binding = auth_user
        .token_jti
        .as_deref()
        .and_then(crate::services::oauth_broker_service::caller::binding_hash);
    let (created, durable_grants) =
        if let Some(hash) = binding.filter(|_| body.target_org_id.is_none()) {
            // An explicit organization request keeps the existing owner path.
            let created = Box::pin(key_service::client_keys::issue_caller_key(
                &state.db, &auth_user, hash, &body, scopes, expiry,
            ))
            .await?;
            (created, Vec::new())
        } else if scheduled {
            if allow_all_services
                || allow_all_nodes
                || body.allow_auto_connected_services.unwrap_or(false)
            {
                return Err(AppError::ValidationError(
                    "scheduled_invocation keys require exact service and node scopes".to_string(),
                ));
            }
            let crate::services::api_key_validation::NewKeyExpiry::At(expires_at) = expiry else {
                return Err(AppError::ValidationError(
                    "scheduled_invocation keys require an explicit finite expires_at".into(),
                ));
            };
            expiry.resolve(Utc::now())?;
            let expected_digest = body.scope_plan_digest.as_deref().ok_or_else(|| {
                AppError::ValidationError(
                    "scheduled_invocation provisioning requires scope_plan_digest".to_string(),
                )
            })?;
            let provisioned = durable_operation_grant_service::provision_scheduled_key(
                &state.db,
                &state.node_ws_manager,
                &actor,
                &user_id_str,
                &body.name,
                expires_at,
                body.description.as_deref(),
                &body.allowed_service_ids,
                &body.allowed_node_ids,
                body.rate_limit_per_second,
                body.rate_limit_burst,
                body.platform.as_deref(),
                &body.selected_operations,
                expected_digest,
                Some(&audit_service::AuditActor::from_auth_user(&auth_user)),
            )
            .await?;
            let receipts = provisioned
                .grants
                .into_iter()
                .map(DurableGrantReceipt::from)
                .collect();
            (provisioned.key, receipts)
        } else {
            let created = key_service::create_api_key_with_scope_authorization(
                &state.db,
                &user_id_str,
                Some(&actor),
                &body.name,
                scopes,
                expiry,
                body.description.as_deref(),
                Some(&body.allowed_service_ids),
                Some(&body.allowed_node_ids),
                Some(allow_all_services),
                body.allow_auto_connected_services,
                Some(allow_all_nodes),
                body.rate_limit_per_second,
                body.rate_limit_burst,
                body.platform.as_deref(),
                body.callback_url.as_deref(),
                body.scope_plan_digest.as_deref(),
            )
            .await?;
            (created, Vec::new())
        };

    if let Some(claim) = claim {
        claim.complete(&created.id, true).await;
    }

    // Telemetry: api_key.created. `scope_mode` collapses the two
    // allow-all flags into a single enum: "all" when both are unrestricted,
    // "scoped" otherwise (either services or nodes are pinned).
    let scope_mode = if created.allow_all_services && created.allow_all_nodes {
        "all"
    } else {
        "scoped"
    };
    crate::telemetry::observe_and_emit(
        &state,
        &auth_user.user_id.to_string(),
        auth_user.api_key_id.as_deref(),
        &tele,
        TelemetryEvent::ApiKeyCreated {
            platform: created.platform.clone(),
            scope_mode: scope_mode.to_string(),
            rate_limit_per_second: created.rate_limit_per_second,
        },
    )
    .await;

    Ok(Json(CreateApiKeyResponse {
        id: created.id,
        name: created.name,
        description: created.description,
        key_prefix: created.key_prefix,
        full_key: created.full_key,
        scopes: created.scopes,
        created_at: created.created_at.to_rfc3339(),
        expires_at: created.expires_at.map(|value| value.to_rfc3339()),
        rotation_predecessor_id: created.rotation_predecessor_id,
        state_version: created.state_version,
        updated_at: created.updated_at.to_rfc3339(),
        allowed_service_ids: created.allowed_service_ids,
        allowed_node_ids: created.allowed_node_ids,
        allow_all_services: created.allow_all_services,
        allow_auto_connected_services: created.allow_auto_connected_services,
        allow_all_nodes: created.allow_all_nodes,
        rate_limit_per_second: created.rate_limit_per_second,
        rate_limit_burst: created.rate_limit_burst,
        platform: created.platform,
        purpose: created.purpose,
        scheduled_write_enabled: created.scheduled_write_enabled,
        durable_grants,
    }))
}

#[utoipa::path(
    put, operation_id = "update_api_key",
    path = "/api/v1/api-keys/{key_id}",
    params(
        ("key_id" = String, Path, description = "API key ID")
    ),
    request_body = UpdateApiKeyRequest,
    responses(
        (status = 200, description = "Updated API key", body = ApiKeyResponse),
        (status = 401, description = "Unauthorized", body = crate::errors::ErrorResponse),
        (status = 404, description = "API key not found", body = crate::errors::ErrorResponse)
    ),
    tag = "API Keys"
)]
/// PUT /api/v1/api-keys/{key_id}
pub async fn update_key(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(key_id): Path<String>,
    Json(body): Json<UpdateApiKeyRequest>,
) -> AppResult<Json<ApiKeyResponse>> {
    auth_user.ensure_write_scope()?;

    let actor = auth_user.user_id.to_string();
    let user_id_str = resolve_api_key_write_owner(&state, &actor, &key_id).await?;

    let updated = key_service::update_api_key_scope_with_scope_authorization(
        &state.db,
        &user_id_str,
        Some(&actor),
        &key_id,
        body.name.as_deref(),
        body.description.as_deref(),
        body.scopes.as_deref(),
        body.allowed_service_ids.as_deref(),
        body.allowed_node_ids.as_deref(),
        body.allow_all_services,
        body.allow_auto_connected_services,
        body.allow_all_nodes,
        body.rate_limit_per_second,
        body.rate_limit_burst,
        body.platform.as_ref().map(|platform| platform.as_deref()),
        body.callback_url.as_ref().map(|url| url.as_deref()),
        body.scope_plan_digest.as_deref(),
    )
    .await?;

    let enriched = enrich_api_keys_batch(&state, &actor, &[updated]).await?;
    Ok(Json(enriched.into_iter().next().unwrap()))
}

#[utoipa::path(
    delete, operation_id = "delete_api_key",
    path = "/api/v1/api-keys/{key_id}",
    params(
        ("key_id" = String, Path, description = "API key ID")
    ),
    responses(
        (status = 200, description = "API key deleted", body = DeleteApiKeyResponse),
        (status = 401, description = "Unauthorized", body = crate::errors::ErrorResponse),
        (status = 404, description = "API key not found", body = crate::errors::ErrorResponse)
    ),
    tag = "API Keys"
)]
/// DELETE /api/v1/api-keys/{key_id}
pub async fn delete_key(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    Path(key_id): Path<String>,
) -> AppResult<Json<DeleteApiKeyResponse>> {
    auth_user.ensure_write_scope()?;

    let actor = auth_user.user_id.to_string();
    let user_id_str = resolve_api_key_write_owner(&state, &actor, &key_id).await?;

    require_caller_key(&state, &auth_user, &user_id_str, &key_id, Method::DELETE).await?;
    // Look up platform before delete so we can attribute the event. The
    // delete path only carries `key_id`, so the record must be fetched while
    // it still exists.
    let pre_delete = key_service::get_api_key(&state.db, &user_id_str, &key_id)
        .await
        .ok();
    super::assistant_nyxagent::survivor::cancel_before_revocation(
        &state,
        &user_id_str,
        mongodb::bson::doc! {"user_id":&user_id_str,"credential_api_key_id":&key_id},
    )
    .await;
    let pre_delete_platform = pre_delete.and_then(|key| key.platform);

    key_service::delete_api_key(&state.db, &user_id_str, &key_id).await?;

    // Telemetry: api_key.deleted.
    crate::telemetry::observe_and_emit(
        &state,
        &actor,
        auth_user.api_key_id.as_deref(),
        &tele,
        TelemetryEvent::ApiKeyDeleted {
            platform: pre_delete_platform,
        },
    )
    .await;

    Ok(Json(DeleteApiKeyResponse {
        message: "API key deleted".to_string(),
    }))
}

#[utoipa::path(
    post,
    path = "/api/v1/api-keys/{key_id}/rotate",
    description = "The new full key is shown once. Idempotency-Key cannot replay it. Check the key list after a lost answer before explicitly rotating or replacing the credential.",
    params(
        ("key_id" = String, Path, description = "API key ID")
    ),
    responses(
        (status = 200, description = "Rotated API key (new full key shown once)", body = CreateApiKeyResponse),
        (status = 401, description = "Unauthorized", body = crate::errors::ErrorResponse),
        (status = 404, description = "API key not found", body = crate::errors::ErrorResponse)
    ),
    tag = "API Keys"
)]
/// POST /api/v1/api-keys/{key_id}/rotate
pub async fn rotate_key(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    Path(key_id): Path<String>,
) -> AppResult<Json<CreateApiKeyResponse>> {
    auth_user.ensure_write_scope()?;

    let actor = auth_user.user_id.to_string();
    let user_id_str = resolve_api_key_write_owner(&state, &actor, &key_id).await?;
    super::assistant_nyxagent::survivor::cancel_before_revocation(
        &state,
        &user_id_str,
        mongodb::bson::doc! {"user_id":&user_id_str,"credential_api_key_id":&key_id},
    )
    .await;
    let created = key_service::rotate_api_key_with_scope_authorization(
        &state.db,
        &state.encryption_keys,
        &user_id_str,
        Some(&actor),
        &key_id,
    )
    .await?;

    // Telemetry: api_key.rotated.
    emit_event(
        state.telemetry.as_deref(),
        &actor,
        auth_user.api_key_id.as_deref(),
        &tele,
        TelemetryEvent::ApiKeyRotated {
            platform: created.platform.clone(),
        },
    )
    .await;

    Ok(Json(CreateApiKeyResponse {
        id: created.id,
        name: created.name,
        description: created.description,
        key_prefix: created.key_prefix,
        full_key: created.full_key,
        scopes: created.scopes,
        created_at: created.created_at.to_rfc3339(),
        expires_at: created.expires_at.map(|value| value.to_rfc3339()),
        rotation_predecessor_id: created.rotation_predecessor_id,
        state_version: created.state_version,
        updated_at: created.updated_at.to_rfc3339(),
        allowed_service_ids: created.allowed_service_ids,
        allowed_node_ids: created.allowed_node_ids,
        allow_all_services: created.allow_all_services,
        allow_auto_connected_services: created.allow_auto_connected_services,
        allow_all_nodes: created.allow_all_nodes,
        rate_limit_per_second: created.rate_limit_per_second,
        rate_limit_burst: created.rate_limit_burst,
        platform: created.platform,
        purpose: created.purpose,
        scheduled_write_enabled: created.scheduled_write_enabled,
        durable_grants: Vec::new(),
    }))
}

#[utoipa::path(
    get,
    path = "/api/v1/api-keys/{key_id}/durable-grants",
    params(
        ("key_id" = String, Path, description = "Scheduled API key ID"),
        DurableGrantListQuery
    ),
    responses(
        (status = 200, description = "Durable grant receipts", body = DurableGrantListResponse),
        (status = 401, description = "Unauthorized", body = crate::errors::ErrorResponse),
        (status = 403, description = "Organization admin access required", body = crate::errors::ErrorResponse),
        (status = 404, description = "API key not found", body = crate::errors::ErrorResponse)
    ),
    security(("bearer_auth" = [])),
    tag = "API Keys"
)]
pub async fn list_durable_grants(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(key_id): Path<String>,
    Query(query): Query<DurableGrantListQuery>,
) -> AppResult<Json<DurableGrantListResponse>> {
    let actor = auth_user.user_id.to_string();
    let owner = resolve_api_key_write_owner(&state, &actor, &key_id).await?;
    let grants = durable_operation_grant_service::list_grants(
        &state.db,
        &owner,
        &key_id,
        query.include_revoked,
    )
    .await?
    .into_iter()
    .map(DurableGrantReceipt::from)
    .collect();
    Ok(Json(DurableGrantListResponse { grants }))
}

#[utoipa::path(
    post,
    path = "/api/v1/api-keys/{key_id}/durable-grants/{grant_id}/revoke",
    params(
        ("key_id" = String, Path, description = "Scheduled API key ID"),
        ("grant_id" = String, Path, description = "Durable grant ID")
    ),
    responses(
        (status = 200, description = "Revoked durable grant receipt", body = DurableGrantReceipt),
        (status = 401, description = "Unauthorized", body = crate::errors::ErrorResponse),
        (status = 403, description = "Organization admin access required", body = crate::errors::ErrorResponse),
        (status = 404, description = "Active durable grant not found", body = crate::errors::ErrorResponse)
    ),
    security(("bearer_auth" = [])),
    tag = "API Keys"
)]
pub async fn revoke_durable_grant(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path((key_id, grant_id)): Path<(String, String)>,
) -> AppResult<Json<DurableGrantReceipt>> {
    auth_user.ensure_write_scope()?;
    let actor = auth_user.user_id.to_string();
    let owner = resolve_api_key_write_owner(&state, &actor, &key_id).await?;
    let grant = durable_operation_grant_service::revoke_grant(
        &state.db,
        &owner,
        &key_id,
        &grant_id,
        &audit_service::AuditActor::from_auth_user(&auth_user),
    )
    .await?;
    Ok(Json(grant.into()))
}

#[utoipa::path(
    post,
    path = "/api/v1/api-keys/{key_id}/durable-grants/reauthorize",
    params(("key_id" = String, Path, description = "Scheduled API key ID")),
    request_body = ReauthorizeDurableGrantsRequest,
    responses(
        (status = 200, description = "Replacement durable grant receipts", body = DurableGrantListResponse),
        (status = 400, description = "Invalid durable operation selection", body = crate::errors::ErrorResponse),
        (status = 401, description = "Unauthorized", body = crate::errors::ErrorResponse),
        (status = 403, description = "Organization admin access required", body = crate::errors::ErrorResponse),
        (status = 409, description = "Scope plan is stale", body = crate::errors::ErrorResponse)
    ),
    security(("bearer_auth" = [])),
    tag = "API Keys"
)]
pub async fn reauthorize_durable_grants(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(key_id): Path<String>,
    Json(body): Json<ReauthorizeDurableGrantsRequest>,
) -> AppResult<Json<DurableGrantListResponse>> {
    auth_user.ensure_write_scope()?;
    let actor = auth_user.user_id.to_string();
    let owner = resolve_api_key_write_owner(&state, &actor, &key_id).await?;
    let grants = durable_operation_grant_service::reauthorize_scheduled_key(
        &state.db,
        &state.node_ws_manager,
        &audit_service::AuditActor::from_auth_user(&auth_user),
        &owner,
        &key_id,
        &body.selected_operations,
        &body.scope_plan_digest,
    )
    .await?;
    let receipts: Vec<DurableGrantReceipt> =
        grants.into_iter().map(DurableGrantReceipt::from).collect();
    Ok(Json(DurableGrantListResponse { grants: receipts }))
}

/// GET /api/v1/api-keys/{key_id}/operations
///
/// Per-service operation choices for an ordinary Agent Key: every service it
/// may use, with the current selection and revision.
#[utoipa::path(
    get, path = "/api/v1/api-keys/{key_id}/operations",
    params(("key_id" = String, Path)),
    responses((status = 200, body = [crate::services::agent_operation_scope_service::ServiceOptions])),
    tag = "API Keys"
)]
pub async fn list_key_operations(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(key_id): Path<String>,
) -> AppResult<Json<Vec<crate::services::agent_operation_scope_service::ServiceOptions>>> {
    Ok(Json(
        Box::pin(crate::services::agent_operation_scope_service::key_options(
            &state.db,
            &auth_user.user_id.to_string(),
            &key_id,
        ))
        .await?,
    ))
}

/// PUT /api/v1/api-keys/{key_id}/operations/{service_id}
///
/// Save the operations this key may call on one service. `all_operations`
/// removes the restriction; an empty selection denies every operation.
#[utoipa::path(
    put, path = "/api/v1/api-keys/{key_id}/operations/{service_id}",
    params(("key_id" = String, Path), ("service_id" = String, Path)),
    request_body = crate::api_docs::OperationSelection,
    responses((status = 200, body = crate::api_docs::OperationRevision), (status = 409, description = "Stale operation selection")),
    tag = "API Keys"
)]
pub async fn set_key_operations_http(
    state: State<AppState>,
    auth_user: AuthUser,
    path: Path<(String, String)>,
    payload: Result<Json<serde_json::Value>, axum::extract::rejection::JsonRejection>,
) -> AppResult<Json<serde_json::Value>> {
    let body = crate::services::agent_operation_scope_service::parse_selection_json(payload)?;
    set_key_operations(state, auth_user, path, Json(body)).await
}

pub async fn set_key_operations(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path((key_id, service_id)): Path<(String, String)>,
    Json(body): Json<crate::models::agent_operation_scope::OperationSelection>,
) -> AppResult<Json<serde_json::Value>> {
    let (key, revision) = Box::pin(crate::services::agent_operation_scope_service::set_key(
        &state.db,
        &auth_user.user_id.to_string(),
        &key_id,
        &service_id,
        &body,
    ))
    .await?;
    Ok(Json(serde_json::json!({
        "api_key_id": key.id,
        "service_id": service_id,
        "revision": revision,
        "all_operations": !key.assistant_operation_scopes.contains_key(&service_id),
    })))
}

#[cfg(test)]
mod tests {
    use super::{
        ApiKeyResponse, UpdateApiKeyRequest, extract_response_status, is_error_event,
        parse_expires_at, usage_date_range,
    };
    use chrono::{Duration, NaiveDate, Utc};
    use serde_json::json;

    #[test]
    fn api_key_read_response_exposes_lineage_without_secret_material() {
        let response = ApiKeyResponse {
            created_by_app: None,
            renewable_until: None,
            assistant_conversation_id: None,
            id: "successor-id".to_string(),
            name: "rotated-key".to_string(),
            description: None,
            key_prefix: "nyxid_ag_public".to_string(),
            scopes: "proxy".to_string(),
            last_used_at: None,
            expires_at: None,
            is_active: true,
            created_at: "2026-08-11T00:00:00Z".to_string(),
            rotation_predecessor_id: Some("predecessor-id".to_string()),
            state_version: 1,
            updated_at: Some("2026-08-11T00:00:00Z".to_string()),
            allowed_service_ids: Vec::new(),
            allowed_node_ids: Vec::new(),
            allow_all_services: true,
            allow_auto_connected_services: false,
            allow_all_nodes: true,
            allowed_services: Vec::new(),
            allowed_nodes: Vec::new(),
            rate_limit_per_second: None,
            rate_limit_burst: None,
            platform: Some("codex".to_string()),
            callback_url: None,
            purpose: Default::default(),
            scheduled_write_enabled: false,
            bindings_count: 0,
            credential_source:
                crate::handlers::user_services_handler::CredentialSourceResponse::Personal,
        };

        let json = serde_json::to_value(response).expect("serialize API key read response");
        assert_eq!(json["rotation_predecessor_id"], "predecessor-id");
        assert_eq!(json["state_version"], 1);
        assert_eq!(json["updated_at"], "2026-08-11T00:00:00Z");
        assert!(json.get("full_key").is_none());
        assert!(json.get("key_hash").is_none());
        assert!(json.get("secret").is_none());
    }

    /// An `ApiKeyResponse` whose owner used three supported free-text fields
    /// in ways that match the evidence reader's secret-shape tripwire: a
    /// description mentioning a bearer token, a scoped service whose own
    /// `UserEndpoint.label` is `Bearer Bot`, and a node display name.
    fn poisoned_api_key_response(state_version: i64) -> ApiKeyResponse {
        ApiKeyResponse {
            created_by_app: None,
            renewable_until: None,
            assistant_conversation_id: None,
            id: "key-1".to_string(),
            name: "release-agent".to_string(),
            description: Some("rotate when the Bearer sk-live-abc123 header expires".to_string()),
            key_prefix: "nyxid_ag_public".to_string(),
            scopes: "proxy".to_string(),
            last_used_at: None,
            expires_at: None,
            is_active: true,
            created_at: "2026-08-11T00:00:00Z".to_string(),
            rotation_predecessor_id: (state_version >= 1).then(|| "predecessor-id".to_string()),
            state_version,
            updated_at: (state_version >= 1).then(|| "2026-08-11T00:00:00Z".to_string()),
            allowed_service_ids: vec!["service-1".to_string()],
            allowed_node_ids: vec!["node-1".to_string()],
            allow_all_services: false,
            allow_auto_connected_services: false,
            allow_all_nodes: false,
            allowed_services: vec![super::AllowedServiceInfo {
                id: "service-1".to_string(),
                slug: "example".to_string(),
                label: "Bearer Bot".to_string(),
                catalog_service_name: None,
                auto_connected: false,
            }],
            allowed_nodes: vec![super::AllowedNodeInfo {
                id: "node-1".to_string(),
                name: "Bearer Bot node".to_string(),
                status: "online".to_string(),
            }],
            rate_limit_per_second: None,
            rate_limit_burst: None,
            platform: Some("codex".to_string()),
            callback_url: None,
            purpose: Default::default(),
            scheduled_write_enabled: false,
            bindings_count: 0,
            credential_source:
                crate::handlers::user_services_handler::CredentialSourceResponse::Personal,
        }
    }

    /// The hazard the projection exists for: the full detail response *does*
    /// trip the evidence reader's scan, so serving it as `key.create` /
    /// `key.rotate` evidence would make those keys permanently unverifiable.
    #[test]
    fn full_api_key_response_trips_the_aevatar_secret_scan() {
        let json = serde_json::to_value(poisoned_api_key_response(1)).unwrap();
        assert!(
            crate::test_utils::aevatar_secret_free_violation(&json).is_some(),
            "expected the full API key detail response to be rejected by the evidence scan"
        );
    }

    #[test]
    fn api_key_authorization_evidence_is_secret_free_for_a_poisoned_key() {
        let evidence = serde_json::to_value(
            super::ApiKeyAuthorizationEvidenceResponse::from_api_key_response(
                poisoned_api_key_response(1),
            ),
        )
        .unwrap();

        assert_eq!(
            crate::test_utils::aevatar_secret_free_violation(&evidence),
            None,
            "authorization evidence must never carry a secret-shaped value"
        );

        let properties: std::collections::BTreeSet<&str> = evidence
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            properties,
            [
                "allow_all_nodes",
                "allow_all_services",
                "allow_auto_connected_services",
                "allowed_node_ids",
                "allowed_service_ids",
                "created_at",
                "id",
                "is_active",
                "name",
                "platform",
                "rotation_predecessor_id",
                "scopes",
                "state_version",
                "updated_at",
            ]
            .into_iter()
            .collect::<std::collections::BTreeSet<&str>>()
        );
    }

    /// A pre-lineage row must omit the trio entirely. Emitting
    /// `state_version: 0` alongside two nulls reads to the evidence parser as
    /// a present-but-invalid lineage and rejects the whole document.
    #[test]
    fn api_key_authorization_evidence_omits_the_lineage_trio_for_legacy_rows() {
        let evidence = serde_json::to_value(
            super::ApiKeyAuthorizationEvidenceResponse::from_api_key_response(
                poisoned_api_key_response(0),
            ),
        )
        .unwrap();

        for property in ["rotation_predecessor_id", "state_version", "updated_at"] {
            assert!(
                evidence.get(property).is_none(),
                "legacy rows must omit {property} rather than serialize a zero-version trio"
            );
        }
    }

    /// The same row today, straight off `GET /api/v1/api-keys/{id}`: all three
    /// present, `state_version` zero. Documented so the projection's reason to
    /// exist stays visible if anyone changes the detail response.
    #[test]
    fn full_api_key_response_still_emits_a_zero_version_lineage_trio() {
        let json = serde_json::to_value(poisoned_api_key_response(0)).unwrap();
        assert_eq!(json["state_version"], 0);
        assert_eq!(json["rotation_predecessor_id"], serde_json::Value::Null);
        assert_eq!(json["updated_at"], serde_json::Value::Null);
    }

    #[tokio::test]
    async fn org_rotation_passes_actor_scope_into_the_transaction() {
        use crate::errors::AppError;
        use crate::models::api_key::{ApiKey, COLLECTION_NAME as API_KEYS};
        use crate::models::org_membership::{COLLECTION_NAME as ORG_MEMBERSHIPS, OrgRole};
        use crate::models::user::{COLLECTION_NAME as USERS, User, UserType};
        use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};
        use crate::test_utils::{
            connect_transaction_test_database, test_app_state, test_auth_user, test_membership,
            test_user, test_user_service,
        };
        use axum::extract::{Path, State};

        let db = connect_transaction_test_database("api_keys_org_rotate_actor_scope").await;
        let actor_id = uuid::Uuid::new_v4().to_string();
        let org_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let endpoint_id = uuid::Uuid::new_v4().to_string();
        let key_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_many([
                test_user(&actor_id, UserType::Person),
                test_user(&org_id, UserType::Org),
            ])
            .await
            .unwrap();
        db.collection(ORG_MEMBERSHIPS)
            .insert_one(test_membership(
                &org_id,
                &actor_id,
                OrgRole::Admin,
                Some(vec!["different-service".to_string()]),
            ))
            .await
            .unwrap();
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(test_user_service(
                &service_id,
                &org_id,
                "org-service",
                &endpoint_id,
                None,
                None,
            ))
            .await
            .unwrap();
        let now = Utc::now();
        db.collection::<ApiKey>(API_KEYS)
            .insert_one(ApiKey {
                permission_policy_id: None,
                id: key_id.clone(),
                user_id: org_id,
                name: "org-agent".to_string(),
                key_prefix: "nyxid_ag_public".to_string(),
                key_hash: "secret-hash-not-returned".to_string(),
                scopes: "proxy".to_string(),
                last_used_at: None,
                expires_at: None,
                is_active: true,
                created_at: now,
                rotation_predecessor_id: None,
                client_ownership: None,
                machine_external_grants_present: false,
                state_version: 1,
                updated_at: Some(now),
                description: None,
                allowed_service_ids: vec![service_id],
                allowed_platform_service_ids: Vec::new(),
                assistant_group_id: None,
                assistant_agent_owner_id: None,
                assistant_operation_scopes: Default::default(),
                allowed_node_ids: Vec::new(),
                allow_all_services: false,
                allow_auto_connected_services: false,
                allow_all_nodes: true,
                rate_limit_per_second: None,
                rate_limit_burst: None,
                platform: Some("codex".to_string()),
                callback_url: None,
                purpose: Default::default(),
                scheduled_write_enabled: false,
            })
            .await
            .unwrap();

        let error = super::rotate_key(
            State(test_app_state(db)),
            test_auth_user(&actor_id),
            crate::telemetry::TelemetryContext::default(),
            Path(key_id),
        )
        .await
        .expect_err("transaction must enforce the actor's current service scope");
        assert!(matches!(error, AppError::ValidationError(_)));
    }

    #[test]
    fn parse_expires_at_accepts_future_rfc3339() {
        let future = (Utc::now() + Duration::days(7)).to_rfc3339();
        assert!(parse_expires_at(&future).is_ok());
    }

    #[test]
    fn parse_expires_at_accepts_past_dates_string_validation_is_handler_responsibility() {
        // parse_expires_at itself only parses; the handler enforces "must be in the future".
        assert!(parse_expires_at("2020-01-01").is_ok());
    }

    #[test]
    fn parse_expires_at_rejects_garbage() {
        assert!(parse_expires_at("not-a-date").is_err());
    }

    #[test]
    fn usage_date_range_returns_seven_contiguous_days() {
        let today = NaiveDate::from_ymd_opt(2026, 4, 15).unwrap();
        let dates = usage_date_range(today, 7);
        assert_eq!(
            dates,
            vec![
                "2026-04-09",
                "2026-04-10",
                "2026-04-11",
                "2026-04-12",
                "2026-04-13",
                "2026-04-14",
                "2026-04-15",
            ],
        );
    }

    #[test]
    fn usage_date_range_handles_single_day() {
        let today = NaiveDate::from_ymd_opt(2026, 4, 15).unwrap();
        assert_eq!(usage_date_range(today, 1), vec!["2026-04-15"]);
    }

    #[test]
    fn usage_date_range_clamps_zero_to_today_only() {
        let today = NaiveDate::from_ymd_opt(2026, 4, 15).unwrap();
        assert_eq!(usage_date_range(today, 0), vec!["2026-04-15"]);
    }

    #[test]
    fn usage_date_range_spans_month_boundary() {
        let today = NaiveDate::from_ymd_opt(2026, 5, 2).unwrap();
        let dates = usage_date_range(today, 7);
        assert_eq!(
            dates,
            vec![
                "2026-04-26",
                "2026-04-27",
                "2026-04-28",
                "2026-04-29",
                "2026-04-30",
                "2026-05-01",
                "2026-05-02",
            ],
        );
    }

    #[test]
    fn platform_absent_means_no_change() {
        let req: UpdateApiKeyRequest = serde_json::from_str(r#"{"name": "k"}"#).unwrap();
        assert!(req.platform.is_none());
    }

    mod create_scope_defaults {
        use super::super::create_key;
        use crate::AppState;
        use crate::models::api_key::{ApiKey, COLLECTION_NAME as API_KEYS};
        use crate::models::node::{COLLECTION_NAME as NODES, Node, NodeMetrics, NodeStatus};
        use crate::models::user::{COLLECTION_NAME as USERS, User, UserType};
        use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};
        use crate::test_utils::{
            connect_test_database, test_app_state, test_user, test_user_service,
        };
        use axum::{
            Router,
            body::{Body, to_bytes},
            http::{Request, StatusCode},
            routing::post,
        };
        use chrono::Utc;
        use mongodb::bson::doc;
        use serde_json::{Value, json};
        use tower::ServiceExt;
        use uuid::Uuid;

        fn access_token(state: &AppState, user_id: &str) -> String {
            crate::crypto::jwt::generate_access_token(
                &state.jwt_keys,
                &state.config,
                &Uuid::parse_str(user_id).expect("valid user id"),
                "",
                None,
                None,
                None,
                None,
                None,
            )
            .expect("sign test access token")
        }

        async fn post_create(state: &AppState, user_id: &str, body: Value) -> (StatusCode, Value) {
            let app = Router::new()
                .route("/api-keys", post(create_key))
                .with_state(state.clone());
            let response = app
                .oneshot(
                    Request::post("/api-keys")
                        .header(
                            "authorization",
                            format!("Bearer {}", access_token(state, user_id)),
                        )
                        .header("content-type", "application/json")
                        .body(Body::from(body.to_string()))
                        .expect("build create request"),
                )
                .await
                .expect("create route response");
            let status = response.status();
            let bytes = to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("read create response");
            let body = serde_json::from_slice(&bytes).expect("create response is JSON");
            if status == StatusCode::OK {
                crate::api_docs::contract_tests::check_json(
                    "/api/v1/api-keys",
                    "post",
                    "200",
                    &body,
                );
            }
            (status, body)
        }

        fn test_node(owner_id: &str) -> Node {
            let now = Utc::now();
            Node {
                machine: None,
                machine_confirm: Default::default(),
                allow_single_user_saved_logins: false,
                id: Uuid::new_v4().to_string(),
                user_id: owner_id.to_string(),
                name: "scoped-node".to_string(),
                status: NodeStatus::Online,
                auth_token_hash: "auth-hash".to_string(),
                signing_secret_encrypted: None,
                signing_secret_context_version: None,
                signing_secret_hash: "signing-hash".to_string(),
                last_heartbeat_at: Some(now),
                connected_at: Some(now),
                metadata: None,
                metrics: NodeMetrics::default(),
                connection_owner: None,
                is_active: true,
                created_at: now,
                updated_at: now,
            }
        }

        #[tokio::test]
        async fn create_expiry_response_matches_stored_defaults_explicit_precision_and_rotation() {
            let db =
                crate::test_utils::connect_transaction_test_database("w9_expiry_response").await;
            let actor = Uuid::new_v4().to_string();
            db.collection::<User>(USERS)
                .insert_one(test_user(&actor, UserType::Person))
                .await
                .unwrap();
            let state = test_app_state(db.clone());
            for extra in [
                json!({}),
                json!({"expires_at": null}),
                json!({"expires_at": ""}),
                json!({"allow_all_services": false, "allow_all_nodes": false}),
                json!({"expires_at": "2099-01-01T01:02:03.123456789Z"}),
                json!({"never_expires": true, "allow_all_services": true, "allow_all_nodes": true}),
            ] {
                let mut body = json!({"name": "lifetime", "scopes": "read"});
                body.as_object_mut()
                    .unwrap()
                    .extend(extra.as_object().unwrap().clone());
                let (status, response) = post_create(&state, &actor, body).await;
                assert_eq!(status, StatusCode::OK, "{response}");
                let stored = db
                    .collection::<ApiKey>(API_KEYS)
                    .find_one(doc! {"_id": response["id"].as_str().unwrap()})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    response["expires_at"],
                    json!(stored.expires_at.map(|value| value.to_rfc3339()))
                );
                if extra["never_expires"] == true {
                    assert!(stored.expires_at.is_none());
                    assert!(stored.allow_all_services && stored.allow_all_nodes);
                } else if extra["expires_at"]
                    .as_str()
                    .is_some_and(|value| !value.is_empty())
                {
                    assert_eq!(response["expires_at"], "2099-01-01T01:02:03.123+00:00");
                } else {
                    assert_eq!(
                        stored.expires_at.unwrap(),
                        mongodb::bson::DateTime::from_chrono(
                            stored.created_at + chrono::Duration::days(90)
                        )
                        .to_chrono()
                    );
                }
                if extra["never_expires"] != true {
                    assert!(!stored.allow_all_services && !stored.allow_all_nodes);
                }
                let rotated = super::super::rotate_key(
                    axum::extract::State(state.clone()),
                    crate::test_utils::test_auth_user(&actor),
                    crate::telemetry::TelemetryContext::default(),
                    axum::extract::Path(stored.id.clone()),
                )
                .await
                .unwrap()
                .0;
                assert_eq!(
                    rotated.expires_at,
                    response["expires_at"].as_str().map(str::to_owned)
                );
                let successor = db
                    .collection::<ApiKey>(API_KEYS)
                    .find_one(doc! {"_id": rotated.id})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(successor.expires_at, stored.expires_at);
                assert_eq!(successor.allow_all_services, stored.allow_all_services);
                assert_eq!(successor.allow_all_nodes, stored.allow_all_nodes);
            }
            let before = db
                .collection::<ApiKey>(API_KEYS)
                .count_documents(doc! {})
                .await
                .unwrap();
            for extra in [
                json!({"never_expires": true, "expires_at": "2099-01-01"}),
                json!({"expires_at": "2000-01-01"}),
            ] {
                let mut body = json!({"name": "invalid"});
                body.as_object_mut()
                    .unwrap()
                    .extend(extra.as_object().unwrap().clone());
                assert_eq!(
                    post_create(&state, &actor, body).await.0,
                    StatusCode::BAD_REQUEST
                );
            }
            assert_eq!(
                db.collection::<ApiKey>(API_KEYS)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                before
            );
        }

        #[tokio::test]
        async fn post_create_derives_fail_closed_scope_gates() {
            let Some(db) = connect_test_database("api_key_create_scope_defaults").await else {
                eprintln!("skipping API key handler test: no local MongoDB available");
                return;
            };

            let actor_id = Uuid::new_v4().to_string();
            db.collection::<User>(USERS)
                .insert_one(test_user(&actor_id, UserType::Person))
                .await
                .expect("insert actor");

            let service = test_user_service(
                &Uuid::new_v4().to_string(),
                &actor_id,
                "scoped-service",
                &Uuid::new_v4().to_string(),
                None,
                None,
            );
            let node = test_node(&actor_id);
            db.collection::<UserService>(USER_SERVICES)
                .insert_one(&service)
                .await
                .expect("insert service");
            db.collection::<Node>(NODES)
                .insert_one(&node)
                .await
                .expect("insert node");

            let state = test_app_state(db.clone());
            let (status, scoped) = post_create(
                &state,
                &actor_id,
                json!({
                    "name": "scoped-key",
                    "scopes": "proxy",
                    "allowed_service_ids": [&service.id],
                    "allowed_node_ids": [&node.id]
                }),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "unexpected response: {scoped}");
            assert_eq!(scoped["allow_all_services"], false);
            assert_eq!(scoped["allow_all_nodes"], false);
            assert_eq!(scoped["allowed_service_ids"], json!([&service.id]));
            assert_eq!(scoped["allowed_node_ids"], json!([&node.id]));

            let stored = db
                .collection::<ApiKey>(API_KEYS)
                .find_one(doc! { "_id": scoped["id"].as_str().expect("created key id") })
                .await
                .expect("query created key")
                .expect("created key is persisted");
            assert!(!stored.allow_all_services);
            assert!(!stored.allow_all_nodes);
            assert_eq!(stored.allowed_service_ids, vec![service.id.clone()]);
            assert_eq!(stored.allowed_node_ids, vec![node.id.clone()]);

            let (status, unscoped) = post_create(
                &state,
                &actor_id,
                json!({"name": "unscoped-key", "scopes": "proxy"}),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "unexpected response: {unscoped}");
            assert_eq!(unscoped["allow_all_services"], false);
            assert_eq!(unscoped["allow_all_nodes"], false);

            let (status, service_conflict) = post_create(
                &state,
                &actor_id,
                json!({
                    "name": "service-conflict",
                    "allowed_service_ids": [&service.id],
                    "allow_all_services": true
                }),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(service_conflict["error"], "validation_error");

            let (status, node_conflict) = post_create(
                &state,
                &actor_id,
                json!({
                    "name": "node-conflict",
                    "allowed_node_ids": [&node.id],
                    "allow_all_nodes": true
                }),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(node_conflict["error"], "validation_error");
        }
    }

    // Regression tests for ChronoAIProject/NyxID#542: the Usage Dashboard
    // omitted shared org-owned agent keys because `list_key_usage` ignored
    // the `org_id` query param. These tests pin the four scopes the
    // frontend now fans out across (personal, admin-of-org, member-of-org,
    // non-member-of-org) so the gate stays in lock-step with `list_keys`.
    mod list_key_usage_org_scope {
        use super::super::*;
        use crate::handlers::user_services_handler::CredentialSourceResponse;
        use crate::models::api_key::{ApiKey, COLLECTION_NAME as API_KEYS};
        use crate::models::org_membership::{
            COLLECTION_NAME as ORG_MEMBERSHIPS, OrgMembership, OrgRole,
        };
        use crate::models::user::{COLLECTION_NAME as USERS, User, UserType};
        use crate::test_utils::{
            connect_test_database, test_app_state, test_auth_user, test_membership, test_user,
        };
        use axum::Json;
        use axum::extract::{Query, State};
        use chrono::Utc;
        use uuid::Uuid;

        fn fixture_api_key(id: &str, owner_user_id: &str, name: &str) -> ApiKey {
            ApiKey {
                permission_policy_id: None,
                id: id.to_string(),
                user_id: owner_user_id.to_string(),
                name: name.to_string(),
                key_prefix: "nyxid_ag_test".to_string(),
                key_hash: "0123456789abcdef".to_string(),
                scopes: String::new(),
                callback_url: None,
                description: None,
                is_active: true,
                created_at: Utc::now(),
                rotation_predecessor_id: None,
                client_ownership: None,
                machine_external_grants_present: false,
                state_version: 1,
                updated_at: Some(Utc::now()),
                last_used_at: None,
                expires_at: None,
                allow_all_services: true,
                allow_auto_connected_services: false,
                allow_all_nodes: true,
                allowed_service_ids: Vec::new(),
                allowed_platform_service_ids: Vec::new(),
                assistant_group_id: None,
                assistant_agent_owner_id: None,
                assistant_operation_scopes: Default::default(),
                allowed_node_ids: Vec::new(),
                rate_limit_per_second: None,
                rate_limit_burst: None,
                platform: None,
                purpose: Default::default(),
                scheduled_write_enabled: false,
            }
        }

        async fn seed_actor_and_org_with_keys(
            db: &mongodb::Database,
        ) -> (String, String, String, String) {
            let actor_id = Uuid::new_v4().to_string();
            let org_id = Uuid::new_v4().to_string();
            let personal_key_id = Uuid::new_v4().to_string();
            let org_key_id = Uuid::new_v4().to_string();

            db.collection::<User>(USERS)
                .insert_one(test_user(&actor_id, UserType::Person))
                .await
                .expect("insert actor");
            db.collection::<User>(USERS)
                .insert_one(test_user(&org_id, UserType::Org))
                .await
                .expect("insert org");
            db.collection::<ApiKey>(API_KEYS)
                .insert_many([
                    fixture_api_key(&personal_key_id, &actor_id, "personal-agent"),
                    fixture_api_key(&org_key_id, &org_id, "shared-org-agent"),
                ])
                .await
                .expect("insert api keys");

            (actor_id, org_id, personal_key_id, org_key_id)
        }

        #[tokio::test]
        async fn list_and_detail_use_the_issue_time_of_app_keys() {
            let f = key_service::client_keys::tests::Fixture::new().await;
            let now = BsonDateTime::now().to_chrono();
            let issued = now - chrono::Duration::hours(1);
            let earlier = issued - chrono::Duration::hours(1);
            let mut before = fixture_api_key("before", &f.user, "before");
            before.created_at = earlier;
            let mut after = fixture_api_key("after", &f.user, "after");
            after.created_at = now;
            f.db.collection::<ApiKey>(API_KEYS)
                .insert_many([before, after])
                .await
                .unwrap();
            crate::services::api_key_mutation_service::update_one(
                &f.db,
                doc! {"_id":&f.old.id},
                doc! {"$set":{
                    "created_at":BsonDateTime::from_chrono(now + chrono::Duration::days(1)),
                    "client_ownership.issued_at":BsonDateTime::from_chrono(issued)
                }},
                None,
            )
            .await
            .unwrap();
            let state = test_app_state(f.db.clone());
            let Json(list) = list_keys(
                State(state.clone()),
                test_auth_user(&f.user),
                Query(ApiKeyListQuery::default()),
            )
            .await
            .unwrap();
            assert_eq!(
                list.keys
                    .into_iter()
                    .map(|key| (key.id, key.created_at))
                    .collect::<Vec<_>>(),
                [
                    ("after".to_owned(), now.to_rfc3339()),
                    (f.old.id.clone(), issued.to_rfc3339()),
                    ("before".to_owned(), earlier.to_rfc3339()),
                ]
            );
            let Json(detail) = get_key(State(state), test_auth_user(&f.user), Path(f.old.id))
                .await
                .unwrap();
            assert_eq!(detail.created_at, issued.to_rfc3339());
            f.db.drop().await.unwrap();
        }

        #[tokio::test]
        async fn no_org_id_returns_only_personal_keys_with_personal_source() {
            let Some(db) = connect_test_database("usage_personal_scope").await else {
                eprintln!("Skipping MongoDB-backed test; no test database available");
                return;
            };

            let (actor_id, _org_id, personal_key_id, org_key_id) =
                seed_actor_and_org_with_keys(&db).await;
            let state = test_app_state(db);
            let auth = test_auth_user(&actor_id);

            let Json(resp) = list_key_usage(
                State(state),
                auth,
                Query(ApiKeyUsageListQuery {
                    days: 7,
                    org_id: None,
                }),
            )
            .await
            .expect("list usage");

            let ids: Vec<String> = resp.usage.iter().map(|u| u.api_key_id.clone()).collect();
            assert!(ids.contains(&personal_key_id), "personal key visible");
            assert!(
                !ids.contains(&org_key_id),
                "org key excluded from personal scope"
            );
            assert!(
                resp.usage
                    .iter()
                    .all(|u| matches!(u.credential_source, CredentialSourceResponse::Personal)),
                "personal scope tags every key as Personal"
            );
        }

        #[tokio::test]
        async fn org_id_as_admin_returns_org_keys_tagged_org() {
            let Some(db) = connect_test_database("usage_org_admin").await else {
                eprintln!("Skipping MongoDB-backed test; no test database available");
                return;
            };

            let (actor_id, org_id, personal_key_id, org_key_id) =
                seed_actor_and_org_with_keys(&db).await;
            db.collection::<OrgMembership>(ORG_MEMBERSHIPS)
                .insert_one(test_membership(&org_id, &actor_id, OrgRole::Admin, None))
                .await
                .expect("insert admin membership");

            let state = test_app_state(db);
            let auth = test_auth_user(&actor_id);

            let Json(resp) = list_key_usage(
                State(state),
                auth,
                Query(ApiKeyUsageListQuery {
                    days: 7,
                    org_id: Some(org_id.clone()),
                }),
            )
            .await
            .expect("list usage as admin");

            let ids: Vec<String> = resp.usage.iter().map(|u| u.api_key_id.clone()).collect();
            assert!(ids.contains(&org_key_id), "org key visible under org scope");
            assert!(
                !ids.contains(&personal_key_id),
                "personal key excluded from org scope"
            );
            for entry in &resp.usage {
                match &entry.credential_source {
                    CredentialSourceResponse::Org {
                        org_id: tag_org_id, ..
                    } => {
                        assert_eq!(tag_org_id, &org_id);
                    }
                    CredentialSourceResponse::Personal => {
                        panic!("org-scoped usage must not tag entries as Personal");
                    }
                }
            }
        }

        #[tokio::test]
        async fn org_id_as_member_is_forbidden() {
            let Some(db) = connect_test_database("usage_org_member").await else {
                eprintln!("Skipping MongoDB-backed test; no test database available");
                return;
            };

            let (actor_id, org_id, _, _) = seed_actor_and_org_with_keys(&db).await;
            db.collection::<OrgMembership>(ORG_MEMBERSHIPS)
                .insert_one(test_membership(&org_id, &actor_id, OrgRole::Member, None))
                .await
                .expect("insert member membership");

            let state = test_app_state(db);
            let auth = test_auth_user(&actor_id);

            let err = list_key_usage(
                State(state),
                auth,
                Query(ApiKeyUsageListQuery {
                    days: 7,
                    org_id: Some(org_id),
                }),
            )
            .await
            .expect_err("members are not admins");
            assert!(
                matches!(err, AppError::OrgRoleInsufficient(_)),
                "members must hit the same gate as list_keys"
            );
        }

        #[tokio::test]
        async fn org_id_as_non_member_is_forbidden() {
            let Some(db) = connect_test_database("usage_org_nonmember").await else {
                eprintln!("Skipping MongoDB-backed test; no test database available");
                return;
            };

            let (actor_id, org_id, _, _) = seed_actor_and_org_with_keys(&db).await;
            // Deliberately do NOT insert a membership.
            let state = test_app_state(db);
            let auth = test_auth_user(&actor_id);

            let err = list_key_usage(
                State(state),
                auth,
                Query(ApiKeyUsageListQuery {
                    days: 7,
                    org_id: Some(org_id),
                }),
            )
            .await
            .expect_err("non-members must not list org usage");
            assert!(matches!(err, AppError::OrgRoleInsufficient(_)));
        }
    }

    #[test]
    fn platform_null_means_clear() {
        let req: UpdateApiKeyRequest = serde_json::from_str(r#"{"platform": null}"#).unwrap();
        assert_eq!(req.platform, Some(None));
    }

    #[test]
    fn platform_value_means_set() {
        let req: UpdateApiKeyRequest =
            serde_json::from_str(r#"{"platform": "claude-code"}"#).unwrap();
        assert_eq!(req.platform, Some(Some("claude-code".to_string())));
    }

    #[test]
    fn callback_url_null_means_clear() {
        let req: UpdateApiKeyRequest = serde_json::from_str(r#"{"callback_url": null}"#).unwrap();
        assert_eq!(req.callback_url, Some(None));
    }

    #[test]
    fn callback_url_empty_string_deserializes_as_present() {
        let req: UpdateApiKeyRequest = serde_json::from_str(r#"{"callback_url": ""}"#).unwrap();
        assert_eq!(req.callback_url, Some(Some(String::new())));
    }

    #[test]
    fn rate_limit_null_means_clear() {
        let req: UpdateApiKeyRequest =
            serde_json::from_str(r#"{"rate_limit_per_second": null}"#).unwrap();
        assert_eq!(req.rate_limit_per_second, Some(None));
    }

    // Regression tests for ChronoAIProject/NyxID#341: pre-proxy failures
    // (403 scope-forbidden and 429 rate-limited) emit `proxy_request_denied`
    // audit events and MUST be counted as errors in Usage aggregation.

    #[test]
    fn proxy_request_denied_counts_as_error() {
        assert!(is_error_event("proxy_request_denied", None));
    }

    #[test]
    fn rate_limited_denial_counts_as_error() {
        let data = json!({
            "service_id": "svc-1",
            "denial_reason": "rate_limited",
            "response_status": 429,
        });
        assert!(is_error_event("proxy_request_denied", Some(&data)));
    }

    #[test]
    fn scope_forbidden_service_denial_counts_as_error() {
        let data = json!({
            "service_id": "svc-1",
            "user_service_id": "us-1",
            "denial_reason": "api_key_scope_forbidden_service",
            "response_status": 403,
        });
        assert!(is_error_event("proxy_request_denied", Some(&data)));
    }

    #[test]
    fn scope_forbidden_node_denial_counts_as_error() {
        let data = json!({
            "service_id": "svc-1",
            "node_id": "node-1",
            "denial_reason": "api_key_scope_forbidden_node",
            "response_status": 403,
        });
        assert!(is_error_event("proxy_request_denied", Some(&data)));
    }

    #[test]
    fn scope_forbidden_legacy_denial_counts_as_error() {
        let data = json!({
            "service_id": "svc-1",
            "denial_reason": "api_key_scope_forbidden_legacy",
            "response_status": 403,
        });
        assert!(is_error_event("proxy_request_denied", Some(&data)));
    }

    #[test]
    fn successful_proxy_request_is_not_an_error() {
        let data = json!({
            "service_id": "svc-1",
            "response_status": 200,
        });
        assert!(!is_error_event("proxy_request", Some(&data)));
    }

    #[test]
    fn downstream_4xx_proxy_request_counts_as_error() {
        // Sanity check: the existing contract for 400/401/503 still holds.
        for status in [400u16, 401, 403, 429, 503] {
            let data = json!({
                "service_id": "svc-1",
                "response_status": status,
            });
            assert!(
                is_error_event("proxy_request", Some(&data)),
                "expected status {status} to count as error"
            );
        }
    }

    #[test]
    fn extract_response_status_returns_denial_status() {
        let data = json!({ "response_status": 403 });
        assert_eq!(extract_response_status(Some(&data)), Some(403));
    }

    #[test]
    fn extract_response_status_returns_none_for_missing_field() {
        assert_eq!(extract_response_status(Some(&json!({}))), None);
        assert_eq!(extract_response_status(None), None);
    }

    #[test]
    fn extract_response_status_ignores_non_numeric() {
        assert_eq!(
            extract_response_status(Some(&json!({"response_status": "ok"}))),
            None
        );
    }

    #[test]
    fn parse_expires_at_accepts_date_only_format() {
        let dt = parse_expires_at("2026-06-15").unwrap();
        assert_eq!(dt.format("%Y-%m-%d").to_string(), "2026-06-15");
    }

    #[test]
    fn is_zero_returns_true_for_zero() {
        assert!(super::is_zero(&0));
        assert!(!super::is_zero(&1));
    }

    #[test]
    fn default_usage_days_is_seven() {
        assert_eq!(super::default_usage_days(), 7);
    }

    #[test]
    fn proxy_request_no_status_is_not_error() {
        assert!(!is_error_event(
            "proxy_request",
            Some(&json!({"service_id": "s"}))
        ));
    }

    #[test]
    fn usage_date_range_thirty_days() {
        let today = NaiveDate::from_ymd_opt(2026, 5, 25).unwrap();
        let dates = usage_date_range(today, 30);
        assert_eq!(dates.len(), 30);
        assert_eq!(dates[0], "2026-04-26");
        assert_eq!(dates[29], "2026-05-25");
    }

    #[tokio::test]
    async fn durable_grant_owner_acl_allows_personal_owner_and_org_admin_only() {
        use crate::errors::AppError;
        use crate::models::api_key::{ApiKey, ApiKeyPurpose, COLLECTION_NAME as API_KEYS};
        use crate::models::org_membership::{
            COLLECTION_NAME as ORG_MEMBERSHIPS, OrgMembership, OrgRole,
        };
        use crate::models::user::{COLLECTION_NAME as USERS, User, UserType};
        use crate::test_utils::{
            connect_test_database, test_app_state, test_membership, test_user,
        };

        let Some(db) = connect_test_database("durable_grant_owner_acl").await else {
            return;
        };
        let personal_id = uuid::Uuid::new_v4().to_string();
        let admin_id = uuid::Uuid::new_v4().to_string();
        let member_id = uuid::Uuid::new_v4().to_string();
        let outsider_id = uuid::Uuid::new_v4().to_string();
        let org_id = uuid::Uuid::new_v4().to_string();
        for id in [&personal_id, &admin_id, &member_id, &outsider_id] {
            db.collection::<User>(USERS)
                .insert_one(test_user(id, UserType::Person))
                .await
                .unwrap();
        }
        db.collection::<User>(USERS)
            .insert_one(test_user(&org_id, UserType::Org))
            .await
            .unwrap();
        db.collection::<OrgMembership>(ORG_MEMBERSHIPS)
            .insert_many([
                test_membership(&org_id, &admin_id, OrgRole::Admin, None),
                test_membership(&org_id, &member_id, OrgRole::Member, None),
            ])
            .await
            .unwrap();

        let make_key = |id: String, owner: String| ApiKey {
            permission_policy_id: None,
            id,
            user_id: owner,
            name: "scheduled".to_string(),
            key_prefix: "nyxid_ag_test".to_string(),
            key_hash: uuid::Uuid::new_v4().to_string(),
            scopes: "proxy".to_string(),
            last_used_at: None,
            expires_at: Some(Utc::now() + Duration::days(1)),
            is_active: true,
            created_at: Utc::now(),
            rotation_predecessor_id: None,
            client_ownership: None,
            machine_external_grants_present: false,
            state_version: 1,
            updated_at: Some(Utc::now()),
            description: None,
            allowed_service_ids: vec![uuid::Uuid::new_v4().to_string()],
            allowed_platform_service_ids: Vec::new(),
            assistant_group_id: None,
            assistant_agent_owner_id: None,
            assistant_operation_scopes: Default::default(),
            allowed_node_ids: Vec::new(),
            allow_all_services: false,
            allow_auto_connected_services: false,
            allow_all_nodes: false,
            rate_limit_per_second: None,
            rate_limit_burst: None,
            platform: None,
            callback_url: None,
            purpose: ApiKeyPurpose::ScheduledInvocation,
            scheduled_write_enabled: true,
        };
        let personal_key_id = uuid::Uuid::new_v4().to_string();
        let org_key_id = uuid::Uuid::new_v4().to_string();
        db.collection::<ApiKey>(API_KEYS)
            .insert_many([
                make_key(personal_key_id.clone(), personal_id.clone()),
                make_key(org_key_id.clone(), org_id.clone()),
            ])
            .await
            .unwrap();
        let state = test_app_state(db);

        assert_eq!(
            super::resolve_api_key_write_owner(&state, &personal_id, &personal_key_id)
                .await
                .unwrap(),
            personal_id
        );
        assert_eq!(
            super::resolve_api_key_write_owner(&state, &admin_id, &org_key_id)
                .await
                .unwrap(),
            org_id
        );
        assert!(matches!(
            super::resolve_api_key_write_owner(&state, &member_id, &org_key_id).await,
            Err(AppError::OrgRoleInsufficient(_))
        ));
        assert!(matches!(
            super::resolve_api_key_write_owner(&state, &outsider_id, &org_key_id).await,
            Err(AppError::NotFound(_))
        ));
        assert!(matches!(
            super::resolve_api_key_write_owner(&state, &outsider_id, &personal_key_id).await,
            Err(AppError::NotFound(_))
        ));
    }
}
