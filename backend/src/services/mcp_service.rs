use std::collections::{HashMap, HashSet};

use futures::TryStreamExt;
use mongodb::bson::doc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::crypto::aes::EncryptionKeys;
use crate::errors::{AppError, AppResult};
use crate::models::downstream_service::{
    COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService, ProxyOperationPolicy,
    legacy_http_service_type_filter,
};
use crate::models::service_billing::{BillingMetric, PlatformUsage};
use crate::models::service_endpoint::{
    COLLECTION_NAME as SERVICE_ENDPOINTS, EndpointRisk, OperationResponseContract, ServiceEndpoint,
};
use crate::models::usage_meter::CredentialClass;
use crate::models::user_api_key::{COLLECTION_NAME as USER_API_KEYS, UserApiKey};
use crate::models::user_endpoint::{COLLECTION_NAME as USER_ENDPOINTS, UserEndpoint};
use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};
use crate::models::user_service_connection::{
    COLLECTION_NAME as CONNECTIONS, UserServiceConnection,
};
use crate::services::anonymous_endpoint_service;
use crate::services::content_type::{
    is_binary_content_type, is_json_content_type, normalize_content_type, schema_is_binary,
};
use crate::services::node_ws_manager::NodeWsManager;
use crate::services::{
    api_docs_service, connect_link_service, connection_service, node_routing_service,
    openapi_parser, operation_descriptor, proxy_service,
};

// ---------------------------------------------------------------------------
// Data types
// ---------------------------------------------------------------------------

/// How the service was resolved -- carries enough identity for unambiguous execution.
#[derive(Clone)]
#[allow(dead_code)]
pub enum McpToolSource {
    /// Native account tools dispatched through the service layer.
    Internal,
    /// Platform service (DownstreamService)
    Platform { downstream_service_id: String },
    /// User-managed service (UserService -- personal or org-shared)
    UserManaged {
        user_service_id: String,
        /// The immutable producer-owned catalog identity, when this
        /// UserService is catalog-backed. Custom endpoints have none.
        catalog_service_id: Option<String>,
        /// The user who owns this service (actor for personal, org user_id for org-shared)
        effective_owner_id: String,
        /// Node routing -- when set, requests go through the node agent
        node_id: Option<String>,
        /// Whether the server-side credential is available (false = node-managed only)
        has_server_credential: bool,
    },
}

impl McpToolSource {
    pub fn is_user_service(&self) -> bool {
        matches!(self, McpToolSource::UserManaged { .. })
    }
}

pub(crate) struct McpBillingRouteContextBuilder {
    pub(crate) cleanup: Option<super::async_service_operation::WorkspaceCleanup>,
    effective_owner_id: String,
    user_service_id: Option<String>,
    is_user_service: bool,
    credential_class_override: Option<CredentialClass>,
    auto_connected: bool,
    credential_source: Option<String>,
}

impl McpBillingRouteContextBuilder {
    pub(crate) fn from_user_service_resolution(
        billing_principal_user_id: &str,
        resolution: &proxy_service::UserServiceResolution,
    ) -> Self {
        Self {
            cleanup: None,
            effective_owner_id: resolution
                .org_routing
                .as_ref()
                .map(|routing| routing.org_user_id.as_str())
                .unwrap_or(billing_principal_user_id)
                .to_string(),
            user_service_id: Some(resolution.user_service_id.clone()),
            is_user_service: true,
            credential_class_override: resolution
                .master_credential
                .then_some(CredentialClass::NyxidManagedMaster),
            credential_source: resolution.credential_source.clone(),
            auto_connected: resolution.is_auto_connected,
        }
    }

    fn for_platform_service(billing_principal_user_id: &str) -> Self {
        Self {
            cleanup: None,
            effective_owner_id: billing_principal_user_id.to_string(),
            user_service_id: None,
            is_user_service: false,
            credential_class_override: None,
            auto_connected: false,
            credential_source: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn build(
        self,
        access: Option<&super::org_agent_service::RequestAccess>,
        billing: &crate::services::billing::BillingService,
        actor_user_id: &str,
        billing_principal_user_id: &str,
        api_key_id: Option<&str>,
        target: &proxy_service::ProxyTarget,
        node_route: Option<&node_routing_service::NodeRoute>,
        has_server_credential: bool,
        operation: Option<&str>,
    ) -> AppResult<crate::services::billing::BillingRouteContext> {
        let credential_class = self.credential_class_override.unwrap_or_else(|| {
            mcp_credential_class(
                self.is_user_service,
                node_route.is_some(),
                has_server_credential,
                self.credential_source.as_deref(),
                target,
            )
        });
        let billing_owner = billing
            .owner_resolver()
            .resolve_for_assistant_execution(
                billing_principal_user_id,
                &self.effective_owner_id,
                credential_class,
                access,
            )
            .await?;
        let node_intent = match node_route {
            Some(route) if !route.fallback_node_ids.is_empty() => {
                crate::services::billing::NodeIntent::NodeWithFallback
            }
            Some(_) => crate::services::billing::NodeIntent::Node,
            None => crate::services::billing::NodeIntent::Direct,
        };

        let mut ctx = crate::services::billing::BillingRouteContext::new(
            crate::services::billing::BillingIngress::Mcp,
            uuid::Uuid::new_v4().to_string(),
            billing_owner.owner_id,
            actor_user_id.to_string(),
            api_key_id.map(str::to_string),
            self.user_service_id,
            Some(target.service.id.clone()),
            Some(target.service.slug.clone()),
            node_intent,
            target.auth_method.clone(),
            credential_class,
            BillingMetric::Requests,
            target.service.billing.as_ref(),
            billing.resale_enabled(),
        )
        .with_operation(operation);
        ctx.cleanup = self.cleanup;
        Ok(ctx)
    }
}

/// Agent/scope context carried into [`execute_tool`].
///
/// Mirrors the agent-isolation fields already honored by the REST proxy
/// (`execute_proxy_inner`): per-agent credential binding resolution and
/// node allow-list enforcement. OAuth and session callers pass `api_key_id:
/// None` and `allow_all_nodes: true`, preserving their existing behavior.
pub struct McpExecContext<'a> {
    /// Caller evidence only. Exact approvals retain it without granting chat capabilities.
    pub principal: Box<super::identity_service::PrincipalClaims>,
    pub(crate) execution_permission:
        Option<&'a std::sync::Arc<super::execution_permission_dispatch::RequestContext>>,
    /// Verified direct API-key authentication, required for generic chat file
    /// capabilities. Relay lineage can carry chat authority but grants no bytes.
    pub attachment_owner_key: bool,
    /// Original authenticated turn fence. Credential/catalog awaits must never
    /// downgrade a live foreground request to legacy idle compatibility.
    pub assistant_chat: Option<&'a super::assistant_acknowledgement_service::ChatAuthority>,
    /// Background result readers may stop buffering after this many bytes.
    pub response_body_limit: Option<usize>,
    /// Strict, allocation-bounded UTF-8 for an admitted artifact result only.
    pub strict_response_utf8: bool,
    /// Acting person/SA when credential resolution runs as another owner.
    pub actor_user_id: Option<&'a str>,
    /// Supplied caller bearer; absent for API-key-only or session-fallback calls.
    pub caller_token: Option<&'a str>,
    /// Authenticated caller restrictions, including resources and catalog limits.
    pub delegation_restrictions: Box<crate::crypto::jwt::TokenRestrictionClaims>,
    pub attribution: Option<super::service_insights_activity::RequestAttribution>,
    pub org_agent_access: Option<&'a super::org_agent_service::RequestAccess>,
    pub agent_owner: Option<&'a str>,
    pub operation_scopes: Option<&'a crate::models::agent_operation_scope::OperationScopes>,
    /// API key ID that is acting on behalf of the user. Enables per-agent
    /// credential override via [`proxy_service::resolve_agent_credential_override`].
    pub api_key_id: Option<&'a str>,
    /// Exact authenticated child credential, so revoking it invalidates proof
    /// introspection without silently widening to its parent key's authority.
    pub api_key_credential_id: Option<&'a str>,
    /// When true, node routing and fallbacks are not filtered.
    pub allow_all_nodes: bool,
    /// Permitted node IDs when `allow_all_nodes` is false.
    pub allowed_node_ids: &'a [String],
}

/// A downstream service with its active endpoints, ready for MCP tool generation.
#[derive(Clone)]
pub struct McpToolService {
    pub workspace_destinations_pending: bool,
    pub service_id: String,
    pub service_name: String,
    pub service_slug: String,
    pub description: Option<String>,
    pub service_category: String,
    pub endpoints: Vec<McpToolEndpoint>,
    /// Durable-authorization metadata keyed by the exact endpoint identity
    /// published in `endpoints`. Keeping it on the canonical catalog result
    /// preserves instance-spec precedence for security consumers.
    pub durable_endpoint_metadata: HashMap<String, McpDurableEndpointMetadata>,
    pub source: McpToolSource,
    /// Whether the service can currently execute requests with its configured
    /// credential and routing state.
    pub executable: bool,
    /// true if this service has only a generic proxy tool (custom endpoint, no predefined endpoints)
    pub is_generic_proxy: bool,
    /// The custom OpenAPI document was present but could not produce a valid
    /// declared operation set, so only the explicitly-marked generic proxy is published.
    pub invalid_openapi_contract: bool,
    /// Skill names (Ornn or bundled) that teach an agent how to use this
    /// service: the instance's `UserEndpoint.recommended_skills` when set,
    /// else the catalog template's `DownstreamService.recommended_skills`.
    pub recommended_skills: Vec<String>,
    pub recommended_skill_refs: Option<Vec<crate::models::catalog_skill_revision::SkillReference>>,
    pub skills_revision: Option<i64>,
    /// Catalog operation policy copied into the immutable execution catalog.
    pub proxy_operation_policy: Option<ProxyOperationPolicy>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct McpDurableEndpointMetadata {
    pub risk: Option<EndpointRisk>,
    /// The operation's spec marks it as deleting or replacing data
    /// (`x-aevatar-tool.destructive`), in the catalog overlay or mounted spec.
    pub destructive: bool,
    /// Whether the operation changes or removes what exists, where its
    /// method says otherwise (NyxID's `x-nyxid-changes-existing`: a POST that
    /// edits, a PUT that only acts); `None` leaves it to the method.
    pub changes_existing: Option<bool>,
    /// Generic proxy calls use the resolved catalog's compiled routes.
    pub generic_spec_key: Option<&'static str>,
    /// Compiled NyxID overlay only; remote specs cannot assert this.
    pub append_only: bool,
    pub append_only_query: Option<&'static serde_json::Map<String, serde_json::Value>>,
    /// The operation comes from a catalog contract (a stored
    /// `ServiceEndpoint` row, or NyxID's hosted overlay, including one an
    /// instance mounts by URL), not a remote spec read at call time. Only
    /// such a contract may widen what guests may do (a read-only POST, a PUT
    /// that only acts); a remote spec may only narrow.
    pub catalog_contract: bool,
    pub supports_idempotency_key: bool,
    /// Producer-owned operation revision. Zero means the operation came from a
    /// dynamic instance spec and has no durable producer-generation referent.
    pub operation_generation: i64,
}

/// Shared guest/webhook classification. Only stored catalog contracts may
/// widen access; remote metadata can narrow it. Never infer from tool names.
#[derive(Clone, Copy)]
pub struct OperationEffects {
    pub reads: bool,
    pub uses: bool,
    pub destructive: bool,
}

pub fn operation_effects(
    method: &reqwest::Method,
    metadata: McpDurableEndpointMetadata,
) -> OperationEffects {
    request_effects(method, metadata, None, false)
}

pub(super) fn request_effects(
    method: &reqwest::Method,
    mut metadata: McpDurableEndpointMetadata,
    query: Option<&str>,
    method_override: bool,
) -> OperationEffects {
    metadata.append_only = metadata.append_only
        && !method_override
        && append_query_allowed(metadata.append_only_query, query);
    possible_operation_effects(method, metadata)
}

/// Discovery includes operations whose conditions can be satisfied at execution.
pub(super) fn possible_operation_effects(
    method: &reqwest::Method,
    metadata: McpDurableEndpointMetadata,
) -> OperationEffects {
    let safe = matches!(
        *method,
        reqwest::Method::GET | reqwest::Method::HEAD | reqwest::Method::OPTIONS
    );
    let reads = (safe && metadata.risk != Some(EndpointRisk::Write))
        || (*method == reqwest::Method::POST
            && metadata.catalog_contract
            && metadata.risk == Some(EndpointRisk::Read));
    let changes = match metadata.changes_existing {
        Some(true) => true,
        Some(false) if metadata.catalog_contract => false,
        _ => !(safe || *method == reqwest::Method::POST),
    };
    let append = metadata.catalog_contract
        && metadata.append_only
        && *method == reqwest::Method::POST
        && !changes;
    let destructive = *method == reqwest::Method::DELETE || (metadata.destructive && !append);
    OperationEffects {
        reads: reads && !changes && !destructive && !append,
        uses: !changes && !destructive,
        destructive,
    }
}

/// Conditions for a compiled append-only attestation. Query parsing refuses
/// duplicate/ambiguous encodings; no operation or parameter names are policy.
pub(crate) fn append_query_allowed(
    required: Option<&serde_json::Map<String, serde_json::Value>>,
    query: Option<&str>,
) -> bool {
    let Some(required) = required else {
        return true;
    };
    let Ok(query) = nyxid_permissions::parse_query(query.unwrap_or_default()) else {
        return false;
    };
    required.iter().all(|(name, value)| {
        value
            .as_str()
            .is_some_and(|value| query.get(name).is_some_and(|actual| actual == value))
    })
}

/// Resolve the operation revision published by the owning producer. Missing or
/// non-positive values are intentionally unavailable rather than inferred from
/// caller input or endpoint shape. The endpoint contract remains authoritative
/// for dynamic instance-spec operations.
pub fn producer_operation_generation(
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
) -> Option<i64> {
    service
        .durable_endpoint_metadata
        .get(&endpoint.endpoint_id)
        .map(|metadata| metadata.operation_generation)
        .filter(|generation| *generation > 0)
}

fn mcp_credential_class(
    is_user_service: bool,
    node_route_active: bool,
    has_server_credential: bool,
    credential_source: Option<&str>,
    target: &proxy_service::ProxyTarget,
) -> CredentialClass {
    if node_route_active && !has_server_credential {
        CredentialClass::NodeManaged
    } else if target.auth_method == "none" && target.credential.is_empty() {
        CredentialClass::NoAuth
    } else if is_user_service {
        if credential_source == Some("platform") {
            CredentialClass::NyxidPlatformOauthApp
        } else {
            CredentialClass::UserOwned
        }
    } else if !target.service.requires_user_credential && !target.credential.is_empty() {
        CredentialClass::NyxidManagedMaster
    } else {
        CredentialClass::UserOwned
    }
}

/// A single endpoint within a service.
#[derive(Clone, Default)]
pub struct McpToolEndpoint {
    pub attachment_input: Option<super::lark_attachment_tool::Projection>,
    pub async_operation: Option<crate::models::async_service_operation::AsyncOperationContract>,
    pub target_id: Option<String>,
    pub endpoint_id: String,
    pub name: String,
    pub description: Option<String>,
    pub method: String,
    pub path: String,
    pub parameters: Option<serde_json::Value>,
    pub request_body_schema: Option<serde_json::Value>,
    pub request_content_type: Option<String>,
    pub request_body_required: bool,
    pub response_description: Option<String>,
    /// Display only. Excluded from storage, operation digests and execution.
    pub result_type: Option<nyxid_programs::signatures::ResultType>,
    pub response: OperationResponseContract,
}

/// An MCP tool definition (name + description + JSON Schema input).
pub struct McpToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

/// Caller-visible, non-sensitive catalog diagnostics. Authorization exclusions
/// are represented only by `*_scope_restricted`; excluded counts and resource
/// identities are deliberately not exposed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpCatalogDiagnostics {
    pub no_visible_connections: bool,
    pub unavailable_services: usize,
    pub generic_only_services: usize,
    pub invalid_contract_services: usize,
    pub service_scope_restricted: bool,
    pub node_scope_restricted: bool,
    pub node_scope_exclusions_present: bool,
    pub shadowed_connections: usize,
}

pub struct McpOperationCatalog {
    /// Authorized but unavailable rows, for refusal diagnostics only. Never execute
    /// or advertise these as callable; node-scope exclusions are not included.
    pub unavailable_connections: Vec<McpToolService>,
    pub unpublished_services: Vec<McpToolService>,
    pub services: Vec<McpToolService>,
    pub diagnostics: McpCatalogDiagnostics,
}

/// Digest of the exact normalized endpoint contract published by NyxID.
/// Descriptive labels are excluded; every execution-relevant selector and
/// schema field is included.
pub fn endpoint_contract_digest(endpoint: &McpToolEndpoint) -> String {
    let mut contract = serde_json::json!({
        "contract_version": "nyxid-exact-endpoint.v1",
        "endpoint_id": endpoint.endpoint_id,
        "method": endpoint.method,
        "path": endpoint.path,
        "parameters": endpoint.parameters,
        "request_body_schema": endpoint.request_body_schema,
        "request_content_type": endpoint.request_content_type,
        "request_body_required": endpoint.request_body_required,
        "response": endpoint.response,
    });
    if let Some(target_id) = &endpoint.target_id {
        contract["target_id"] = target_id.clone().into();
    }
    if let Some(async_operation) = &endpoint.async_operation {
        contract["async_operation"] =
            serde_json::to_value(async_operation).expect("async contract");
    }
    if let Some(projection) = &endpoint.attachment_input {
        contract["attachment_input"] =
            serde_json::to_value(projection).expect("attachment projection");
    }
    canonical_sha256(contract)
}

/// Digest of one exact invocation. This binds the server-published endpoint
/// contract to the canonical argument object that NyxID validates and later
/// redeems.
pub fn exact_operation_digest(
    user_service_id: &str,
    endpoint: &McpToolEndpoint,
    arguments: &serde_json::Value,
) -> String {
    exact_operation_digest_from_parts(
        user_service_id,
        &endpoint.endpoint_id,
        &endpoint_contract_digest(endpoint),
        arguments,
    )
}

/// Digest of one exact invocation from already-published response fields.
///
/// A client holding a discovery response can compute this without reloading
/// the catalog: `endpoint_id` and `endpoint_contract_digest` are on
/// `ExactOperationViewOperation`.
pub fn exact_operation_digest_from_parts(
    user_service_id: &str,
    endpoint_id: &str,
    endpoint_contract_digest: &str,
    arguments: &serde_json::Value,
) -> String {
    canonical_sha256(serde_json::json!({
        "contract_version": "nyxid-exact-operation.v1",
        "user_service_id": user_service_id,
        "endpoint_id": endpoint_id,
        "endpoint_contract_digest": endpoint_contract_digest,
        "arguments": arguments,
    }))
}

/// Whether a service belongs to the canonical exact-operation view: a
/// user-managed service publishing declared typed operations.
///
/// Platform-wide fallbacks and the generic proxy carry no exact operation
/// identity, so delegated discovery does not advertise them. This is a
/// presentation boundary, not an authorization one — generic-proxy operations
/// remain approvable and executable for callers already scoped to the service.
pub fn is_exact_visible(service: &McpToolService) -> bool {
    matches!(service.source, McpToolSource::UserManaged { .. }) && !service.is_generic_proxy
}

/// One operation in the canonical delegated exact-operation view.
///
/// These fields are deliberately identical to the delegated discovery wire
/// representation. Keeping the projection here lets discovery and exact
/// approval hash the same representation without duplicating handler DTO
/// construction in the authorization path.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExactOperationViewOperation {
    pub endpoint_id: String,
    pub name: String,
    pub method: String,
    pub path: String,
    pub parameters: Option<serde_json::Value>,
    pub request_body_schema: Option<serde_json::Value>,
    pub request_content_type: Option<String>,
    pub request_body_required: bool,
    pub response: OperationResponseContract,
    /// Producer-owned approval classification. This is projected alongside
    /// the executable contract so rolling old-server writes that do not bump
    /// `operation_generation` still move the canonical exact-view digest.
    pub risk: Option<EndpointRisk>,
    /// Producer-owned idempotency capability used by durable write approval.
    pub supports_idempotency_key: bool,
    pub endpoint_contract_digest: String,
    /// Null for operations parsed from an instance-mounted spec because there
    /// is no durable `ServiceEndpoint` row whose generation can be compared.
    pub operation_generation: Option<i64>,
}

/// One service in the canonical delegated exact-operation view.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExactOperationViewService {
    pub user_service_id: String,
    /// Canonical catalog provider identity. Custom endpoints have no catalog
    /// provider and therefore serialize this as null.
    pub catalog_service_id: Option<String>,
    pub service_slug: String,
    pub service_name: String,
    pub description: Option<String>,
    pub node_id: Option<String>,
    pub operations: Vec<ExactOperationViewOperation>,
}

/// The canonical caller-visible exact-operation projection.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ExactOperationView {
    pub services: Vec<ExactOperationViewService>,
}

/// Build the one exact-operation projection shared by delegated discovery and
/// exact approval create/observe/redeem. Visibility remains separate from
/// execution eligibility: generic proxy operations stay approvable but are not
/// represented in this typed discovery view.
pub fn exact_operation_view(services: &[McpToolService]) -> ExactOperationView {
    let mut projected_services = services
        .iter()
        .filter(|service| is_exact_visible(service))
        .filter_map(|service| {
            let McpToolSource::UserManaged {
                user_service_id,
                catalog_service_id,
                node_id,
                ..
            } = &service.source
            else {
                return None;
            };
            let mut operations = service
                .endpoints
                .iter()
                .filter(|endpoint| available_without_chat(endpoint))
                .filter_map(|endpoint| {
                    let metadata = service
                        .durable_endpoint_metadata
                        .get(&endpoint.endpoint_id)?;
                    Some(ExactOperationViewOperation {
                        endpoint_id: endpoint.endpoint_id.clone(),
                        name: endpoint.name.clone(),
                        method: endpoint.method.clone(),
                        path: endpoint.path.clone(),
                        parameters: endpoint.parameters.clone(),
                        request_body_schema: endpoint.request_body_schema.clone(),
                        request_content_type: endpoint.request_content_type.clone(),
                        request_body_required: endpoint.request_body_required,
                        response: endpoint.response.clone(),
                        risk: metadata.risk,
                        supports_idempotency_key: metadata.supports_idempotency_key,
                        endpoint_contract_digest: endpoint_contract_digest(endpoint),
                        operation_generation: (metadata.operation_generation > 0)
                            .then_some(metadata.operation_generation),
                    })
                })
                .collect::<Vec<_>>();
            operations.sort_by(|left, right| left.endpoint_id.cmp(&right.endpoint_id));
            Some(ExactOperationViewService {
                user_service_id: user_service_id.clone(),
                catalog_service_id: catalog_service_id.clone(),
                service_slug: service.service_slug.clone(),
                service_name: service.service_name.clone(),
                description: service.description.clone(),
                node_id: node_id.clone(),
                operations,
            })
        })
        .collect::<Vec<_>>();
    projected_services.sort_by(|left, right| left.user_service_id.cmp(&right.user_service_id));
    ExactOperationView {
        services: projected_services,
    }
}

/// Digest of exactly the deterministic service view returned by delegated
/// discovery. Dynamic observation/authority timestamps and the legacy broad
/// `catalog_digest` are intentionally outside this representation validator.
pub fn exact_operation_view_digest(view: &ExactOperationView) -> String {
    canonical_sha256(serde_json::json!({
        "contract_version": "nyxid-delegated-operation-catalog.v2",
        "services": &view.services,
    }))
}

/// Digest emitted before `risk`, `supports_idempotency_key`, and
/// `operation_generation` were added to the v2 operation representation.
///
/// TODO(2026-09-01): remove this compatibility digest and publish/store
/// `exact_operation_view_digest` after every pre-deploy replica has drained and
/// the maximum 300-second exact-approval lifetime has elapsed. That bound comes
/// from `NotificationChannel::approval_timeout_secs` and is enforced by the
/// notification-settings handler.
pub fn legacy_exact_operation_view_digest(view: &ExactOperationView) -> String {
    let services = view
        .services
        .iter()
        .map(|service| {
            let operations = service
                .operations
                .iter()
                .map(|operation| {
                    serde_json::json!({
                        "endpoint_id": operation.endpoint_id,
                        "name": operation.name,
                        "method": operation.method,
                        "path": operation.path,
                        "parameters": operation.parameters,
                        "request_body_schema": operation.request_body_schema,
                        "request_content_type": operation.request_content_type,
                        "request_body_required": operation.request_body_required,
                        "response": operation.response,
                        "endpoint_contract_digest": operation.endpoint_contract_digest,
                    })
                })
                .collect::<Vec<_>>();
            serde_json::json!({
                "user_service_id": service.user_service_id,
                "catalog_service_id": service.catalog_service_id,
                "service_slug": service.service_slug,
                "service_name": service.service_name,
                "description": service.description,
                "node_id": service.node_id,
                "operations": operations,
            })
        })
        .collect::<Vec<_>>();
    canonical_sha256(serde_json::json!({
        "contract_version": "nyxid-delegated-operation-catalog.v2",
        "services": services,
    }))
}

/// Digest of the complete caller-visible MCP catalog.
///
/// Deliberately taken over the *whole* scoped catalog rather than the
/// exact-operation view: this value is a shared fence published by
/// `/api/v1/mcp/config` (which lists generic and platform rows) and consumed
/// unchanged by exact-approval create and redeem. Narrowing it on one surface
/// makes digests obtained there fail drift checks on another.
pub fn operation_catalog_digest(services: &[McpToolService]) -> String {
    let mut service_values: Vec<_> = services
        .iter()
        .map(|service| {
            let mut endpoint_values: Vec<_> = service
                .endpoints
                .iter()
                .map(|endpoint| {
                    serde_json::json!({
                        "endpoint_id": endpoint.endpoint_id,
                        "name": endpoint.name,
                        "description": endpoint.description,
                        "method": endpoint.method,
                        "path": endpoint.path,
                        "parameters": endpoint.parameters,
                        "request_body_schema": endpoint.request_body_schema,
                        "request_content_type": endpoint.request_content_type,
                        "request_body_required": endpoint.request_body_required,
                        "response_description": endpoint.response_description,
                        "response": endpoint.response,
                        "operation_digest": endpoint_contract_digest(endpoint),
                    })
                })
                .collect();
            endpoint_values.sort_by(|left, right| {
                left["endpoint_id"]
                    .as_str()
                    .cmp(&right["endpoint_id"].as_str())
            });
            let mut value = serde_json::json!({
                "service_id": service.service_id,
                "service_name": service.service_name,
                "service_slug": service.service_slug,
                "description": service.description,
                "service_category": service.service_category,
                "is_user_service": service.source.is_user_service(),
                "is_generic_proxy": service.is_generic_proxy,
                "endpoints": endpoint_values,
            });
            if !service.recommended_skills.is_empty() {
                value["recommended_skills"] = serde_json::json!(service.recommended_skills);
            }
            value
        })
        .collect();
    service_values.sort_by(|left, right| {
        left["service_id"]
            .as_str()
            .cmp(&right["service_id"].as_str())
    });
    canonical_sha256(serde_json::json!({
        "contract_version": "1.0",
        "services": service_values,
    }))
}

pub fn canonical_sha256(value: serde_json::Value) -> String {
    let encoded =
        serde_json::to_vec(&canonical_json(value)).expect("serializing JSON values cannot fail");
    format!("sha256:{}", hex::encode(Sha256::digest(encoded)))
}

pub fn canonical_json(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Array(values) => {
            serde_json::Value::Array(values.into_iter().map(canonical_json).collect())
        }
        serde_json::Value::Object(values) => {
            let mut entries: Vec<_> = values.into_iter().collect();
            entries.sort_by(|left, right| left.0.cmp(&right.0));
            serde_json::Value::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key, canonical_json(value)))
                    .collect(),
            )
        }
        other => other,
    }
}

// ---------------------------------------------------------------------------
// Load user tools (shared by MCP transport + REST /api/v1/mcp/config)
// ---------------------------------------------------------------------------

/// Fetch the authenticated user's available MCP tools.
///
/// Includes:
/// - Platform services the user has connected to (DownstreamService + UserServiceConnection)
/// - Auto-connected platform services (`requires_user_credential == false`)
/// - User-managed services (UserService -- personal and org-shared where callable)
///
/// Dedup: UserService takes priority over a platform DownstreamService for the
/// same catalog entry, but only when the UserService is actually executable.
/// Load all user tools (platform + user-managed).
///
/// When `include_non_executable` is true, user services whose credentials are
/// currently unavailable (node offline, key inactive) are still included so that
/// search results show them. When false, only callable services are returned.
#[allow(dead_code)]
pub async fn load_user_tools(
    db: &mongodb::Database,
    node_ws_manager: &NodeWsManager,
    user_id: &str,
) -> AppResult<Vec<McpToolService>> {
    load_user_tools_inner(
        db,
        node_ws_manager,
        user_id,
        false,
        NodeScope::Unrestricted,
        ServiceScope::Unrestricted,
    )
    .await
}

/// Like [`load_user_tools`] but honors an API-key node scope during
/// discovery: node-routed tools whose only dispatchable routes (primary +
/// failovers) are all out of scope get classified as non-executable so
/// MCP doesn't advertise tools the caller can't actually invoke. Matches
/// the scope enforcement in `execute_tool` (seventeenth-round Codex
/// review P2).
#[allow(dead_code)]
pub async fn load_user_tools_scoped(
    db: &mongodb::Database,
    node_ws_manager: &NodeWsManager,
    user_id: &str,
    scope: NodeScope<'_>,
) -> AppResult<Vec<McpToolService>> {
    load_user_tools_inner(
        db,
        node_ws_manager,
        user_id,
        false,
        scope,
        ServiceScope::Unrestricted,
    )
    .await
}

/// Like [`load_user_tools`] but includes non-executable user services for
/// discovery via `nyx__search_tools`. Prefer [`load_user_tools_all_scoped`]
/// when the caller's API-key node scope is available — MCP transport
/// has migrated to the scoped variant. This function is retained as the
/// unrestricted form for parity with [`load_user_tools`] in case other
/// callers need it, and to keep the public API symmetric.
#[allow(dead_code)]
pub async fn load_user_tools_all(
    db: &mongodb::Database,
    node_ws_manager: &NodeWsManager,
    user_id: &str,
) -> AppResult<Vec<McpToolService>> {
    load_user_tools_inner(
        db,
        node_ws_manager,
        user_id,
        true,
        NodeScope::Unrestricted,
        ServiceScope::Unrestricted,
    )
    .await
}

/// Scoped variant of [`load_user_tools_all`]. Search discovery honors
/// the caller's API-key node allow-list so `nyx__search_tools` can't
/// surface tools whose only dispatchable routes fall outside the caller's
/// scope — otherwise a scoped agent would find tools it can never
/// successfully invoke (twentieth-round Codex P2).
pub async fn load_user_tools_all_scoped(
    db: &mongodb::Database,
    node_ws_manager: &NodeWsManager,
    user_id: &str,
    node_scope: NodeScope<'_>,
    service_scope: ServiceScope<'_>,
) -> AppResult<Vec<McpToolService>> {
    load_user_tools_inner(
        db,
        node_ws_manager,
        user_id,
        true,
        node_scope,
        service_scope,
    )
    .await
}

/// Node-scope filter used by the MCP discovery chain. `Unrestricted`
/// means every connected node counts; `Allowed(set)` only counts node
/// ids present in the set — the same semantic `execute_tool` enforces
/// when trimming fallback routes for scoped API keys.
#[derive(Clone, Copy)]
pub enum NodeScope<'a> {
    Unrestricted,
    Allowed(&'a [String]),
}

/// Service authorization applied before catalog diagnostics and publication.
#[derive(Clone, Copy)]
pub enum ServiceScope<'a> {
    Unrestricted,
    /// The person's grant catalog, limited to connected workspace choices.
    WorkspaceSetup,
    Allowed(&'a [String]),
    /// All reachable connections, with these exact identities preferred when
    /// a slug collision is resolved.
    Preferring(&'a [String]),
    /// Only services owned by the bound organization and allowed by the
    /// request-local organization ACL.
    Organization {
        access: &'a crate::services::org_agent_service::RequestAccess,
    },
}

impl ServiceScope<'_> {
    pub(crate) fn permits(&self, service: &McpToolService) -> bool {
        match self {
            ServiceScope::Unrestricted | ServiceScope::WorkspaceSetup => true,
            ServiceScope::Allowed(ids) => {
                service.source.is_user_service() && ids.iter().any(|id| id == &service.service_id)
            }
            ServiceScope::Preferring(_) => true,
            ServiceScope::Organization { access } => matches!(
                &service.source,
                McpToolSource::UserManaged {
                    effective_owner_id, ..
                } if access.shared().map_or_else(|| effective_owner_id == access.owner(), |shared| shared.connections().contains_key(&service.service_id))
            ),
        }
    }

    fn is_restricted(&self) -> bool {
        matches!(
            self,
            ServiceScope::Allowed(_) | ServiceScope::Organization { .. }
        )
    }

    fn allows_user_service(&self, service: &UserService) -> bool {
        match self {
            ServiceScope::Unrestricted
            | ServiceScope::WorkspaceSetup
            | ServiceScope::Preferring(_) => true,
            ServiceScope::Allowed(ids) => ids.iter().any(|id| id == &service.id),
            ServiceScope::Organization { access } => {
                access.allows_service(service)
                    && (access.shared().is_some() || service.user_id == access.owner())
            }
        }
    }

    fn preference_rank(&self, service_id: &str) -> usize {
        match self {
            ServiceScope::Preferring(ids) => usize::from(!ids.iter().any(|id| id == service_id)),
            _ => 0,
        }
    }

    fn owner_rank(&self, actor: &str, owner: &str) -> usize {
        match self {
            ServiceScope::Organization { .. } => 0,
            _ if owner == actor => 0,
            _ => 1,
        }
    }
}

/// Select the one service authority shared by MCP and REST catalog surfaces.
/// A bound organization is fail-closed unless its authentication snapshot
/// matches the actor and owner; no fresh membership lookup is permitted here.
pub fn caller_service_scope<'a>(
    actor: &'a str,
    bound_owner: Option<&'a str>,
    request_access: Option<&'a crate::services::org_agent_service::RequestAccess>,
    chat: Option<&'a crate::services::assistant_acknowledgement_service::ChatAuthority>,
    allow_all_services: bool,
    allowed_service_ids: &'a [String],
) -> ServiceScope<'a> {
    // An org guest acts as the org itself. Its authenticated service IDs
    // already include the live binding check and are a discovery boundary.
    if request_access
        .and_then(|access| access.channel())
        .is_some_and(|channel| channel.execution().guest)
    {
        return ServiceScope::Allowed(allowed_service_ids);
    }
    if let Some(owner) = bound_owner.filter(|owner| *owner != actor) {
        if let Some(access) = request_access.filter(|access| access.matches(actor, owner))
            && chat.is_some()
        {
            return ServiceScope::Organization { access };
        }
        return ServiceScope::Allowed(allowed_service_ids);
    }
    if let Some(chat) = chat {
        if chat.is_orchestrator() {
            ServiceScope::Unrestricted
        } else {
            ServiceScope::Preferring(allowed_service_ids)
        }
    } else if allow_all_services {
        ServiceScope::Unrestricted
    } else {
        ServiceScope::Allowed(allowed_service_ids)
    }
}

// Only an authenticated assistant tools/list installs this scope. Other
// catalog consumers, including authorization checks, publish no samples.
tokio::task_local! {
    pub(crate) static DISCOVERY: std::sync::Arc<crate::services::job_health::Jobs>;
}

macro_rules! discovery_interval {
    ($name:ident) => {
        $crate::services::mcp_service::DISCOVERY
            .try_with(|jobs| {
                $crate::services::job_health::assistant::OwnedInterval::new(
                    jobs.clone(),
                    |jobs, elapsed, usage| {
                        jobs.assistant.$name.observe(elapsed);
                        jobs.mongodb.phases.$name.observe(usage);
                    },
                )
            })
            .ok()
    };
}
pub(crate) use discovery_interval;

/// Build the canonical caller-specific operation catalog used by both REST
/// `/api/v1/mcp/config` and MCP `tools/list`.
pub async fn load_operation_catalog(
    db: &mongodb::Database,
    node_ws_manager: &NodeWsManager,
    user_id: &str,
    node_scope: NodeScope<'_>,
    service_scope: ServiceScope<'_>,
) -> AppResult<McpOperationCatalog> {
    load_operation_catalog_inner(
        db,
        node_ws_manager,
        user_id,
        node_scope,
        service_scope,
        None,
    )
    .await
}

/// Authorization configuration keeps temporary credential/route outages visible.
/// This view must never be used to advertise executable tools. All ownership,
/// platform ACL, operation-contract and node-scope rules remain shared.
pub async fn load_authorization_catalog(
    db: &mongodb::Database,
    node_ws_manager: &NodeWsManager,
    user_id: &str,
    service_scope: ServiceScope<'_>,
    targets: &[String],
) -> AppResult<McpOperationCatalog> {
    load_operation_catalog_inner(
        db,
        node_ws_manager,
        user_id,
        NodeScope::Unrestricted,
        service_scope,
        Some(targets),
    )
    .await
}

async fn load_operation_catalog_inner(
    db: &mongodb::Database,
    node_ws_manager: &NodeWsManager,
    user_id: &str,
    node_scope: NodeScope<'_>,
    service_scope: ServiceScope<'_>,
    authorization_targets: Option<&[String]>,
) -> AppResult<McpOperationCatalog> {
    let node_scope_restricted = matches!(node_scope, NodeScope::Allowed(_));
    let grants_time = discovery_interval!(mcp_grants);
    let (grants, providers) = tokio::try_join!(
        crate::services::platform_key_service::OwnerGrants::load_for_listing(db, user_id),
        crate::services::platform_key_service::load_providers(db),
    )?;
    drop(grants_time);
    let options = UserToolLoadOptions {
        providers: &providers,
        service_scope,
        authorization_targets,
    };
    let (visible, shadowed_connections) = load_user_tools_with_grants(
        db,
        node_ws_manager,
        user_id,
        true,
        node_scope,
        &grants,
        &options,
    )
    .await?;

    // A boolean reason is safe for services already visible through service
    // authorization, while counts or IDs would disclose node topology. The
    // unrestricted comparison is internal and uses the same canonical loader.
    // Removing the node filter cannot add an executable ID when every
    // connection in the exact service allowlist already executes.
    let all_allowed_executable = if let ServiceScope::Allowed(ids) = service_scope {
        let executable: HashSet<_> = visible
            .iter()
            .filter(|s| s.executable)
            .map(|s| s.service_id.as_str())
            .collect();
        ids.iter().all(|id| executable.contains(id.as_str()))
    } else {
        false
    };
    let node_scope_excluded_service_ids: HashSet<String> =
        if node_scope_restricted && !all_allowed_executable {
            let scoped_execution: HashMap<String, bool> = visible
                .iter()
                .map(|service| (service.service_id.clone(), service.executable))
                .collect();
            let (before_node_scope, _) = load_user_tools_with_grants(
                db,
                node_ws_manager,
                user_id,
                true,
                NodeScope::Unrestricted,
                &grants,
                &options,
            )
            .await?;
            before_node_scope
                .iter()
                .filter(|service| {
                    service.executable
                        && scoped_execution.get(&service.service_id).copied() != Some(true)
                })
                .map(|service| service.service_id.clone())
                .collect()
        } else {
            HashSet::new()
        };
    let node_scope_exclusions_present = !node_scope_excluded_service_ids.is_empty();

    let no_visible_connections = visible.is_empty() && !node_scope_exclusions_present;
    let unavailable_services = visible
        .iter()
        .filter(|service| {
            !service.executable
                && !node_scope_excluded_service_ids.contains(service.service_id.as_str())
        })
        .count();
    let (mut visible, mut unavailable_connections): (Vec<_>, Vec<_>) = visible
        .into_iter()
        .partition(|service| authorization_targets.is_some() || service.executable);
    unavailable_connections.retain(|service| {
        !node_scope_excluded_service_ids.contains(&service.service_id)
            && operation_set_is_publishable(service)
    });
    retain_unambiguous_identities(&mut unavailable_connections);

    visible.sort_by(|left, right| left.service_id.cmp(&right.service_id));
    for service in &mut visible {
        service
            .endpoints
            .sort_by(|left, right| left.endpoint_id.cmp(&right.endpoint_id));
    }
    // One producer's ambiguous spec must not take every other service offline
    // for the user: omit only the service whose identities are ambiguous.
    let mut invalid_contract_services = retain_unambiguous_identities(&mut visible);
    invalid_contract_services += visible
        .iter()
        .filter(|service| service.invalid_openapi_contract)
        .count();
    let mut unpublished_services = Vec::new();
    let mut published_services = Vec::new();
    for service in visible {
        if service.endpoints.is_empty() {
            unpublished_services.push(service);
        } else {
            published_services.push(service);
        }
    }
    invalid_contract_services += unpublished_services.len();
    let mut visible = published_services;
    visible.retain(|service| {
        let valid = operation_set_is_publishable(service);
        if !valid {
            invalid_contract_services += 1;
            tracing::warn!(
                service_id = %service.service_id,
                "Omitting service with invalid MCP operation descriptor"
            );
        }
        valid
    });

    let generic_only_services = visible
        .iter()
        .filter(|service| service.is_generic_proxy)
        .count();
    Ok(McpOperationCatalog {
        unavailable_connections,
        unpublished_services,
        services: visible,
        diagnostics: McpCatalogDiagnostics {
            no_visible_connections,
            unavailable_services,
            generic_only_services,
            invalid_contract_services,
            service_scope_restricted: service_scope.is_restricted(),
            node_scope_restricted,
            node_scope_exclusions_present,
            shadowed_connections,
        },
    })
}

/// Metadata-only refusal for a service already filtered by the caller's ACL.
/// Node names require their own read authorization; unknown topology stays hidden.
pub async fn unavailable_service_error(
    db: &mongodb::Database,
    actor: &str,
    service: &McpToolService,
) -> AppResult<AppError> {
    if let McpToolSource::UserManaged {
        node_id: Some(node_id),
        ..
    } = &service.source
        && !node_id.is_empty()
    {
        let nodes =
            super::node_service::get_nodes_by_ids(db, std::slice::from_ref(node_id)).await?;
        if let Some(node) = nodes.first() {
            let access = super::org_service::resolve_owner_access(db, actor, &node.user_id).await?;
            if super::node_service::node_access_can_read(&access) {
                return Ok(AppError::NodeOffline(format!(
                    "{} ({})",
                    node.name, node.id
                )));
            }
        }
        return Ok(AppError::NodeOffline(
            "Configured node is unavailable".into(),
        ));
    }
    Ok(AppError::BadRequest(
        "Service credential unavailable; reconnect the service before executing".into(),
    ))
}

fn operation_set_is_publishable(service: &McpToolService) -> bool {
    if service.endpoints.is_empty() {
        return false;
    }
    if service.is_generic_proxy {
        return service.endpoints.len() == 1
            && service.endpoints[0].endpoint_id == GENERIC_PROXY_ENDPOINT_ID
            && service.endpoints[0].name == "request";
    }
    let mut names = HashSet::new();
    service.endpoints.iter().all(|endpoint| {
        operation_descriptor_is_publishable(endpoint) && names.insert(endpoint.name.as_str())
    })
}

fn operation_descriptor_is_publishable(endpoint: &McpToolEndpoint) -> bool {
    if endpoint.endpoint_id.trim().is_empty()
        || endpoint.name.trim().is_empty()
        || !endpoint.path.starts_with('/')
        || !matches!(
            endpoint.method.as_str(),
            "GET" | "POST" | "PUT" | "PATCH" | "DELETE"
        )
        || endpoint.parameters.as_ref().is_some_and(|parameters| {
            !parameters.as_array().is_some_and(|parameters| {
                parameters.iter().all(parameter_descriptor_is_publishable)
            })
        })
        || endpoint
            .request_content_type
            .as_ref()
            .is_some_and(|content_type| {
                content_type.trim().is_empty()
                    || reqwest::header::HeaderValue::from_str(content_type).is_err()
            })
        || endpoint
            .request_body_schema
            .as_ref()
            .is_some_and(|schema| !schema.is_object() && !schema.is_boolean())
    {
        return false;
    }

    endpoint.response.content_types.iter().all(|content_type| {
        !content_type.trim().is_empty()
            && reqwest::header::HeaderValue::from_str(content_type).is_ok()
    })
}

fn parameter_descriptor_is_publishable(parameter: &serde_json::Value) -> bool {
    parameter
        .get("name")
        .and_then(|value| value.as_str())
        .is_some_and(|name| !name.is_empty())
        && matches!(
            parameter.get("in").and_then(|value| value.as_str()),
            Some("path" | "query" | "header" | "cookie")
        )
        && parameter
            .get("required")
            .is_none_or(serde_json::Value::is_boolean)
        && parameter
            .get("schema")
            .is_none_or(|schema| schema.is_object() || schema.is_boolean())
}

/// Drop services whose identities are missing or ambiguous (empty or repeated
/// service id, empty or repeated endpoint id) and return how many were dropped.
/// The first occurrence of a repeated service id is kept. Failing closed per
/// service keeps a single bad producer from disabling the whole catalog.
fn retain_unambiguous_identities(services: &mut Vec<McpToolService>) -> usize {
    let mut service_ids: HashSet<String> = HashSet::new();
    let before = services.len();
    services.retain(|service| {
        let service_ok =
            !service.service_id.trim().is_empty() && service_ids.insert(service.service_id.clone());
        let mut endpoint_ids = HashSet::new();
        let endpoints_ok = service.endpoints.iter().all(|endpoint| {
            !endpoint.endpoint_id.trim().is_empty()
                && endpoint_ids.insert(endpoint.endpoint_id.as_str())
        });
        if !service_ok || !endpoints_ok {
            tracing::error!(
                service_id = %service.service_id,
                service_slug = %service.service_slug,
                "Omitting service with missing or duplicate MCP operation identities"
            );
        }
        service_ok && endpoints_ok
    });
    before - services.len()
}

impl<'a> NodeScope<'a> {
    fn permits(&self, node_id: &str) -> bool {
        match self {
            NodeScope::Unrestricted => true,
            NodeScope::Allowed(ids) => ids.iter().any(|id| id == node_id),
        }
    }
}

async fn load_user_tools_inner(
    db: &mongodb::Database,
    node_ws_manager: &NodeWsManager,
    user_id: &str,
    include_non_executable: bool,
    node_scope: NodeScope<'_>,
    service_scope: ServiceScope<'_>,
) -> AppResult<Vec<McpToolService>> {
    let grants =
        crate::services::platform_key_service::OwnerGrants::load_for_listing(db, user_id).await?;
    let providers = crate::services::platform_key_service::load_providers(db).await?;
    let options = UserToolLoadOptions {
        providers: &providers,
        service_scope,
        authorization_targets: None,
    };
    let (services, _) = load_user_tools_with_grants(
        db,
        node_ws_manager,
        user_id,
        include_non_executable,
        node_scope,
        &grants,
        &options,
    )
    .await?;
    Ok(services)
}

struct UserToolLoadOptions<'scope, 'data> {
    authorization_targets: Option<&'data [String]>,
    providers: &'data HashMap<String, crate::models::provider_config::ProviderConfig>,
    service_scope: ServiceScope<'scope>,
}

async fn load_user_tools_with_grants(
    db: &mongodb::Database,
    node_ws_manager: &NodeWsManager,
    user_id: &str,
    include_non_executable: bool,
    node_scope: NodeScope<'_>,
    grants: &crate::services::platform_key_service::OwnerGrants,
    options: &UserToolLoadOptions<'_, '_>,
) -> AppResult<(Vec<McpToolService>, usize)> {
    let service_scope = options.service_scope;
    // -----------------------------------------------------------------------
    let mcp_platform = discovery_interval!(mcp_platform);
    // Phase 1: Load platform (DownstreamService) services
    // -----------------------------------------------------------------------

    let connections: Vec<UserServiceConnection> = db
        .collection::<UserServiceConnection>(CONNECTIONS)
        .find(doc! { "user_id": user_id })
        .await?
        .try_collect()
        .await?;

    let conn_map: HashMap<&str, &UserServiceConnection> = connections
        .iter()
        .map(|c| (c.service_id.as_str(), c))
        .collect();

    // Scope-aware routable-service lookup: a scoped API key's platform
    // tools shouldn't be surfaced when the only viable bindings point
    // to nodes outside its allow-list — `execute_tool` would later
    // reject every call with `ApiKeyScopeForbidden` (eighteenth-round
    // Codex P2).
    let node_route_service_ids = match node_scope {
        NodeScope::Unrestricted => {
            node_routing_service::list_routable_service_ids(db, user_id, node_ws_manager).await?
        }
        NodeScope::Allowed(allowed) => {
            node_routing_service::list_routable_service_ids_filtered(
                db,
                user_id,
                node_ws_manager,
                |nid| allowed.iter().any(|id| id == nid),
            )
            .await?
        }
    };
    let node_route_set: HashSet<&str> = node_route_service_ids
        .iter()
        .map(|service_id| service_id.as_str())
        .collect();

    let connected_ids: Vec<&str> = connections
        .iter()
        .filter(|c| c.is_active)
        .map(|c| c.service_id.as_str())
        .collect();

    let mut auto_services_filter = doc! {
        "is_active": true,
        "requires_user_credential": false,
        "service_category": { "$ne": "provider" },
        "$nor": [
            { "service_category": "internal", "slug": { "$regex": "^platform-" } },
        ],
    };
    auto_services_filter.extend(legacy_http_service_type_filter());

    let auto_services: Vec<DownstreamService> = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find(auto_services_filter)
        .await?
        .try_collect()
        .await?;

    let connected_services: Vec<DownstreamService> = if connected_ids.is_empty() {
        vec![]
    } else {
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find(doc! { "_id": { "$in": &connected_ids }, "is_active": true })
            .await?
            .try_collect()
            .await?
    };

    // This management view must not expose private legacy master/no-auth
    // services just because they are auto-connected candidates. Reuse the same
    // live consent check as provisioning and master-credential authorization.
    // Executable discovery does not acquire any new reads here.
    let private_app_ids: Vec<&str> = if options.authorization_targets.is_some() {
        connected_services
            .iter()
            .chain(&auto_services)
            .filter(|service| {
                !service.requires_user_credential
                    && service.platform_key.is_none()
                    && service.visibility == "private"
            })
            .filter_map(|service| service.developer_app_ids.as_ref())
            .flatten()
            .map(String::as_str)
            .collect()
    } else {
        Vec::new()
    };
    let private_consents = if private_app_ids.is_empty() {
        HashSet::new()
    } else {
        super::unified_key_service::load_valid_app_consents(db, user_id, &private_app_ids).await?
    };
    let authorizable_platform = |service: &DownstreamService| {
        if options.authorization_targets.is_none() {
            return true;
        }
        if super::retired_service_service::is_retired(service) {
            return false;
        }
        if service.requires_user_credential {
            return true; // Its personal connection/credential is checked below.
        }
        if service.platform_key.is_some() {
            return if super::platform_key_service::no_auth_platform_service(service) {
                super::platform_key_service::no_auth_available_with_grants(service, user_id, grants)
            } else {
                super::platform_key_service::available_with_grants(
                    service,
                    service
                        .provider_config_id
                        .as_ref()
                        .and_then(|id| options.providers.get(id)),
                    user_id,
                    grants,
                )
            };
        }
        service.visibility != "private"
            || service
                .developer_app_ids
                .as_ref()
                .is_some_and(|ids| ids.iter().any(|id| private_consents.contains(id)))
    };

    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut valid_platform_services: Vec<(&DownstreamService, bool)> = Vec::new();

    for svc in &connected_services {
        if svc.service_type != "http"
            || svc.service_category == "provider"
            || crate::services::platform_key_service::model_only(svc)
            || crate::services::retired_service_service::is_retired(svc)
        {
            continue;
        }
        if !authorizable_platform(svc) {
            continue;
        }
        let mut executable = true;
        if svc.requires_user_credential {
            if let Some(conn) = conn_map.get(svc.id.as_str()) {
                let stored = conn.credential_encrypted.as_ref().is_some_and(|bytes| {
                    !matches!(service_scope, ServiceScope::WorkspaceSetup) || !bytes.is_empty()
                });
                executable = stored || node_route_set.contains(svc.id.as_str());
            } else {
                continue;
            }
        }
        if !include_non_executable && !executable {
            continue;
        }
        if seen_ids.insert(svc.id.clone()) {
            valid_platform_services.push((svc, executable));
        }
    }

    for svc in &auto_services {
        if seen_ids.contains(&svc.id) || crate::services::platform_key_service::model_only(svc) {
            continue;
        }
        if !authorizable_platform(svc) {
            continue;
        }
        if let Some(conn) = conn_map.get(svc.id.as_str())
            && !conn.is_active
        {
            continue;
        }
        if seen_ids.insert(svc.id.clone()) {
            valid_platform_services.push((svc, true));
        }
    }

    // -----------------------------------------------------------------------
    drop(mcp_platform);
    let mcp_connections = discovery_interval!(mcp_connections);
    // Phase 2: Load UserService tools (personal + org-shared)
    // -----------------------------------------------------------------------

    let mut connections = load_callable_user_services(
        db,
        node_ws_manager,
        user_id,
        include_non_executable,
        node_scope,
        grants,
        options,
    )
    .await?;

    if matches!(service_scope, ServiceScope::WorkspaceSetup) {
        Box::pin(workspace::connected(
            db,
            user_id,
            grants,
            options.providers,
            &node_route_set,
            &mut valid_platform_services,
            &mut connections,
        ))
        .await?;
    }
    let CallableUserServices {
        selected: all_user_services,
        shadowed_connections,
        catalogs,
    } = connections;

    // Executable discovery deduplicates executable rows. Authorization retains
    // an offline connection's identity too; a platform copy must not silently
    // replace that configured credential when the grant editor saves its slug.
    let executable_catalog_ids: HashSet<&str> = all_user_services
        .iter()
        .filter(|r| options.authorization_targets.is_some() || r.executable)
        .filter_map(|r| r.service.catalog_service_id.as_deref())
        .collect();
    let executable_slugs: HashSet<&str> = all_user_services
        .iter()
        .filter(|r| options.authorization_targets.is_some() || r.executable)
        .map(|r| r.service.slug.as_str())
        .collect();

    // Also block platform tools whose catalog id / slug is claimed by a
    // node-pinned `UserService`, regardless of current executability.
    // Without this, a user-pinned service whose node is offline would
    // be dropped from the user-tool list, letting the auto-connected
    // platform copy of the same catalog entry fall through the dedup
    // and expose `execute_tool` as a direct HTTP route — defeating the
    // user's "route via node" choice (twelfth-round Codex review P1).
    //
    // Scope: personal services always, org services only when the
    // caller's effective membership scope actually allows them.
    // Previously this bulk-loaded the org owner's entire service table,
    // which could suppress a platform tool for a scoped member just
    // because some *other* service in the same org was pinned to a
    // node — even though the member couldn't access it (thirteenth-
    // round Codex P1). Must match `load_callable_user_services`'s
    // scope handling.
    let mut blocked_catalog_ids: HashSet<String> = executable_catalog_ids
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let mut blocked_slugs: HashSet<String> =
        executable_slugs.iter().map(|s| (*s).to_string()).collect();
    let personal_pinned: Vec<UserService> =
        if matches!(service_scope, ServiceScope::Organization { .. }) {
            Vec::new()
        } else {
            crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
                .find(doc! {
                    "user_id": user_id,
                    "is_active": true,
                    "service_type": "http",
                    "node_id": { "$type": "string", "$ne": "" },
                })
                .await?
                .try_collect::<Vec<_>>()
                .await?
                .into_iter()
                .filter(|service| service_scope.allows_user_service(service))
                .collect()
        };
    for svc in &personal_pinned {
        // Always block, even when the pinned `node_id` is out of the
        // caller's API-key scope. `execute_tool` for the platform copy
        // of the same catalog entry resolves the user's pinned
        // `UserService` via `resolve_from_user_service` and then
        // rejects with `ApiKeyScopeForbidden` on the out-of-scope
        // node — so listing the platform copy here would surface a
        // tool the scoped agent could never actually call
        // (thirtieth-round Codex P2, reverting the twenty-ninth-
        // round change).
        if let Some(cat) = svc.catalog_service_id.clone() {
            blocked_catalog_ids.insert(cat);
        }
        blocked_slugs.insert(svc.slug.clone());
    }
    {
        for m in grants.memberships() {
            if !m.role.can_proxy() {
                continue;
            }
            if let ServiceScope::Organization { access } = service_scope
                && m.org_user_id != access.owner()
            {
                continue;
            }
            let effective_scope =
                crate::services::org_role_scope_service::effective_scope_for_membership(db, m)
                    .await?;
            let org_pinned: Vec<UserService> =
                crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
                    .find(doc! {
                            "user_id": &m.org_user_id,
                            "is_active": true,
                            "service_type": "http",
                            "node_id": { "$type": "string", "$ne": "" },
                    })
                    .await?
                    .try_collect()
                    .await?;
            for svc in org_pinned {
                if !service_scope.allows_user_service(&svc) {
                    continue;
                }
                if !crate::services::user_service_service::role_can_proxy_service(m.role, &svc) {
                    continue;
                }
                if !crate::services::org_role_scope_service::scope_allows(&effective_scope, &svc.id)
                {
                    continue;
                }
                // Mirror the personal-pinned loop: always block the
                // platform copy even when the org-pinned node is out
                // of the caller's API-key scope. `execute_tool` will
                // reject with `ApiKeyScopeForbidden` on the out-of-
                // scope node, so the platform copy cannot actually be
                // called in that case either (thirtieth-round Codex
                // P2, reverting the twenty-ninth-round change).
                if let Some(cat) = svc.catalog_service_id {
                    blocked_catalog_ids.insert(cat);
                }
                blocked_slugs.insert(svc.slug);
            }
        }
    }

    // -----------------------------------------------------------------------
    drop(mcp_connections);
    let mcp_endpoints = discovery_interval!(mcp_endpoints);
    // Phase 3: Load ServiceEndpoints for both platform and user services
    // -----------------------------------------------------------------------

    // Collect all catalog/downstream IDs that need endpoints
    let mut endpoint_service_ids: Vec<&str> = valid_platform_services
        .iter()
        .map(|(service, _)| service.id.as_str())
        .collect();
    for r in &all_user_services {
        if let Some(catalog_id) = r.service.catalog_service_id.as_deref() {
            endpoint_service_ids.push(catalog_id);
        }
    }
    endpoint_service_ids.sort_unstable();
    endpoint_service_ids.dedup();

    let all_endpoints: Vec<ServiceEndpoint> = if endpoint_service_ids.is_empty() {
        vec![]
    } else {
        db.collection::<ServiceEndpoint>(SERVICE_ENDPOINTS)
            .find(doc! {
                "service_id": { "$in": &endpoint_service_ids },
                "is_active": true,
            })
            .await?
            .try_collect()
            .await?
    };

    let mut eps_by_svc: HashMap<&str, Vec<&ServiceEndpoint>> = HashMap::new();
    for ep in &all_endpoints {
        if ep.publication != crate::models::service_endpoint::PublicationState::Published {
            continue;
        }
        eps_by_svc
            .entry(ep.service_id.as_str())
            .or_default()
            .push(ep);
    }

    // Load UserEndpoints for label info
    let user_endpoint_ids: Vec<&str> = all_user_services
        .iter()
        .map(|r| r.service.endpoint_id.as_str())
        .collect();
    let user_endpoints: Vec<UserEndpoint> = if user_endpoint_ids.is_empty() {
        vec![]
    } else {
        crate::services::service_history::collection::<UserEndpoint>(db, USER_ENDPOINTS)
            .find(doc! { "_id": { "$in": &user_endpoint_ids } })
            .await?
            .try_collect()
            .await?
    };
    let endpoints_by_id: HashMap<&str, &UserEndpoint> = user_endpoints
        .iter()
        .map(|ep| (ep.id.as_str(), ep))
        .collect();

    // -----------------------------------------------------------------------
    drop(mcp_endpoints);
    let _mcp_assembly = discovery_interval!(mcp_assembly);
    // Phase 4: Assemble results -- user services first, dedup platform after
    // -----------------------------------------------------------------------

    let mut result: Vec<McpToolService> = Vec::new();

    // Catalog recommended_skills by service id, for instance fallback.
    let catalog_skills_by_id: HashMap<&str, &Vec<String>> = valid_platform_services
        .iter()
        .filter_map(|(svc, _)| {
            svc.recommended_skills
                .as_ref()
                .map(|skills| (svc.id.as_str(), skills))
        })
        .collect();

    let catalog_refs_by_id: HashMap<_, _> = valid_platform_services
        .iter()
        .map(|(svc, _)| {
            (
                svc.id.as_str(),
                (svc.recommended_skill_refs.clone(), svc.skills_revision),
            )
        })
        .collect();

    // 4a. User-managed services
    for r in &all_user_services {
        let us = &r.service;
        let catalog_policy = us
            .catalog_service_id
            .as_deref()
            .and_then(|id| catalogs.get(id));
        // Hidden model infrastructure must not leak through ordinary tools or
        // unavailable-connection diagnostics, even for stale own-key bindings.
        if catalog_policy.is_some_and(crate::services::platform_key_service::model_only) {
            continue;
        }
        let retired_catalog =
            catalog_policy.is_some_and(crate::services::retired_service_service::is_retired);
        if options.authorization_targets.is_some()
            && (retired_catalog
                || catalog_policy
                    .is_some_and(|catalog| catalog.slug == super::assistant_nyxagent::SERVICE_SLUG)
                || !endpoints_by_id.contains_key(us.endpoint_id.as_str()))
        {
            continue;
        }
        let user_endpoint = endpoints_by_id.get(us.endpoint_id.as_str()).copied();
        let endpoint_label = user_endpoint
            .map(|ep| ep.label.as_str())
            .unwrap_or(&us.slug);

        let user_spec_url = user_endpoint.and_then(|ep| ep.openapi_spec_url.as_deref());
        let (published, is_generic, invalid_openapi_contract) = if retired_catalog {
            (
                ParsedMcpEndpoints {
                    endpoints: Vec::new(),
                    durable_metadata: HashMap::new(),
                },
                false,
                false,
            )
        } else if let Some(catalog_id) = us.catalog_service_id.as_deref() {
            // Catalog-backed: the instance's user-mounted spec is a
            // deliberate per-instance override and takes precedence over
            // the template's registered ServiceEndpoint rows. A broken or
            // empty user spec falls back to the template rows when they
            // exist so a bad override never takes a working catalog
            // service offline; with no rows either, it degrades to the
            // generic proxy tool exactly like a custom endpoint (#1290).
            let template_rows = eps_by_svc
                .get(catalog_id)
                .map(|eps| ParsedMcpEndpoints {
                    endpoints: stored_service_endpoints_to_mcp(eps, catalog_policy),
                    durable_metadata: service_endpoint_durable_metadata(
                        eps,
                        catalog_policy.map(|service| service.slug.as_str()),
                    ),
                })
                .unwrap_or_else(|| ParsedMcpEndpoints {
                    endpoints: Vec::new(),
                    durable_metadata: HashMap::new(),
                });
            match user_spec_url.filter(|_| {
                catalog_policy.is_none_or(|service| {
                    service.offering_kind != crate::models::downstream_service::OfferingKind::Tool
                })
            }) {
                Some(spec_url) => {
                    match try_user_spec_endpoints(spec_url, &r.effective_owner_id, &us.id).await {
                        Some(instance_endpoints) => (instance_endpoints, false, false),
                        None if !template_rows.endpoints.is_empty() => {
                            (template_rows, false, false)
                        }
                        None => (generic_proxy_endpoints(endpoint_label), true, true),
                    }
                }
                None => (template_rows, false, false),
            }
        } else if let Some(spec_url) = user_spec_url {
            // Custom endpoint with a user-supplied OpenAPI spec: fetch + parse
            // through the hardened cache and surface each
            // operation as a tool.
            user_spec_endpoints(spec_url, &r.effective_owner_id, &us.id, endpoint_label).await
        } else {
            (generic_proxy_endpoints(endpoint_label), true, false)
        };
        let mut published = published;
        // A failed mount can fall back to stored catalog rows. Preserve a
        // catalog image publisher there so the merge below can rebind its row.
        if user_spec_url.is_some() {
            for endpoint in &mut published.endpoints {
                if !super::image_publication::candidate(endpoint) {
                    endpoint.attachment_input = super::lark_attachment_tool::untrusted(endpoint);
                }
            }
        }
        if let Some(catalog_id) = us.catalog_service_id.as_deref() {
            let rows: Vec<_> = eps_by_svc
                .get(catalog_id)
                .into_iter()
                .flatten()
                .copied()
                .filter(|row| row.name == super::image_publication::OPERATION)
                .collect();
            super::image_publication::append_catalog_operation(
                &mut published.endpoints,
                &rows,
                catalog_policy,
            );
            let added: Vec<_> = rows
                .into_iter()
                .filter(|row| {
                    published.endpoints.iter().any(|endpoint| {
                        endpoint.endpoint_id == row.id
                            && super::image_publication::candidate(endpoint)
                    })
                })
                .collect();
            let metadata = service_endpoint_durable_metadata(
                &added,
                catalog_policy.map(|catalog| catalog.slug.as_str()),
            );
            published.durable_metadata.extend(metadata);
            let reader_rows: Vec<_> = eps_by_svc
                .get(catalog_id)
                .into_iter()
                .flatten()
                .copied()
                .filter(|row| row.name == super::lark_base_attachment_read::OPERATION)
                .collect();
            if let Some(row) = super::lark_base_attachment_read::append_catalog_operation(
                &mut published.endpoints,
                &reader_rows,
                catalog_policy,
                user_spec_url,
            ) {
                published
                    .durable_metadata
                    .extend(service_endpoint_durable_metadata(
                        &[row],
                        catalog_policy.map(|catalog| catalog.slug.as_str()),
                    ));
            }
            if let Some(catalog_rows) = eps_by_svc.get(catalog_id) {
                super::raw_attachment_tool::rebind_catalog_operations(
                    &mut published,
                    catalog_rows,
                    catalog_policy,
                    user_spec_url,
                );
            }
        }
        if let Some(catalog) = catalog_policy {
            // A hosted mount can see the new overlay before the fleet has
            // published its guarded operations. Keep the mount's own IDs.
            if matches!(catalog.slug.as_str(), "api-github" | "api-github-pat")
                && user_spec_url.is_some_and(hosted_catalog_spec_url)
            {
                let rows = eps_by_svc
                    .get(catalog.id.as_str())
                    .into_iter()
                    .flatten()
                    .copied();
                published.endpoints.retain(|ep| {
                    !super::catalog_spec_sync::github_git_write(&ep.method, &ep.path)
                        || stored_operation_for_route(ep, rows.clone()).is_some()
                });
            }
            mark_catalog_operations(&mut published, &catalog.slug);
        }

        let recommended_skills = user_endpoint
            .and_then(|ep| ep.recommended_skills.clone())
            .or_else(|| {
                us.catalog_service_id.as_deref().and_then(|catalog_id| {
                    catalog_skills_by_id.get(catalog_id).map(|s| (*s).clone())
                })
            })
            .unwrap_or_default();

        let (recommended_skill_refs, skills_revision) =
            if user_endpoint.is_some_and(|ep| ep.recommended_skills.is_some()) {
                (None, None)
            } else {
                us.catalog_service_id
                    .as_deref()
                    .and_then(|id| catalog_refs_by_id.get(id))
                    .map(|(refs, revision)| (refs.clone(), Some(*revision)))
                    .unwrap_or_default()
            };

        result.push(McpToolService {
            workspace_destinations_pending: catalog_policy
                .is_some_and(super::destination_routing::workspace_destinations_pending),
            recommended_skill_refs,
            skills_revision,
            service_id: us.id.clone(),
            service_name: match service_scope {
                ServiceScope::Organization { access } if access.shared().is_some() => format!(
                    "{} ({})",
                    endpoint_label,
                    if us.user_id == user_id {
                        "your connection; consent required"
                    } else {
                        "owner's shared connection"
                    }
                ),
                _ => endpoint_label.to_string(),
            },
            // A shared tool name permanently identifies one connection. Never
            // let a same-slug actor connection shadow the owner's or vice versa.
            service_slug: match service_scope {
                ServiceScope::Organization { access } if access.shared().is_some() => {
                    format!("shared_{}", us.id.replace('-', ""))
                }
                _ => us.slug.clone(),
            },
            description: None,
            service_category: "user_service".to_string(),
            endpoints: published.endpoints,
            durable_endpoint_metadata: published.durable_metadata,
            recommended_skills,
            source: McpToolSource::UserManaged {
                user_service_id: us.id.clone(),
                catalog_service_id: us.catalog_service_id.clone(),
                effective_owner_id: r.effective_owner_id.clone(),
                node_id: us.node_id.clone(),
                has_server_credential: r.has_server_credential,
            },
            executable: r.executable,
            is_generic_proxy: is_generic,
            invalid_openapi_contract,
            proxy_operation_policy: catalog_policy
                .and_then(|service| service.proxy_operation_policy.clone()),
        });
    }

    // 4b. Platform services (skip those covered by an executable user
    // service OR by a node-pinned UserService — see blocked_* sets).
    for (svc, executable) in valid_platform_services {
        if blocked_catalog_ids.contains(svc.id.as_str()) {
            continue;
        }
        if blocked_slugs.contains(svc.slug.as_str()) {
            continue;
        }

        let endpoint_rows = eps_by_svc.get(svc.id.as_str()).cloned().unwrap_or_default();
        let mut endpoints = stored_service_endpoints_to_mcp(&endpoint_rows, Some(svc));
        super::cma_operation::apply_contracts(&svc.slug, &mut endpoints);
        let durable_endpoint_metadata =
            service_endpoint_durable_metadata(&endpoint_rows, Some(svc.slug.as_str()));

        result.push(McpToolService {
            workspace_destinations_pending:
                super::destination_routing::workspace_destinations_pending(svc),
            recommended_skill_refs: svc.recommended_skill_refs.clone(),
            skills_revision: Some(svc.skills_revision),
            service_id: svc.id.clone(),
            service_name: svc.name.clone(),
            service_slug: svc.slug.clone(),
            description: svc.description.clone(),
            service_category: svc.service_category.clone(),
            endpoints,
            durable_endpoint_metadata,
            recommended_skills: svc.recommended_skills.clone().unwrap_or_default(),
            source: McpToolSource::Platform {
                downstream_service_id: svc.id.clone(),
            },
            executable,
            is_generic_proxy: false,
            invalid_openapi_contract: false,
            proxy_operation_policy: svc.proxy_operation_policy.clone(),
        });
    }

    result.retain(|service| service_scope.permits(service));
    Ok((result, shadowed_connections))
}

/// Convert ServiceEndpoints to McpToolEndpoints.
pub(super) fn service_endpoints_to_mcp(eps: &[&ServiceEndpoint]) -> Vec<McpToolEndpoint> {
    let mut endpoints: Vec<_> = eps
        .iter()
        .map(|ep| McpToolEndpoint {
            attachment_input: None,
            async_operation: ep.async_operation.clone(),
            target_id: ep.target_id.clone(),
            endpoint_id: ep.id.clone(),
            name: ep.name.clone(),
            description: ep.description.clone(),
            method: ep.method.clone(),
            path: ep.path.clone(),
            parameters: ep.parameters.clone(),
            request_body_schema: ep.request_body_schema.clone(),
            request_content_type: ep.request_content_type.clone(),
            request_body_required: ep.effective_request_body_required(),
            result_type: None,
            response_description: ep.response_description.clone(),
            response: ep.response.clone(),
        })
        .collect();
    for endpoint in &mut endpoints {
        endpoint.attachment_input = super::lark_attachment_tool::untrusted(endpoint);
    }
    endpoints
}

fn stored_service_endpoints_to_mcp(
    eps: &[&ServiceEndpoint],
    catalog: Option<&DownstreamService>,
) -> Vec<McpToolEndpoint> {
    let mut endpoints = service_endpoints_to_mcp(eps);
    if let Some(spec) = catalog.and_then(|c| super::catalog_spec_registry::spec_for_slug(&c.slug)) {
        for endpoint in &mut endpoints {
            endpoint.result_type = super::mcp_signatures::catalog_result_type(&spec, endpoint);
        }
    }
    super::lark_attachment_tool::stored_projections(catalog, &mut endpoints);
    super::image_publication::mark_catalog_operations(catalog, &mut endpoints);
    endpoints
}

pub(crate) fn service_endpoint_durable_metadata(
    eps: &[&ServiceEndpoint],
    catalog_slug: Option<&str>,
) -> HashMap<String, McpDurableEndpointMetadata> {
    eps.iter()
        .map(|endpoint| {
            (
                endpoint.id.clone(),
                stored_endpoint_metadata(endpoint, catalog_slug),
            )
        })
        .collect()
}

/// A mounted operation has its own identity. Match a published route before
/// considering names, and refuse an ambiguous match.
pub(super) fn stored_operation_for_route<'a>(
    endpoint: &McpToolEndpoint,
    rows: impl IntoIterator<Item = &'a ServiceEndpoint>,
) -> Option<&'a ServiceEndpoint> {
    let mut matched = None;
    let mut named = None;
    let mut multiple = false;
    for row in rows.into_iter().filter(|row| {
        row.is_active
            && row.publication == crate::models::service_endpoint::PublicationState::Published
            && row.operation_generation > 0
            && row.method.eq_ignore_ascii_case(&endpoint.method)
            && row.path == endpoint.path
    }) {
        multiple |= matched.replace(row).is_some();
        if row.name == endpoint.name && named.replace(row).is_some() {
            return None;
        }
    }
    if multiple { named } else { matched }
}

pub(super) fn stored_endpoint_metadata(
    endpoint: &ServiceEndpoint,
    catalog_slug: Option<&str>,
) -> McpDurableEndpointMetadata {
    let marks = catalog_slug
        .map(|slug| {
            super::catalog_spec_registry::operation_marks(
                slug,
                &endpoint.method,
                &endpoint.path,
                &endpoint.name,
            )
        })
        .unwrap_or_default();
    McpDurableEndpointMetadata {
        risk: endpoint.risk,
        catalog_contract: true,
        destructive: marks.destructive,
        changes_existing: marks.changes_existing,
        append_only: marks.append_only,
        append_only_query: marks.append_only_query,
        supports_idempotency_key: endpoint.supports_idempotency_key,
        operation_generation: endpoint.operation_generation,
        generic_spec_key: None,
    }
}

/// An instance-mounted spec of a catalog service keeps what the catalog
/// overlay says about the operations they share, matched literally by
/// endpoint name or `METHOD path`.
fn mark_catalog_operations(published: &mut ParsedMcpEndpoints, catalog_slug: &str) {
    super::cma_operation::apply_contracts(catalog_slug, &mut published.endpoints);
    for endpoint in &published.endpoints {
        let marks = super::catalog_spec_registry::operation_marks(
            catalog_slug,
            &endpoint.method,
            &endpoint.path,
            &endpoint.name,
        );
        if let Some(metadata) = published.durable_metadata.get_mut(&endpoint.endpoint_id) {
            if endpoint.endpoint_id == GENERIC_PROXY_ENDPOINT_ID {
                metadata.generic_spec_key =
                    super::catalog_spec_registry::spec_key_for_slug(catalog_slug);
            }
            metadata.append_only = metadata.catalog_contract && marks.append_only;
            metadata.append_only_query = marks.append_only_query;
            metadata.destructive |= marks.destructive;
            // Whichever says the operation edits wins.
            metadata.changes_existing = match (metadata.changes_existing, marks.changes_existing) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (own, overlay) => overlay.or(own),
            };
        }
    }
}

#[derive(Clone)]
pub(crate) struct ParsedMcpEndpoints {
    pub(crate) endpoints: Vec<McpToolEndpoint>,
    pub(crate) durable_metadata: HashMap<String, McpDurableEndpointMetadata>,
}

fn generic_proxy_endpoints(service_label: &str) -> ParsedMcpEndpoints {
    let endpoint = build_generic_proxy_endpoint(service_label);
    let durable_metadata = HashMap::from([(
        endpoint.endpoint_id.clone(),
        McpDurableEndpointMetadata {
            risk: None,
            destructive: false,
            changes_existing: None,
            generic_spec_key: None,
            append_only: false,
            append_only_query: None,
            catalog_contract: false,
            supports_idempotency_key: false,
            // The generic proxy is a NyxID-owned protocol operation. Its
            // generation is bumped only when those protocol semantics change;
            // delegated discovery still excludes generic services entirely.
            operation_generation: GENERIC_PROXY_OPERATION_GENERATION,
        },
    )]);
    ParsedMcpEndpoints {
        endpoints: vec![endpoint],
        durable_metadata,
    }
}

/// Only document-derived data belongs here. The loader applies live template
/// rows and service-specific bindings to a private copy.
fn parse_user_spec(
    fetched: &api_docs_service::FetchedSpec,
    spec_url: &str,
    user_service_id: &str,
) -> AppResult<ParsedMcpEndpoints> {
    let _parse = discovery_interval!(mcp_spec_parse);
    let spec = &fetched.value;
    let started = std::time::Instant::now();
    let (mut parsed, budget_exhausted) =
        openapi_parser::parse_openapi_spec_for_url_with_stats(spec, spec_url)?;
    let duration = started.elapsed();
    if budget_exhausted || duration >= std::time::Duration::from_millis(100) {
        tracing::info!(
            user_service_id,
            spec_bytes = fetched.byte_len,
            endpoint_count = parsed.len(),
            parse_ms = duration.as_millis() as u64,
            budget_exhausted,
            "Parsed user OpenAPI spec"
        );
    }
    let hosted = api_docs_service::hosted_catalog_spec_for_url(spec_url)?
        .filter(|hosted| hosted.as_ref() == spec.as_ref());
    if hosted.is_some() {
        // The hosted image publisher is implemented by NyxID. Only its
        // published catalog row can supply the operation during discovery.
        parsed.retain(|ep| {
            !(ep.name == super::image_publication::OPERATION
                && ep.path == super::image_publication::PATH)
        });
    }
    let mut endpoints = parsed_endpoints_to_mcp(parsed);
    for endpoint in &mut endpoints.endpoints {
        let operation = &spec["paths"][&endpoint.path][endpoint.method.to_ascii_lowercase()];
        endpoint.result_type =
            super::mcp_signatures::result_type(spec, operation, &endpoint.response);
    }
    // Async contracts come only from the exact compiled overlay; a different
    // document at a lookalike hosted URL never supplies NyxID extensions.
    if let Some(hosted) = hosted {
        for endpoint in &mut endpoints.endpoints {
            if let Some(value) = hosted["paths"][&endpoint.path]
                [endpoint.method.to_ascii_lowercase()]
            .get("x-nyxid-async-operation")
            {
                let contract = serde_json::from_value(value.clone()).map_err(|_| {
                    AppError::ValidationError("Invalid async operation contract".into())
                })?;
                super::async_service_operation::validate_contract(&contract, &hosted)?;
                endpoint.async_operation = Some(contract);
            }
        }
    }
    Ok(endpoints)
}

/// Convert parsed operations into MCP endpoints with unique identities.
///
/// Producers do publish specs whose `operationId` repeats (api.jina.ai did),
/// and a repeated identity would otherwise make the whole operation catalog
/// ambiguous. Operations sharing an `operationId` fall back to their
/// method/path identity, tool names are disambiguated with a numeric suffix,
/// and any operation whose identity still collides is dropped.
fn parsed_endpoints_to_mcp(parsed: Vec<openapi_parser::ParsedEndpoint>) -> ParsedMcpEndpoints {
    let mut operation_id_counts: HashMap<String, usize> = HashMap::new();
    for parsed_endpoint in &parsed {
        if let Some(operation_id) = parsed_endpoint.source_operation_id.as_deref() {
            *operation_id_counts
                .entry(operation_id.trim().to_owned())
                .or_default() += 1;
        }
    }
    let mut endpoints: Vec<McpToolEndpoint> = Vec::with_capacity(parsed.len());
    let mut durable_metadata = HashMap::with_capacity(parsed.len());
    let mut names: HashSet<String> = HashSet::with_capacity(parsed.len());
    for mut parsed_endpoint in parsed {
        let source_operation_id = parsed_endpoint
            .source_operation_id
            .as_deref()
            .filter(|operation_id| operation_id_counts.get(operation_id.trim()) == Some(&1));
        let endpoint_id = opaque_operation_id(
            source_operation_id,
            &parsed_endpoint.method,
            &parsed_endpoint.path,
        );
        if durable_metadata.contains_key(&endpoint_id) {
            tracing::warn!(
                method = %parsed_endpoint.method,
                "Dropping OpenAPI operation with a duplicate identity"
            );
            continue;
        }
        if !names.insert(parsed_endpoint.name.clone()) {
            let base = parsed_endpoint.name.clone();
            let mut suffix = 2usize;
            while !names.insert(format!("{base}_{suffix}")) {
                suffix += 1;
            }
            parsed_endpoint.name = format!("{base}_{suffix}");
        }
        durable_metadata.insert(
            endpoint_id.clone(),
            McpDurableEndpointMetadata {
                risk: parsed_endpoint.risk,
                destructive: parsed_endpoint.destructive,
                changes_existing: parsed_endpoint.changes_existing,
                generic_spec_key: None,
                append_only: false,
                append_only_query: None,
                catalog_contract: false,
                supports_idempotency_key: parsed_endpoint.supports_idempotency_key,
                // Remote instance specs have no durable producer revision.
                // Their endpoint-contract digest remains the exact approval
                // fence, while the caller-visible generation is null.
                operation_generation: 0,
            },
        );
        endpoints.push(McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            // Dynamic operations have no persisted row. Hash the producer's
            // OpenAPI operationId, falling back to canonical method/path, so
            // callers receive a stable opaque ID and never derive identity.
            endpoint_id,
            name: parsed_endpoint.name,
            description: parsed_endpoint.description,
            method: parsed_endpoint.method,
            path: parsed_endpoint.path,
            parameters: parsed_endpoint.parameters,
            request_body_schema: parsed_endpoint.request_body_schema,
            request_content_type: parsed_endpoint.request_content_type,
            request_body_required: parsed_endpoint.request_body_required,
            result_type: None,
            response_description: None,
            response: parsed_endpoint.response,
        });
    }
    for endpoint in &mut endpoints {
        endpoint.attachment_input = super::lark_attachment_tool::untrusted(endpoint);
    }
    ParsedMcpEndpoints {
        endpoints,
        durable_metadata,
    }
}

/// Fetch and parse a user-mounted OpenAPI spec, returning `Some(endpoints)`
/// only when it yields at least one operation. Empty or unusable specs log
/// and return `None` so the caller can pick the right fallback (catalog
/// template rows or the generic proxy tool).
async fn try_user_spec_endpoints(
    spec_url: &str,
    owner_id: &str,
    user_service_id: &str,
) -> Option<ParsedMcpEndpoints> {
    let fetch = discovery_interval!(mcp_spec_fetch);
    let fetched = api_docs_service::fetch_mcp_spec(spec_url, owner_id)
        .await
        .ok()?;
    drop(fetch);
    fetched
        .mcp_endpoints
        .get_or_init(
            || match parse_user_spec(&fetched, spec_url, user_service_id) {
                Ok(mut parsed) if !parsed.endpoints.is_empty() => {
                    // A hosted catalog overlay is served from NyxID's own copy, never
                    // fetched: it is as much a catalog contract as a stored row.
                    if hosted_catalog_spec_url(spec_url) {
                        for metadata in parsed.durable_metadata.values_mut() {
                            metadata.catalog_contract = true;
                        }
                    }
                    Some(parsed)
                }
                Ok(_) => {
                    tracing::debug!(
                        user_service_id = %user_service_id,
                        spec_url = %crate::services::url_validation::url_host_for_logs(spec_url),
                        "Parsed user OpenAPI spec contained no operations"
                    );
                    None
                }
                Err(error) => {
                    tracing::warn!(
                        user_service_id = %user_service_id,
                        spec_url = %crate::services::url_validation::url_host_for_logs(spec_url),
                        code = error.error_code(),
                        "Failed to parse user OpenAPI spec"
                    );
                    None
                }
            },
        )
        .clone()
}

/// Whether a spec URL is one of NyxID's hosted catalog overlays, which the
/// spec fetch serves from the compiled overlay, whatever the host.
fn hosted_catalog_spec_url(spec_url: &str) -> bool {
    api_docs_service::hosted_catalog_spec_for_url(spec_url).is_ok_and(|spec| spec.is_some())
}

/// Resolve a user-mounted OpenAPI spec into `(endpoints, is_generic_proxy,
/// invalid_openapi_contract)`. On an empty or unparseable spec we silently
/// fall back to the generic proxy tool so a broken spec URL never takes the
/// service offline for the agent.
async fn user_spec_endpoints(
    spec_url: &str,
    owner_id: &str,
    user_service_id: &str,
    endpoint_label: &str,
) -> (ParsedMcpEndpoints, bool, bool) {
    match try_user_spec_endpoints(spec_url, owner_id, user_service_id).await {
        Some(parsed) => (parsed, false, false),
        None => (generic_proxy_endpoints(endpoint_label), true, true),
    }
}

/// A resolved user service ready for MCP tool generation.
struct ResolvedUserService {
    service: UserService,
    effective_owner_id: String,
    has_server_credential: bool,
    executable: bool,
}

struct CallableUserServices {
    selected: Vec<ResolvedUserService>,
    shadowed_connections: usize,
    // Classification and tool projection share the same live rows for this load.
    catalogs: HashMap<String, DownstreamService>,
}

/// Load all callable UserServices for the user: personal + org-shared (where
/// the membership allows proxy access). Filters out services with unsatisfied
/// credentials unless they are node-routed with an online node.
async fn load_callable_user_services(
    db: &mongodb::Database,
    node_ws_manager: &NodeWsManager,
    user_id: &str,
    include_non_executable: bool,
    node_scope: NodeScope<'_>,
    grants: &crate::services::platform_key_service::OwnerGrants,
    options: &UserToolLoadOptions<'_, '_>,
) -> AppResult<CallableUserServices> {
    let providers = options.providers;
    let service_scope = options.service_scope;
    // -- Personal services --
    // Organization specialists are bound to their organization, so avoid
    // loading personal rows that the service scope will discard. For an
    // allow-list, filter before credential and node-route batches as well.
    let mut personal_services: Vec<UserService> =
        if matches!(service_scope, ServiceScope::Organization { .. }) {
            Vec::new()
        } else {
            crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
                .find(doc! { "user_id": user_id, "is_active": true, "service_type": "http" })
                .await?
                .try_collect::<Vec<_>>()
                .await?
                .into_iter()
                .filter(|service| service_scope.allows_user_service(service))
                .collect()
        };

    // Collect all api_key_ids from personal + org services for batch lookup
    let mut all_api_key_ids: Vec<String> = personal_services
        .iter()
        .filter_map(|us| us.api_key_id.clone())
        .collect();

    // -- Org-shared services --
    let mut org_services: Vec<(UserService, String)> = Vec::new(); // (service, org_user_id)
    if let ServiceScope::Organization { access } = service_scope {
        let org_svcs: Vec<UserService> = if let Some(shared) = access.shared() {
            let mut connections: Vec<_> = shared.connections().values().cloned().collect();
            connections.sort_by(|a, b| a.id.cmp(&b.id));
            connections
        } else {
            crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
                .find(doc! {
                    "user_id": access.owner(),
                    "is_active": true,
                    "service_type": "http",
                })
                .await?
                .try_collect()
                .await?
        };
        for svc in org_svcs {
            if access.allows_service(&svc) {
                if let Some(ak_id) = &svc.api_key_id {
                    all_api_key_ids.push(ak_id.clone());
                }
                let owner = svc.user_id.clone();
                org_services.push((svc, owner));
            }
        }
    } else {
        for m in grants.memberships() {
            if !m.role.can_proxy() {
                continue; // Viewers cannot call MCP tools
            }
            let effective_scope =
                crate::services::org_role_scope_service::effective_scope_for_membership(db, m)
                    .await?;

            let org_svcs: Vec<UserService> =
                crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
                    .find(doc! {
                        "user_id": &m.org_user_id,
                        "is_active": true,
                        "service_type": "http",
                    })
                    .await?
                    .try_collect()
                    .await?;

            for svc in org_svcs {
                if !crate::services::user_service_service::role_can_proxy_service(m.role, &svc) {
                    continue;
                }
                if !crate::services::org_role_scope_service::scope_allows(&effective_scope, &svc.id)
                {
                    continue;
                }
                if !service_scope.allows_user_service(&svc) {
                    continue;
                }
                if let Some(ak_id) = &svc.api_key_id {
                    all_api_key_ids.push(ak_id.clone());
                }
                org_services.push((svc, m.org_user_id.clone()));
            }
        }
    }

    // Resolve catalog-held credentials from one batch shared across all owners.
    let catalog_ids: Vec<&str> = personal_services
        .iter()
        .chain(org_services.iter().map(|(s, _)| s))
        .filter_map(|s| s.catalog_service_id.as_deref())
        .collect();
    let catalogs: Vec<DownstreamService> = if catalog_ids.is_empty() {
        vec![]
    } else {
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find(doc! { "_id": { "$in": &catalog_ids } })
            .await?
            .try_collect()
            .await?
    };
    let catalog_map: HashMap<_, _> = catalogs.into_iter().map(|c| (c.id.clone(), c)).collect();
    let visible = |service: &UserService| {
        let active = service
            .catalog_service_id
            .as_ref()
            .and_then(|id| catalog_map.get(id))
            .is_some_and(|catalog| catalog.is_active);
        super::user_service_service::visible_in_inventory(service, active)
    };
    personal_services.retain(visible);
    org_services.retain(|(service, _)| visible(service));

    // Batch-load active API keys
    all_api_key_ids.sort_unstable();
    all_api_key_ids.dedup();
    let active_api_keys: Vec<UserApiKey> = if all_api_key_ids.is_empty() {
        vec![]
    } else {
        crate::services::service_history::collection::<UserApiKey>(db, USER_API_KEYS)
            .find(doc! { "_id": { "$in": &all_api_key_ids }, "status": "active" })
            .await?
            .try_collect()
            .await?
    };
    // Map key ID -> credential_type for distinguishing node_managed from real keys
    let mut active_key_map = HashMap::new();
    for key in &active_api_keys {
        if matches!(service_scope, ServiceScope::WorkspaceSetup)
            && !Box::pin(proxy_service::credential_is_materializable(db, key)).await?
        {
            continue;
        }
        active_key_map.insert(key.id.as_str(), key.credential_type.as_str());
    }

    // Precompute "is any routing candidate dispatchable?" per node-routed
    // service so `classify_credential` can report a tool as executable
    // when the pinned node is offline but a dispatchable fallback binding is
    // available (tenth-round Codex P2). Without this, agents lose
    // access to a service during exactly the kind of failover that
    // NodeServiceBinding was designed to enable. Cost is an extra DB
    // round-trip per node-routed service; acceptable on the discovery
    // path (not the hot proxy path).
    let mut service_has_dispatchable_route: HashMap<String, bool> = HashMap::new();
    let node_routed_refs: Vec<(&UserService, &str)> = personal_services
        .iter()
        .map(|s| (s, user_id))
        .chain(
            org_services
                .iter()
                .map(|(s, org_user_id)| (s, org_user_id.as_str())),
        )
        .filter(|(s, _)| s.node_id.as_deref().is_some_and(|n| !n.is_empty()))
        .collect();
    for (svc, effective_owner) in node_routed_refs {
        // Primary must be in-scope. `execute_tool`'s UserManaged path
        // hard-rejects with `ApiKeyScopeForbidden` when the resolved
        // primary `node_id` is not in the API key's allow-list —
        // before trying any fallback. Advertising a tool as executable
        // when the primary is out of scope would make every invocation
        // 403 (eighteenth-round Codex P2). Fallbacks alone can't rescue
        // that configuration for a scoped key.
        let primary_in_scope = svc
            .node_id
            .as_deref()
            .is_some_and(|nid| node_scope.permits(nid));
        if !primary_in_scope {
            service_has_dispatchable_route.insert(svc.id.clone(), false);
            continue;
        }
        let primary_dispatchable = match svc.node_id.as_deref() {
            Some(nid) => node_routing_service::is_node_id_dispatchable(db, nid, node_ws_manager)
                .await
                .unwrap_or(false),
            None => false,
        };
        if primary_dispatchable {
            service_has_dispatchable_route.insert(svc.id.clone(), true);
            continue;
        }
        // `NodeServiceBinding.service_id` is keyed by the catalog
        // (`DownstreamService`) id, not the `UserService` id. Custom
        // services have no catalog id and therefore no failover
        // bindings — their only routing option is the primary node
        // (eleventh-round Codex review P2).
        //
        // Scope-aware: fallback nodes outside the caller's API-key
        // node allow-list are excluded here, matching the scope filter
        // `execute_tool` applies at invocation time (seventeenth-round
        // Codex review P2). Without this, a scoped key could see a
        // tool as executable solely because an out-of-scope fallback
        // is online, then every call would fail after the scope filter
        // trimmed the fallback chain away.
        let any_dispatchable = if let Some(ref catalog_service_id) = svc.catalog_service_id {
            let fallbacks = node_routing_service::list_dispatchable_binding_node_ids(
                db,
                effective_owner,
                catalog_service_id,
                node_ws_manager,
            )
            .await
            .unwrap_or_default();
            fallbacks.iter().any(|nid| node_scope.permits(nid))
        } else {
            false
        };
        service_has_dispatchable_route.insert(svc.id.clone(), any_dispatchable);
    }

    // A shared catalog may contain the owner's explicitly shared platform
    // connection and an actor-owned account connection. Platform ACLs must be
    // checked against the connection owner in this lane; using the actor for
    // the owner's row would make a valid owner grant disappear from discovery.
    let shared_principal = match service_scope {
        ServiceScope::Organization { access } if access.shared().is_some() => Some(user_id),
        _ => None,
    };
    // Resolve authority and credential state before slug collisions. A
    // temporarily unavailable preferred connection still owns its slug.
    let mut candidates = Vec::new();
    for us in personal_services {
        // A retained deletion marker is not a temporary execution outage.
        if options.authorization_targets.is_some() && us.deleted_at.is_some() {
            continue;
        }
        let primary_in_scope = us
            .node_id
            .as_deref()
            .filter(|node| !node.is_empty())
            .is_none_or(|node| node_scope.permits(node));
        if !primary_in_scope {
            continue;
        }
        let has_route = service_has_dispatchable_route
            .get(&us.id)
            .copied()
            .unwrap_or(false);
        let platform_principal = shared_principal
            .map(|_| us.user_id.as_str())
            .unwrap_or(&us.user_id);
        let cred_info = match platform_credential_classification(
            &us,
            platform_principal,
            &catalog_map,
            providers,
            grants,
        ) {
            // Unavailable platform bindings can mean the live audience grant
            // was revoked. Authorization must preserve that boundary; only
            // ordinary credential and node outages are grantable while offline.
            Some(info) if options.authorization_targets.is_some() && !info.is_executable => {
                continue;
            }
            Some(info) => info,
            None => classify_credential(&us, &active_key_map, has_route),
        };
        candidates.push(ResolvedUserService {
            service: us,
            effective_owner_id: user_id.to_string(),
            has_server_credential: cred_info.has_server_credential,
            executable: cred_info.is_executable,
        });
    }
    for (us, org_user_id) in org_services {
        // A retained deletion marker is not a temporary execution outage.
        if options.authorization_targets.is_some() && us.deleted_at.is_some() {
            continue;
        }
        let primary_in_scope = us
            .node_id
            .as_deref()
            .filter(|node| !node.is_empty())
            .is_none_or(|node| node_scope.permits(node));
        if !primary_in_scope {
            continue;
        }
        let has_route = service_has_dispatchable_route
            .get(&us.id)
            .copied()
            .unwrap_or(false);
        let platform_principal = shared_principal
            .map(|_| us.user_id.as_str())
            .unwrap_or(&us.user_id);
        let cred_info = match platform_credential_classification(
            &us,
            platform_principal,
            &catalog_map,
            providers,
            grants,
        ) {
            // Unavailable platform bindings can mean the live audience grant
            // was revoked. Authorization must preserve that boundary; only
            // ordinary credential and node outages are grantable while offline.
            Some(info) if options.authorization_targets.is_some() && !info.is_executable => {
                continue;
            }
            Some(info) => info,
            None => classify_credential(&us, &active_key_map, has_route),
        };
        candidates.push(ResolvedUserService {
            service: us,
            effective_owner_id: org_user_id,
            has_server_credential: cred_info.has_server_credential,
            executable: cred_info.is_executable,
        });
    }

    // Choose a winner independently for each slug, then retain the original
    // catalog order for the selected rows. Preference IDs affect collision
    // ownership, not the slots used by discovery ordering.
    let preference_scope = options
        .authorization_targets
        .map(ServiceScope::Preferring)
        .unwrap_or(service_scope);
    // Org grants address exact connection IDs; same-slug connections must all
    // round-trip through the editor. Executable tool discovery still picks one.
    let winner_indices = if options.authorization_targets.is_some()
        && matches!(service_scope, ServiceScope::Organization { .. })
    {
        (0..candidates.len()).collect()
    } else {
        select_slug_winner_indices(&candidates, preference_scope, user_id)
    };
    let shadowed_connections = candidates.len().saturating_sub(winner_indices.len());
    let mut selected: Vec<ResolvedUserService> = candidates
        .into_iter()
        .enumerate()
        .filter_map(|(index, candidate)| winner_indices.contains(&index).then_some(candidate))
        .collect();
    if !include_non_executable {
        selected.retain(|candidate| candidate.executable);
    }
    Ok(CallableUserServices {
        selected,
        shadowed_connections,
        catalogs: catalog_map,
    })
}

struct CredentialClassification {
    /// Whether the service can be called (has credential or online node)
    is_executable: bool,
    /// Whether the backend holds a decrypt-able credential (false for node_managed)
    has_server_credential: bool,
}

/// Classify a UserService's credential availability.
///
/// `node_managed` keys do NOT provide a server-side credential (they decrypt to
/// None) so they require an online node. Regular active keys provide a server
/// credential. No-auth services are always executable.
fn platform_credential_classification(
    service: &UserService,
    principal: &str,
    catalogs: &HashMap<String, DownstreamService>,
    providers: &HashMap<String, crate::models::provider_config::ProviderConfig>,
    grants: &crate::services::platform_key_service::OwnerGrants,
) -> Option<CredentialClassification> {
    if crate::services::platform_key_service::binding(service) != "platform"
        || (service.auth_method == "none" && service.credential_binding.is_none())
    {
        return None;
    }
    let available = service
        .catalog_service_id
        .as_deref()
        .and_then(|id| catalogs.get(id))
        .is_some_and(|catalog| {
            service.node_id.is_none()
                && crate::services::platform_key_service::available_with_grants(
                    catalog,
                    catalog
                        .provider_config_id
                        .as_ref()
                        .and_then(|id| providers.get(id)),
                    principal,
                    grants,
                )
        });
    Some(CredentialClassification {
        is_executable: available,
        has_server_credential: available,
    })
}

fn classify_credential(
    us: &UserService,
    active_key_map: &HashMap<&str, &str>,
    any_routing_node_online: bool,
) -> CredentialClassification {
    // Node routing check runs BEFORE the `auth_method == "none"` fast
    // path: a no-auth service that was explicitly bound to a node is
    // still a "route via node" contract, and MCP must not advertise it
    // as directly executable when the node is offline (Codex P2 of the
    // sixth-round review). Routing is controlled by
    // `UserService.node_id`, independent of the backing
    // `UserApiKey.credential_type` — MCP treats node-routed services as
    // "node or nothing" so the user's network-isolation choice holds
    // even when the backend has the credential bytes stored
    // (NyxID#418 server-held model).
    //
    // `is_executable` uses `any_routing_node_online` instead of just
    // the primary `node_online` so failover via `NodeServiceBinding`
    // keeps tools visible when the pinned node is offline but a dispatchable
    // fallback is online. `execute_tool` honors the same fallback
    // chain via `list_dispatchable_binding_node_ids`, so advertising only
    // the primary's state would hide calls that would otherwise succeed
    // (tenth-round Codex review P2).
    //
    // Treat `node_id: Some("")` as unset: some legacy UserService rows
    // carry an empty string instead of `None`, and every other
    // routing-aware path already filters those out with `$ne: ""`. A
    // naive `is_some()` check would drop those services from MCP
    // discovery even though their credential is perfectly usable via
    // the direct-routing path (fourteenth-round Codex P2).
    let has_explicit_node = us.node_id.as_deref().is_some_and(|n| !n.is_empty());
    if has_explicit_node {
        return CredentialClassification {
            is_executable: any_routing_node_online,
            has_server_credential: false,
        };
    }

    if us.auth_method == "none" {
        return CredentialClassification {
            is_executable: true,
            has_server_credential: true,
        };
    }

    // Direct routing (no node) — fall back to credential_type semantics.
    if let Some(ak_id) = us.api_key_id.as_deref() {
        if let Some(&cred_type) = active_key_map.get(ak_id) {
            let is_node_managed = cred_type == "node_managed" || cred_type == "ssh_certificate";
            if is_node_managed {
                // node_managed keys require the node to be online — but
                // we're on the no-`node_id` branch here, so this state is
                // a stale reconcile artefact; treat it as unexecutable.
                return CredentialClassification {
                    is_executable: false,
                    has_server_credential: false,
                };
            }
            // Real key with server-side credential — direct injection works.
            return CredentialClassification {
                is_executable: true,
                has_server_credential: true,
            };
        }
        // Key exists in service but not in active set (inactive/revoked)
        return CredentialClassification {
            is_executable: false,
            has_server_credential: false,
        };
    }

    // No api_key_id and no node — the service is inert.
    CredentialClassification {
        is_executable: false,
        has_server_credential: false,
    }
}

fn select_slug_winner_indices(
    candidates: &[ResolvedUserService],
    service_scope: ServiceScope<'_>,
    actor: &str,
) -> HashSet<usize> {
    if matches!(service_scope, ServiceScope::Organization { access } if access.shared().is_some()) {
        return (0..candidates.len()).collect();
    }
    let mut winners: HashMap<String, (usize, (usize, usize))> = HashMap::new();
    for (index, candidate) in candidates.iter().enumerate() {
        let priority = (
            service_scope.preference_rank(&candidate.service.id),
            service_scope.owner_rank(actor, &candidate.effective_owner_id),
        );
        match winners.get_mut(&candidate.service.slug) {
            Some((winner_index, winner_priority)) if priority < *winner_priority => {
                *winner_index = index;
                *winner_priority = priority;
            }
            None => {
                winners.insert(candidate.service.slug.clone(), (index, priority));
            }
            _ => {}
        }
    }
    winners.into_values().map(|(index, _)| index).collect()
}

// ---------------------------------------------------------------------------
// Generic proxy endpoint for custom user services
// ---------------------------------------------------------------------------

/// Build a single generic proxy endpoint for custom services that have no
/// predefined API endpoints. Lets the AI make arbitrary HTTP requests.
fn build_generic_proxy_endpoint(service_label: &str) -> McpToolEndpoint {
    McpToolEndpoint {
        attachment_input: None,
        async_operation: None,
        target_id: None,
        endpoint_id: GENERIC_PROXY_ENDPOINT_ID.to_string(),
        name: "request".to_string(),
        description: Some(format!(
            "Make an HTTP request to {service_label}. Specify the method, path, optional raw query string, and optional JSON body. \
             This service publishes no typed operations -- do not guess endpoint paths: check the service's recommended_skills \
             and the Ornn skill registry for a skill that documents it, or follow the nyxid-service-skill-authoring skill to create one."
        )),
        method: "POST".to_string(),
        path: String::new(),
        parameters: None,
        request_body_schema: None,
        request_content_type: Some("application/json".to_string()),
        request_body_required: false,
        result_type: None,
        response_description: None,
        response: OperationResponseContract::default(),
    }
}

pub(crate) const GENERIC_PROXY_ENDPOINT_ID: &str = "nyx_generic_proxy_v1";
pub(crate) const GENERIC_PROXY_OPERATION_GENERATION: i64 = 1;

fn opaque_operation_id(source_operation_id: Option<&str>, method: &str, path: &str) -> String {
    let canonical = match source_operation_id {
        Some(operation_id) => format!("operationId\n{}", operation_id.trim()),
        None => format!(
            "methodPath\n{}\n{}",
            method.trim().to_ascii_uppercase(),
            path.trim()
        ),
    };
    format!("op_{}", hex::encode(Sha256::digest(canonical.as_bytes())))
}

/// Build the JSON Schema input for a generic proxy tool. This is separate from
/// `build_input_schema` because generic tools have a different shape (method +
/// path + body come from arguments, not from endpoint metadata).
fn build_generic_proxy_input_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "method": {
                "type": "string",
                "enum": ["GET", "POST", "PUT", "PATCH", "DELETE"],
                "description": "HTTP method (defaults to GET)"
            },
            "path": {
                "type": "string",
                "description": "Request path, optionally including a raw query string (e.g., /stats?period=today)"
            },
            "query": {
                "type": "string",
                "description": "Optional raw query string without the leading ?. Preserves repeated keys and percent-encoding; omit when path includes a query string."
            },
            "body": {
                "description": "Request body (JSON object). Omit for GET/DELETE requests."
            }
        },
        "required": ["path"]
    })
}

// ---------------------------------------------------------------------------
// Tool definition generation
// ---------------------------------------------------------------------------

/// Generate MCP tool definitions from loaded services.
/// Always includes the built-in `nyx__` meta-tools.
///
/// `activated_service_ids` controls which services' tools are included:
/// - `None` = include all services (backward compat for REST /mcp/config)
/// - `Some(set)` = include only services whose ID is in the set
pub fn generate_tool_definitions(
    services: &[McpToolService],
    activated_service_ids: Option<&HashSet<String>>,
) -> Vec<McpToolDefinition> {
    let mut tools = Vec::new();

    // -- Meta-tools (always present) --
    tools.push(McpToolDefinition {
        name: "nyx__search_tools".to_string(),
        description: "Search by action or output when the tool or schema is unknown. Reuse known schemas. Check availability \
            before declining a request. At equal relevance, saved connection order \
            refills only the existing slots of the same catalog service; unrelated services keep \
            their slots. This order is advisory: choose the appropriate tool for the task. For a Lark/Feishu /wiki/ document link, search wiki_get_node; resolve its node token, then read the supported object on the same connection. Never ask the owner to extract a hidden docx ID. If no connection exists, discover services and use nyx__connect_service for a hosted link; specialists require an explicit grant."
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Search query to filter tools by name or description"
                }
            },
            "required": ["query"]
        }),
    });

    tools.push(McpToolDefinition {
        name: "nyx__discover_services".to_string(),
        description: "Browse available services you can connect to on this NyxID instance. \
            Returns services you are NOT yet connected to. For services you are already \
            connected to, use nyx__list_connected_services. Services that require no \
            credential are auto-connected and appear there."
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Optional search query to filter services by name or description"
                },
                "category": {
                    "type": "string",
                    "enum": ["connection", "internal"],
                    "description": "Optional: filter by service category"
                }
            }
        }),
    });

    tools.push(McpToolDefinition {
        name: "nyx__list_connected_services".to_string(),
        description: "List services you are already connected to, including services that \
            are currently unavailable. Services that require no credential are auto-connected \
            and appear here. This is the complement of nyx__discover_services. Connections of the same service follow the owner's agent order in their original slots; preference_rank is relative to that service. Executable reports current credential and routing availability."
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Optional substring filter over service name, slug, or description"
                }
            },
            "required": []
        }),
    });

    tools.push(McpToolDefinition {
        name: "nyx__connect_service".to_string(),
        description: "Connect to an available service. If a credential is required and omitted, \
            returns a hosted connection URL that the user can open. Provide service_id or service_slug. \
            For assistant chats, call immediately when asked to connect, even if connections exist. \
            Give the hosted link immediately and mention existing_connections in one short line \
            (ownership, label, enabled/disabled; provider account identity is unknown). Never ask \
            whether to proceed, suggest reusing an existing connection instead, or substitute a page link. \
            Platform-key connects create a connection in one step. Other non-hosted connects keep \
            the one-step service connection; already_connected means there is no separate account \
            to add: say it is already connected in one short line. Explain connect_unavailable \
            reasons plainly. Specialists cannot mint links: ask the owner to have NyxBot handle \
            setup, sending a hosted link when supported, followed by a separate specialist grant. Optional scopes request additional OAuth \
            permissions on top of provider defaults through that hosted link; omit credential \
            when requesting scopes. Never enter credentials through assistant chat."
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "service_slug": {"type":"string","description":"Catalog slug, as an alternative to service_id. Provide service_id or service_slug; if both are supplied they must identify the same visible catalog."},
                "use_platform_key": { "type": "boolean", "default": false, "description": "Use an available NyxID platform key" },
                "service_id": {
                    "type": "string",
                    "description": "The service ID to connect to (from discover_services results)"
                },
                "credential": {
                    "type": "string",
                    "description": "Your API key or credential (required for 'connection' type services)"
                },
                "credential_label": {
                    "type": "string",
                    "description": "Optional label for this credential (e.g., 'Production Key')"
                },
                "scopes": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Extra OAuth scopes. For GitHub runs request repo. Offer workflow in addition only for workflow file changes, including merges and branch updates."
                }
            },
            "required": []
        }),
    });

    tools.push(McpToolDefinition {
        name: "nyx__wait_for_connection".to_string(),
        description: "Wait for a hosted service connection to complete. Call this after \
            nyx__connect_service returns pending_connection, then retry the original tool call."
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "connect_link_id": {
                    "type": "string",
                    "description": "Connect link ID returned by nyx__connect_service"
                },
                "timeout_secs": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 120,
                    "default": 30,
                    "description": "Maximum seconds to wait before returning the current status"
                }
            },
            "required": ["connect_link_id"]
        }),
    });

    tools.push(McpToolDefinition {
        name: "nyx__call_tool".to_string(),
        description: "Execute a known tool by name without a search. Use nyx__search_tools \
            for a missing name or inputSchema. Pass the tool_name and arguments_json (a JSON string containing all \
            required parameters from the tool's inputSchema). For chat Notion block reads, \
            use result_query to retrieve relevant sections from the returned block page."
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "tool_name": {
                    "type": "string",
                    "description": "The exact tool name, including its service prefix"
                },
                "arguments_json": {
                    "type": "string",
                    "description": "A JSON string containing all required arguments for the tool. Check the tool's inputSchema from nyx__search_tools results. Example: '{\"graphId\": \"dbeef00f-f2c7-4447-9686-3a6deba65a72\", \"depth\": 2}'. Pass '{}' if the tool takes no arguments."
                },
                "result_query": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 256,
                    "description": "Chat only: for a published Notion block-children GET, return compact sections matching these keywords, with block IDs, revisions and pagination. Searches only the returned page of blocks; set page_size=100 and follow next_cursor if needed. Does not search the workspace or expand nested blocks. Omit for a section index and preview. This field is never sent to the provider."
                }
            },
            "required": ["tool_name", "arguments_json"]
        }),
    });

    tools.push(McpToolDefinition {
        name: "nyx__diagnose_invocation".to_string(),
        description: "Redeem one short-lived NyxID invocation-diagnostic handle using this exact current identity. The original tool error remains authoritative. Call at most once, except one retry when the result explicitly reports diagnostic_not_ready; never retry the failed business operation automatically."
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "handle": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 256,
                    "description": "Opaque nyx_diag_ handle returned by the immediately preceding failed NyxID invocation"
                }
            },
            "required": ["handle"],
            "additionalProperties": false
        }),
    });

    tools.push(McpToolDefinition {
        name: "nyx__ssh_exec".to_string(),
        description: "Execute a command on a remote SSH service. Returns stdout, stderr, \
            and exit code. The command runs on the remote machine authenticated via NyxID \
            SSH certificate."
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "service": {
                    "type": "string",
                    "description": "Service slug or ID of the SSH service to execute on"
                },
                "command": {
                    "type": "string",
                    "description": "Shell command to execute on the remote machine"
                },
                "principal": {
                    "type": "string",
                    "description": "SSH principal (Unix username) to run the command as"
                },
                "timeout_secs": {
                    "type": "integer",
                    "description": "Maximum execution time in seconds (default: 30, max: 300)",
                    "default": 30
                }
            },
            "required": ["service", "command"]
        }),
    });

    tools.push(McpToolDefinition {
        name: "nyx__ssh_list_services".to_string(),
        description: "List available SSH services that can be used for remote command \
            execution."
            .to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {}
        }),
    });

    // -- Per-service tools (filtered by activated set) --
    for service in services {
        let included = match activated_service_ids {
            Some(ids) => ids.contains(&service.service_id),
            None => true, // No filter = include all
        };
        if !included {
            continue;
        }
        for endpoint in &service.endpoints {
            let name = format!("{}__{}", service.service_slug, endpoint.name);
            let mut description = format!(
                "[{}] {}",
                service.service_name,
                endpoint.description.as_deref().unwrap_or(&endpoint.name)
            );
            if endpoint.async_operation.is_some() {
                description.push_str(" Prefer this asynchronous submit for work beyond a quick run. For assistant chat keys, NyxID watches completion and resumes the original thread; end the turn or do other work. Do not busy-poll.");
            }
            let input_schema = if service.is_generic_proxy {
                build_generic_proxy_input_schema()
            } else {
                build_input_schema(endpoint)
            };
            tools.push(McpToolDefinition {
                name,
                description,
                input_schema,
            });
        }
    }

    tools
}

/// MCP behavior hints (`readOnlyHint`, `destructiveHint`, `openWorldHint`)
/// for a tool listed by [`generate_tool_definitions`]. OpenAI plugin review
/// requires all three as explicit booleans on every listed tool.
///
/// Meta-tools use a fixed table. Service tools derive the hints from their
/// HTTP method; generic proxies accept any method and are therefore treated
/// as potentially destructive. Unknown names return `None`.
pub fn tool_annotations(name: &str, services: &[McpToolService]) -> Option<serde_json::Value> {
    let (read_only, destructive, open_world) = match name {
        "nyxid__read_my_account" => (true, false, false),
        "nyxid__check_my_services" => (true, false, true),
        "nyxid__revoke_permission" | "nyxid__end_session" => (false, true, false),
        "nyxid__change_display_name" | "nyxid__update_notifications" => (false, false, false),
        "nyxid__guild_list_contacts"
        | "nyxid__guild_list_workspaces"
        | "nyxid__guild_list_agents"
        | "nyxid__guild_get_work"
        | "nyxid__guild_list_open_work" => (true, false, true),
        "nyxid__guild_ask_person"
        | "nyxid__guild_ask_agent"
        | "nyxid__guild_ask_coordinator"
        | "nyxid__guild_send_message"
        | "nyxid__guild_create_work" => (false, false, true),
        "nyxid__skillset_read" => (true, false, true),
        "nyxid__reminder" => (false, false, true),
        "nyxid__set_agent_operations" => (false, false, false),
        "nyxid__get_settings"
        | "nyxid__get_agent_operations"
        | "nyxid__task_status"
        | "nyxid__list_notifications"
        | "nyxid__list_schedules"
        | "nyxid__read_tool_result" => (true, false, false),
        "nyx__search_tools"
        | "nyx__discover_services"
        | "nyx__list_connected_services"
        | "nyx__diagnose_invocation"
        | "nyx__wait_for_connection"
        | "nyx__ssh_list_services"
        | "nyx__oracle_pools"
        | "nyx__oracle_result"
        | "nyx__oracle_session" => (true, false, false),
        "nyx__connect_service"
        | "nyx__oracle_ask"
        | "nyx__oracle_attach"
        | "nyx__oracle_extract" => (false, false, true),
        "nyx__resource_get" => (false, false, true),
        "nyx__call_tool" | "nyx__ssh_exec" => (false, true, true),
        _ => {
            let (service, endpoint) = resolve_tool_call(name, services)?;
            if service.is_generic_proxy {
                (false, true, true)
            } else {
                match endpoint.method.to_ascii_uppercase().as_str() {
                    "GET" | "HEAD" | "OPTIONS" => (true, false, true),
                    "POST" => (false, false, true),
                    _ => (false, true, true),
                }
            }
        }
    };
    if name == "nyxid__read_tool_result" {
        return Some(
            serde_json::json!({"title":tool_title(name, services)?,"readOnlyHint":true,"destructiveHint":false,"openWorldHint":false,"idempotentHint":true}),
        );
    }
    Some(serde_json::json!({
        "title": tool_title(name, services)?,
        "readOnlyHint": read_only,
        "destructiveHint": destructive,
        "openWorldHint": open_world,
    }))
}

/// Human-readable title for a tool listed by [`generate_tool_definitions`].
/// The Claude connector directory requires a `title` on every tool; it is
/// published both as the tool's top-level `title` and in its annotations.
///
/// Meta-tools use a fixed table. Service tools combine the service name with
/// the operation name; generic proxies describe the raw request they send.
/// Unknown names return `None`.
pub fn tool_title(name: &str, services: &[McpToolService]) -> Option<String> {
    if let Some(title) = fixed_tool_title(name) {
        return Some(title.to_owned());
    }
    let (service, endpoint) = resolve_tool_call(name, services)?;
    let operation = if service.is_generic_proxy {
        "Send a request".to_string()
    } else {
        humanize_operation_name(&endpoint.name)
    };
    Some(format!("{}: {operation}", service.service_name))
}

fn fixed_tool_title(name: &str) -> Option<&'static str> {
    Some(match name {
        "nyxid__get_settings" => "Read NyxBot settings",
        "nyxid__skillset_read" => "Read an attached skillset",
        "nyxid__get_agent_operations" => "List specialist operations by effect",
        "nyxid__set_agent_operations" => "Set specialist operation scope",
        "nyxid__guild_list_workspaces" => "List available workspaces",
        "nyxid__guild_list_agents" => "List workspace agents",
        "nyxid__guild_get_work" => "Read workspace work",
        "nyxid__guild_list_open_work" => "Check workspace progress and blockers",
        "nyxid__guild_create_work" => "Delegate a task or issue",
        "nyxid__draft_workspace" => "Draft a team or add an agent",
        "nyxid__guild_list_contacts" => "List workspace contacts",
        "nyxid__guild_send_message" => "Send a workspace message",
        "nyxid__guild_ask_person" => "Ask the person who gave the goal",
        "nyxid__guild_ask_agent" => "Ask a workspace agent",
        "nyxid__guild_ask_coordinator" => "Ask the workspace coordinator",
        "nyxid__reminder" => "Manage a reminder in this chat",
        "nyxid__task_status" => "Read task execution status",
        "nyxid__list_notifications" => "Read NyxBot notifications",
        "nyxid__list_schedules" => "List NyxBot schedules and automations",
        "nyxid__read_tool_result" => "Read a retained tool result",
        "nyx__resource_get" => "Retrieve a source image",
        "nyx__search_tools" => "Search service tools",
        "nyx__call_tool" => "Call a service tool",
        "nyx__connect_service" => "Connect a service",
        "nyx__wait_for_connection" => "Wait for a connection",
        "nyx__discover_services" => "Discover services",
        "nyx__list_connected_services" => "List connected services",
        "nyx__diagnose_invocation" => "Diagnose a failed invocation",
        "nyx__ssh_list_services" => "List SSH services",
        "nyx__ssh_exec" => "Run an SSH command",
        "nyx__oracle_pools" => "List oracle pools",
        "nyx__oracle_ask" => "Ask an oracle",
        "nyx__oracle_attach" => "Import a ChatGPT conversation",
        "nyx__oracle_extract" => "Extract a web page with an oracle",
        "nyx__oracle_result" => "Get an oracle task result",
        "nyx__oracle_session" => "Read an oracle conversation",
        _ => return None,
    })
}

/// `list_items` / `list-items` / `listItems` -> `List items`; names that
/// already read as prose (`List repositories`) keep their wording.
pub(super) fn humanize_operation_name(name: &str) -> String {
    let mut words = String::with_capacity(name.len() + 4);
    let mut previous_lower = false;
    for c in name.trim().chars() {
        if c == '_' || c == '-' {
            words.push(' ');
            previous_lower = false;
        } else if c.is_ascii_uppercase() && previous_lower {
            words.push(' ');
            words.push(c.to_ascii_lowercase());
            previous_lower = false;
        } else {
            words.push(c);
            previous_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        }
    }
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "Call operation".to_string(),
    }
}

pub async fn load_public_tools(db: &mongodb::Database) -> AppResult<Vec<McpToolService>> {
    let services: Vec<DownstreamService> = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find(doc! {
            "is_active": true,
            "service_type": "http",
            "anonymous_endpoints": { "$elemMatch": { "enabled": true } },
        })
        .await?
        .try_collect()
        .await?;

    let mut public_services = Vec::new();
    for svc in services {
        if anonymous_endpoint_service::validate_anonymous_service_runtime_safety(&svc).is_err() {
            continue;
        }

        let endpoints: Vec<McpToolEndpoint> = svc
            .anonymous_endpoints
            .iter()
            .filter(|rule| rule.enabled)
            .map(|rule| McpToolEndpoint {
                attachment_input: None,
                async_operation: None,
                target_id: None,
                endpoint_id: rule.id.clone(),
                name: public_endpoint_tool_name(&rule.method, &rule.path_pattern),
                description: Some(format!(
                    "{} {} via public NyxID proxy",
                    rule.method, rule.path_pattern
                )),
                method: rule.method.clone(),
                path: rule.path_pattern.clone(),
                parameters: None,
                request_body_schema: Some(public_request_body_schema()),
                request_content_type: Some("application/json".to_string()),
                request_body_required: false,
                result_type: None,
                response_description: None,
                response: OperationResponseContract::default(),
            })
            .filter(available_without_chat)
            .collect();

        if endpoints.is_empty() {
            continue;
        }

        public_services.push(McpToolService {
            workspace_destinations_pending: false,
            recommended_skill_refs: None,
            skills_revision: None,
            service_id: svc.id.clone(),
            service_name: svc.name.clone(),
            service_slug: format!("public__{}", sanitize_tool_segment(&svc.slug)),
            description: svc.description.clone(),
            service_category: "public".to_string(),
            recommended_skills: Vec::new(),
            endpoints,
            durable_endpoint_metadata: HashMap::new(),
            source: McpToolSource::Platform {
                downstream_service_id: svc.id,
            },
            executable: true,
            is_generic_proxy: false,
            invalid_openapi_contract: false,
            proxy_operation_policy: None,
        });
    }

    Ok(public_services)
}

pub fn generate_public_tool_definitions(services: &[McpToolService]) -> Vec<McpToolDefinition> {
    services
        .iter()
        .flat_map(|service| {
            service.endpoints.iter().map(move |endpoint| {
                let description = endpoint
                    .description
                    .clone()
                    .unwrap_or_else(|| format!("{} {}", endpoint.method, endpoint.path));
                McpToolDefinition {
                    name: format!("{}__{}", service.service_slug, endpoint.name),
                    description: format!("[{}] {}", service.service_name, description),
                    input_schema: public_proxy_input_schema(endpoint),
                }
            })
        })
        .collect()
}

fn public_proxy_input_schema(endpoint: &McpToolEndpoint) -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "path": {
                "type": "string",
                "description": format!("Request path matching {}", endpoint.path)
            },
            "query": {
                "type": "object",
                "additionalProperties": { "type": "string" },
                "description": "Optional query string parameters"
            },
            "body": public_request_body_schema()
        },
        "required": []
    })
}

fn public_request_body_schema() -> serde_json::Value {
    serde_json::json!({
        "description": "Optional JSON request body for public proxy execution"
    })
}

fn public_endpoint_tool_name(method: &str, path_pattern: &str) -> String {
    let path = path_pattern
        .trim_matches('/')
        .strip_suffix("/**")
        .unwrap_or_else(|| path_pattern.trim_matches('/'));
    let path = if path.is_empty() { "root" } else { path };
    format!(
        "{}_{}",
        method.to_ascii_lowercase(),
        sanitize_tool_segment(path)
    )
}

fn sanitize_tool_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut last_was_underscore = false;
    for ch in value.chars() {
        let valid = ch.is_ascii_alphanumeric();
        if valid {
            out.push(ch.to_ascii_lowercase());
            last_was_underscore = false;
        } else if !last_was_underscore {
            out.push('_');
            last_was_underscore = true;
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "root".to_string()
    } else {
        trimmed
    }
}

/// Build a JSON Schema `inputSchema` from endpoint parameters and body schema.
/// Ported from the TypeScript `buildInputSchema()` in `mcp-proxy/src/tools.ts`.
pub(crate) fn build_input_schema(endpoint: &McpToolEndpoint) -> serde_json::Value {
    published::schema(endpoint, generic_input_schema)
}

fn generic_input_schema(endpoint: &McpToolEndpoint) -> serde_json::Value {
    let mut properties = serde_json::Map::new();
    let mut required: Vec<serde_json::Value> = Vec::new();

    // -- Path / query / header / cookie parameters --
    if let Some(params_value) = &endpoint.parameters
        && let Some(params) = params_value.as_array()
    {
        for param in params {
            let name = match supported_parameter_name_for_mcp(param) {
                Some(n) if !n.is_empty() => n,
                _ => continue,
            };

            let mut schema = serde_json::Map::new();

            if let Some(param_schema) = param.get("schema") {
                let typ = param_schema
                    .get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("string");
                schema.insert("type".into(), serde_json::Value::String(typ.into()));
                if typ == "array"
                    && let Some(items) = param_schema.get("items")
                {
                    schema.insert("items".into(), items.clone());
                }

                if let Some(desc) = param_schema.get("description").and_then(|v| v.as_str()) {
                    schema.insert("description".into(), serde_json::Value::String(desc.into()));
                }
                if let Some(fmt) = param_schema.get("format").and_then(|v| v.as_str()) {
                    schema.insert("format".into(), serde_json::Value::String(fmt.into()));
                }
                if let Some(enums) = param_schema.get("enum") {
                    schema.insert("enum".into(), enums.clone());
                }
                if let Some(default) = param_schema.get("default") {
                    schema.insert("default".into(), default.clone());
                }
            }

            // Param-level description overrides schema-level
            if let Some(desc) = param.get("description").and_then(|v| v.as_str()) {
                schema.insert("description".into(), serde_json::Value::String(desc.into()));
            }

            properties.insert(name.to_string(), serde_json::Value::Object(schema));

            if param
                .get("required")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                required.push(serde_json::Value::String(name.to_string()));
            }
        }
    }

    // -- Request body schema --
    let body_mode = request_body_mode(endpoint);
    if let Some(body_schema) = &endpoint.request_body_schema {
        if json_body_is_flattened(endpoint, body_mode, body_schema) {
            // Merge object properties directly into the tool's inputSchema
            if let Some(props) = body_schema.get("properties").and_then(|v| v.as_object()) {
                for (key, value) in props {
                    properties.insert(key.clone(), value.clone());
                }
            }
            if let Some(req_arr) = body_schema.get("required").and_then(|v| v.as_array()) {
                for r in req_arr {
                    if let Some(s) = r.as_str() {
                        push_required(&mut required, s);
                    }
                }
            }
        } else {
            // Non-object body: wrap as a single `body` property
            let body_field_name = request_body_field_name(endpoint);
            let body_prop = build_body_property(endpoint, body_schema, body_mode);
            properties.insert(body_field_name.clone(), body_prop);
            if request_body_is_required(endpoint) {
                push_required(&mut required, &body_field_name);
            }
        }
    } else if endpoint.request_content_type.is_some() {
        let body_field_name = request_body_field_name(endpoint);
        properties.insert(
            body_field_name.clone(),
            build_default_body_property(endpoint, body_mode),
        );
        if request_body_is_required(endpoint) {
            push_required(&mut required, &body_field_name);
        }
    }

    let mut schema = serde_json::json!({
        "type": "object",
        "properties": serde_json::Value::Object(properties),
    });

    if !required.is_empty() {
        schema
            .as_object_mut()
            .unwrap()
            .insert("required".into(), serde_json::Value::Array(required));
    }

    schema
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RequestBodyMode {
    Json,
    Raw,
    Binary,
    Multipart,
}

pub(super) fn request_body_mode(endpoint: &McpToolEndpoint) -> RequestBodyMode {
    request_body_mode_for(
        endpoint.request_content_type.as_deref(),
        endpoint.request_body_schema.as_ref(),
    )
}

fn request_body_mode_for(
    content_type: Option<&str>,
    body_schema: Option<&serde_json::Value>,
) -> RequestBodyMode {
    let Some(content_type) = content_type else {
        return if schema_is_binary(body_schema) {
            RequestBodyMode::Binary
        } else {
            RequestBodyMode::Json
        };
    };

    let normalized = normalize_content_type(content_type);
    if normalized.starts_with("multipart/") {
        RequestBodyMode::Multipart
    } else if is_binary_content_type(content_type) || schema_is_binary(body_schema) {
        RequestBodyMode::Binary
    } else if normalized.is_empty() || normalized == "*/*" || is_json_content_type(content_type) {
        RequestBodyMode::Json
    } else {
        RequestBodyMode::Raw
    }
}

fn build_body_property(
    endpoint: &McpToolEndpoint,
    body_schema: &serde_json::Value,
    body_mode: RequestBodyMode,
) -> serde_json::Value {
    match body_mode {
        RequestBodyMode::Json => {
            let mut body_prop = body_schema.clone();
            if let Some(obj) = body_prop.as_object_mut() {
                obj.insert(
                    "description".into(),
                    serde_json::Value::String("Request body".into()),
                );
            }
            body_prop
        }
        RequestBodyMode::Binary => {
            let body_prop = serde_json::json!({
                "type": "string",
                "description": format!(
                    "Base64-encoded binary content for {} request body",
                    request_content_type_or_default(endpoint)
                ),
                "contentEncoding": "base64",
                "contentMediaType": request_content_type_or_default(endpoint),
            });
            body_prop
        }
        RequestBodyMode::Raw => {
            let body_prop = serde_json::json!({
                "type": "string",
                "description": format!(
                    "Raw request body for {}",
                    request_content_type_or_default(endpoint)
                ),
                "contentMediaType": request_content_type_or_default(endpoint),
            });
            body_prop
        }
        RequestBodyMode::Multipart => {
            let body_prop = serde_json::json!({
                "type": "string",
                "description": format!(
                    "multipart/form-data request body for {}. Multipart bodies are not yet supported by the NyxID MCP proxy.",
                    request_content_type_or_default(endpoint)
                ),
                "contentMediaType": request_content_type_or_default(endpoint),
            });
            body_prop
        }
    }
}

fn build_default_body_property(
    endpoint: &McpToolEndpoint,
    body_mode: RequestBodyMode,
) -> serde_json::Value {
    match body_mode {
        RequestBodyMode::Json => serde_json::json!({
            "description": format!(
                "Request body for {}",
                request_content_type_or_default(endpoint)
            ),
        }),
        RequestBodyMode::Binary | RequestBodyMode::Raw | RequestBodyMode::Multipart => {
            build_body_property(endpoint, &serde_json::Value::Null, body_mode)
        }
    }
}

fn push_required(required: &mut Vec<serde_json::Value>, name: &str) {
    let required_value = serde_json::Value::String(name.to_string());
    if !required.contains(&required_value) {
        required.push(required_value);
    }
}

const REQUEST_BODY_FIELD_CANDIDATES: &[&str] = &["body", "request_body", "requestBody", "payload"];

pub(crate) const BLOCKED_MCP_HEADER_PARAMETER_NAMES: &[&str] = &[
    "host",
    "authorization",
    "cookie",
    "set-cookie",
    "transfer-encoding",
    "content-length",
    "connection",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-real-ip",
    "content-type",
    "accept",
];

fn normalize_header_name(name: &str) -> String {
    name.trim().to_ascii_lowercase()
}

fn is_blocked_mcp_header_parameter(name: &str) -> bool {
    let normalized = normalize_header_name(name);
    normalized.starts_with("x-nyxid-")
        || BLOCKED_MCP_HEADER_PARAMETER_NAMES.contains(&normalized.as_str())
}

fn request_argument_parameter_name(param: &serde_json::Value) -> Option<&str> {
    let name = param.get("name").and_then(|v| v.as_str())?;
    if name.is_empty() {
        return None;
    }

    match param.get("in").and_then(|v| v.as_str()) {
        Some("path" | "query" | "header" | "cookie") => Some(name),
        _ => None,
    }
}

fn request_argument_name_conflicts(param: &serde_json::Value, candidate: &str) -> bool {
    let Some(name) = request_argument_parameter_name(param) else {
        return false;
    };

    match param.get("in").and_then(|v| v.as_str()) {
        Some("header") => normalize_header_name(name) == normalize_header_name(candidate),
        _ => name == candidate,
    }
}

fn supported_parameter_name_for_mcp(param: &serde_json::Value) -> Option<&str> {
    let name = request_argument_parameter_name(param)?;

    match param.get("in").and_then(|v| v.as_str()) {
        Some("header") if is_blocked_mcp_header_parameter(name) => None,
        _ => Some(name),
    }
}

pub(super) fn request_body_field_name(endpoint: &McpToolEndpoint) -> String {
    for candidate in REQUEST_BODY_FIELD_CANDIDATES {
        let has_collision = endpoint
            .parameters
            .as_ref()
            .and_then(|params| params.as_array())
            .into_iter()
            .flatten()
            .any(|param| request_argument_name_conflicts(param, candidate));

        if !has_collision {
            return (*candidate).to_string();
        }
    }

    let mut suffix = 2;
    loop {
        let candidate = format!("body_{suffix}");
        let has_collision = endpoint
            .parameters
            .as_ref()
            .and_then(|params| params.as_array())
            .into_iter()
            .flatten()
            .any(|param| request_argument_name_conflicts(param, &candidate));

        if !has_collision {
            return candidate;
        }
        suffix += 1;
    }
}

fn endpoint_has_request_body(endpoint: &McpToolEndpoint) -> bool {
    endpoint.request_body_schema.is_some() || endpoint.request_content_type.is_some()
}

fn request_body_is_required(endpoint: &McpToolEndpoint) -> bool {
    endpoint.request_body_required && endpoint_has_request_body(endpoint)
}

fn request_content_type_or_default(endpoint: &McpToolEndpoint) -> &str {
    endpoint
        .request_content_type
        .as_deref()
        .filter(|content_type| has_concrete_content_type(content_type))
        .unwrap_or_else(|| default_content_type_for_mode(request_body_mode(endpoint)))
}

fn default_content_type_for_mode(mode: RequestBodyMode) -> &'static str {
    match mode {
        RequestBodyMode::Json => "application/json",
        RequestBodyMode::Raw => "text/plain",
        RequestBodyMode::Binary => "application/octet-stream",
        RequestBodyMode::Multipart => "multipart/form-data",
    }
}

fn has_concrete_content_type(content_type: &str) -> bool {
    let normalized = normalize_content_type(content_type);
    !normalized.is_empty() && normalized != "*/*"
}

fn request_content_type_header_value(endpoint: &McpToolEndpoint, has_body: bool) -> Option<&str> {
    if has_body {
        Some(request_content_type_or_default(endpoint))
    } else {
        None
    }
}

fn build_downstream_request_headers(
    endpoint: &McpToolEndpoint,
    has_body: bool,
) -> AppResult<reqwest::header::HeaderMap> {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some(content_type) = request_content_type_header_value(endpoint, has_body) {
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            content_type.parse().map_err(|e| {
                AppError::Internal(format!(
                    "Invalid request content type configured for endpoint {}: {e}",
                    endpoint.name
                ))
            })?,
        );
    }

    Ok(headers)
}

// ---------------------------------------------------------------------------
// Tool resolution
// ---------------------------------------------------------------------------

/// Parse a tool name (`{slug}__{endpoint_name}`) and find the matching
/// service + endpoint from the loaded services.
pub fn resolve_tool_call<'a>(
    name: &str,
    services: &'a [McpToolService],
) -> Option<(&'a McpToolService, &'a McpToolEndpoint)> {
    let separator = name.find("__")?;
    let service_slug = &name[..separator];
    let endpoint_name = &name[separator + 2..];

    let service = services.iter().find(|s| s.service_slug == service_slug)?;
    let endpoint = service.endpoints.iter().find(|e| e.name == endpoint_name)?;

    Some((service, endpoint))
}

pub fn inactive_workspace_tool(name: &str, services: &[McpToolService]) -> bool {
    let Some((slug, operation)) = name.split_once("__") else {
        return false;
    };
    services
        .iter()
        .any(|service| service.service_slug == slug && service.workspace_destinations_pending)
        && ["google-docs", "google-sheets", "google-slides"]
            .into_iter()
            .any(|key| {
                super::catalog_spec_registry::spec_for_key(key).is_some_and(|spec| {
                    super::openapi_parser::parse_openapi_spec_value(&spec).is_ok_and(|endpoints| {
                        endpoints.iter().any(|endpoint| endpoint.name == operation)
                    })
                })
            })
}

// ---------------------------------------------------------------------------
// Proxy argument building (ported from TypeScript buildProxyArgs)
// ---------------------------------------------------------------------------

type ProxyArgs = (
    reqwest::Method,
    String,
    Option<String>,
    Vec<(String, String)>,
    Option<bytes::Bytes>,
);

fn append_query_parameter(
    query: &mut Vec<String>,
    name: &str,
    parameter: &serde_json::Value,
    value: &serde_json::Value,
) -> AppResult<()> {
    use serde_json::Value;
    let key = urlencoding::encode(name);
    let encode = |item: &Value| match item {
        Value::String(s) => urlencoding::encode(s).into_owned(),
        other => urlencoding::encode(&other.to_string()).into_owned(),
    };
    let schema_type = parameter["schema"]["type"].as_str();
    if schema_type != Some("array") {
        if schema_type == Some("boolean")
            && !(value.is_boolean() || matches!(value.as_str(), Some("true" | "false")))
        {
            return Err(AppError::BadRequest(format!(
                "Invalid query parameter `{name}`: expected true or false"
            )));
        }
        if schema_type == Some("string") && (value.is_object() || value.is_array()) {
            return Err(AppError::BadRequest(format!(
                "Invalid query parameter `{name}`: expected a string"
            )));
        }
        query.push(format!("{key}={}", encode(value)));
        return Ok(());
    }

    // Older clients can still pass the single range advertised by the original overlay.
    let items = value
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(std::slice::from_ref(value));
    let item_type = parameter["schema"]["items"]["type"].as_str();
    for item in items {
        let valid = match item_type {
            Some("string") => item.is_string(),
            Some("boolean") => item.is_boolean(),
            Some("integer") => item.is_i64() || item.is_u64(),
            Some("number") => item.is_number(),
            _ => item.is_string() || item.is_boolean() || item.is_number(),
        };
        if !valid {
            return Err(AppError::BadRequest(format!(
                "Invalid query parameter `{name}`: expected {} items",
                item_type.unwrap_or("scalar")
            )));
        }
    }
    let style = parameter["style"].as_str().unwrap_or("form");
    let explode = parameter["explode"].as_bool().unwrap_or(style == "form");
    let delimiter = match (style, explode) {
        ("form", true) => {
            query.extend(items.iter().map(|item| format!("{key}={}", encode(item))));
            return Ok(());
        }
        ("form", false) => ",",
        ("spaceDelimited", false) => "%20",
        ("pipeDelimited", false) => "%7C",
        _ => {
            return Err(AppError::BadRequest(format!(
                "Unsupported array style for query parameter `{name}`"
            )));
        }
    };
    query.push(format!(
        "{key}={}",
        items.iter().map(encode).collect::<Vec<_>>().join(delimiter)
    ));
    Ok(())
}

/// Build the HTTP method, path, query string, and body for a proxy request
/// from the endpoint definition and the MCP tool call arguments.
pub fn build_proxy_args(
    endpoint: &McpToolEndpoint,
    args: &serde_json::Value,
) -> AppResult<ProxyArgs> {
    let mut path = endpoint.path.trim_start_matches('/').to_string();
    let mut query_params = Vec::new();
    let mut header_params: Vec<(String, String)> = Vec::new();
    let mut cookie_params: Vec<(String, String)> = Vec::new();
    let mut body_fields: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();

    // Classify parameters
    let mut path_params = HashMap::new();
    let mut query_parameters = HashMap::new();
    let mut header_param_names = HashSet::new();
    let mut header_param_lookup: HashMap<String, String> = HashMap::new();
    let mut cookie_param_names = HashSet::new();
    let mut blocked_header_param_names = HashSet::new();
    let mut required_path_params = HashSet::new();
    let mut required_query_params = HashSet::new();
    let mut required_header_params = HashSet::new();
    let mut required_cookie_params = HashSet::new();
    let mut provided_path_params = HashSet::new();
    let mut provided_query_params = HashSet::new();
    let mut provided_header_params = HashSet::new();
    let mut provided_cookie_params = HashSet::new();

    if let Some(params_value) = &endpoint.parameters
        && let Some(params) = params_value.as_array()
    {
        for param in params {
            if let Some(projected) = openapi_parser::mcp_enum_projection(param)? {
                if param["schema"]["enum"].as_array() != Some(projected) {
                    return Err(AppError::BadRequest(
                        "Malformed persisted x-nyxid-mcp-enum projection".into(),
                    ));
                }
                let name = param["name"].as_str().expect("validated projection name");
                if let Some(value) = args.get(name)
                    && !projected.contains(value)
                {
                    return Err(AppError::BadRequest(format!(
                        "Argument `{name}` is not supported by this MCP tool. Use a value from this tool's declared enum; use the REST/CLI proxy for other HTTP variants."
                    )));
                }
            }

            let name = param.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let is_required = param
                .get("required")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            match param.get("in").and_then(|v| v.as_str()).unwrap_or("") {
                "path" => {
                    path_params.insert(name.to_string(), param);
                    if is_required {
                        required_path_params.insert(name.to_string());
                    }
                }
                "query" => {
                    query_parameters.insert(name, param);
                    if is_required {
                        required_query_params.insert(name.to_string());
                    }
                }
                "header" => {
                    if is_blocked_mcp_header_parameter(name) {
                        blocked_header_param_names.insert(normalize_header_name(name));
                    } else {
                        reqwest::header::HeaderName::from_bytes(name.as_bytes()).map_err(|e| {
                            AppError::Internal(format!(
                                "Invalid header parameter configured for endpoint {}: {} ({e})",
                                endpoint.name, name
                            ))
                        })?;
                        header_param_names.insert(name.to_string());
                        header_param_lookup.insert(normalize_header_name(name), name.to_string());
                        if is_required {
                            required_header_params.insert(name.to_string());
                        }
                    }
                }
                "cookie" => {
                    cookie_param_names.insert(name.to_string());
                    if is_required {
                        required_cookie_params.insert(name.to_string());
                    }
                }
                _ => {}
            }
        }
    }

    if let Some(args_obj) = args.as_object() {
        for (key, value) in args_obj {
            let str_value = || match value {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let normalized_header_key = normalize_header_name(key);

            if let Some(parameter) = path_params.get(key.as_str()) {
                let encoded = super::operation_path::encode_parameter(parameter, &str_value())?;
                path = path.replace(&format!("{{{key}}}"), &encoded);
                provided_path_params.insert(key.clone());
            } else if let Some(parameter) = query_parameters.get(key.as_str()) {
                let before = query_params.len();
                append_query_parameter(&mut query_params, key, parameter, value)?;
                if before != query_params.len() {
                    provided_query_params.insert(key.clone());
                }
            } else if header_param_names.contains(key.as_str()) {
                header_params.push((key.clone(), str_value()));
                provided_header_params.insert(key.clone());
            } else if let Some(header_name) = header_param_lookup.get(&normalized_header_key) {
                header_params.push((header_name.clone(), str_value()));
                provided_header_params.insert(header_name.clone());
            } else if cookie_param_names.contains(key.as_str()) {
                cookie_params.push((key.clone(), str_value()));
                provided_cookie_params.insert(key.clone());
            } else if blocked_header_param_names.contains(&normalized_header_key) {
                return Err(AppError::BadRequest(format!(
                    "Header parameter `{key}` is reserved and cannot be set through the NyxID MCP proxy"
                )));
            } else {
                body_fields.insert(key.clone(), value.clone());
            }
        }
    }

    let query = (!query_params.is_empty()).then(|| query_params.join("&"));

    if let Some(error) = missing_required_parameter_error(
        endpoint,
        &required_path_params,
        &provided_path_params,
        "path",
    )
    .or_else(|| {
        missing_required_parameter_error(
            endpoint,
            &required_query_params,
            &provided_query_params,
            "query",
        )
    })
    .or_else(|| {
        missing_required_parameter_error(
            endpoint,
            &required_header_params,
            &provided_header_params,
            "header",
        )
    })
    .or_else(|| {
        missing_required_parameter_error(
            endpoint,
            &required_cookie_params,
            &provided_cookie_params,
            "cookie",
        )
    }) {
        return Err(error);
    }

    if let Some(error) = unresolved_path_parameter_error(endpoint, &path) {
        return Err(error);
    }

    let method = parse_proxy_method(&endpoint.method).map_err(|_| {
        AppError::BadRequest(format!(
            "Unsupported HTTP method for MCP endpoint '{}': {}",
            endpoint.name, endpoint.method
        ))
    })?;

    let parameter_headers = build_parameter_headers(endpoint, header_params, cookie_params)?;
    let body = build_request_body(endpoint, body_fields)?;

    Ok((method, path, query, parameter_headers, body))
}

/// Server-selected receipt; never parsed from tool arguments.
struct AutomaticReceipt {
    choice: super::assistant_acknowledgement_service::AutoAllowed,
    tool: String,
    arguments: serde_json::Value,
    summary: String,
}
impl AutomaticReceipt {
    async fn record(
        &self,
        db: &mongodb::Database,
        chat: &super::assistant_acknowledgement_service::ChatAuthority,
    ) {
        super::assistant_acknowledgement_service::record_auto_allowed(
            db,
            chat,
            &self.tool,
            &self.arguments,
            &self.choice,
            &self.summary,
        )
        .await;
    }
}

type ServiceApprovalWait = Box<
    dyn FnOnce(
            Option<super::supervisor_write::Effect>,
            String,
        ) -> futures::future::BoxFuture<
            'static,
            Result<Option<super::supervisor_write::Permit>, String>,
        > + Send
        + Sync,
>;

pub(crate) mod github;
mod published;
mod workspace;
pub(crate) use published::available_without_chat;
pub use published::prepare_chat_proxy_tool_call;

pub struct PreparedProxyCall {
    /// Create the connected approval only after this exact action passes assistant admission.
    service_approval: Option<ServiceApprovalWait>,
    pub(crate) channel_guest_approval:
        Option<Box<super::channel_guest_access::guest_tools::SheetsApproval>>,
    operation: published::Prepared,
    resource_source: Option<crate::models::assistant_resource::ResourceSource>,
    automatic_receipt: Option<AutomaticReceipt>,
    async_submission: Option<String>,
    async_continuation: Option<super::assistant_service_execution::AsyncContinuation>,
    acknowledgement_id: Option<String>,
    endpoint_target: Option<Option<String>>,
    method: reqwest::Method,
    path: String,
    /// Pre-policy literal path for generic proxy calls whose outbound `path`
    /// was percent-encoded by `authorize_proxy_operation_fields`.
    literal_path: Option<String>,
    query: Option<String>,
    parameter_headers: Vec<(String, String)>,
    server_owned_headers: Vec<(String, String)>,
    body: Option<bytes::Bytes>,
    /// The content type the body is sent with.
    body_content_type: Option<String>,
    is_generic_proxy_endpoint: bool,
    approval_metadata: McpDurableEndpointMetadata,
}

impl PreparedProxyCall {
    pub(crate) fn defer_service_approval(
        &mut self,
        wait: impl FnOnce(
            Option<super::supervisor_write::Effect>,
            String,
        ) -> futures::future::BoxFuture<
            'static,
            Result<Option<super::supervisor_write::Permit>, String>,
        > + Send
        + Sync
        + 'static,
    ) {
        self.service_approval = Some(Box::new(wait));
    }

    pub(crate) async fn admit_execution_permission(
        &self,
        state: &crate::AppState,
        auth: &crate::mw::auth::AuthUser,
        service: &McpToolService,
        endpoint: &McpToolEndpoint,
    ) -> AppResult<()> {
        if auth.execution_permission.is_none()
            || self.operation.managed_base.is_some()
            || self.operation.image_publication.is_some()
        {
            return Ok(());
        }
        // Only retain calls whose exact prepared bytes can use the ordinary
        // HTTP replay seam. Managed materialization keeps its legacy decisions.
        let mut retained_headers = axum::http::HeaderMap::new();
        for (name, value) in &self.parameter_headers {
            if let (Ok(name), Ok(value)) = (
                axum::http::HeaderName::from_bytes(name.as_bytes()),
                axum::http::HeaderValue::from_str(value),
            ) {
                retained_headers.insert(name, value);
            }
        }
        if endpoint.async_operation.is_none()
            && self.async_submission.is_none()
            && self.async_continuation.is_none()
            && self.acknowledgement_id.is_none()
            && self.operation.lark_message.is_none()
            && self.operation.attachment_binding.is_none()
            && self.resource_source.is_none()
            && self.server_owned_headers.is_empty()
            && proxy_service::collect_forward_headers_with_defaults(&retained_headers, &[])
                == self.parameter_headers
        {
            auth.execution_permission
                .as_ref()
                .expect("participating")
                .enable_authoring();
        } else {
            // A later HTTP admission must not override this adapter's inability
            // to replay the effect. Already retained watch adapters own their
            // continuation; a claimed resume never authors another proposal.
            auth.execution_permission
                .as_ref()
                .expect("participating")
                .retain_adapter(
                    crate::models::execution_proposal::PreparedAdapter::Unsupported,
                    &axum::http::HeaderMap::new(),
                );
            tracing::info!(
                reason = "mcp_effect_not_retainable",
                "Execution proposal uses legacy prompts"
            );
        }
        let McpToolSource::UserManaged {
            user_service_id,
            effective_owner_id,
            ..
        } = &service.source
        else {
            return Ok(());
        };
        let mut resolved = proxy_service::read_proxy_authority_snapshot_with_access(
            &state.db,
            &state.encryption_keys,
            &auth.user_id.to_string(),
            user_service_id,
            None,
            auth.org_agent_access.as_deref(),
        )
        .await?
        .ok_or_else(|| AppError::NotFound("Service unavailable".into()))?;
        self.resolve_destination(&mut resolved.target)?;
        let mut headers = axum::http::HeaderMap::new();
        for (name, value) in &self.parameter_headers {
            headers.insert(
                axum::http::HeaderName::from_bytes(name.as_bytes())
                    .map_err(|_| AppError::BadRequest("Invalid header".into()))?,
                axum::http::HeaderValue::from_str(value)
                    .map_err(|_| AppError::BadRequest("Invalid header".into()))?,
            );
        }
        if let Some(content_type) = &self.body_content_type {
            headers.insert(
                axum::http::header::CONTENT_TYPE,
                axum::http::HeaderValue::from_str(content_type)
                    .map_err(|_| AppError::BadRequest("Invalid content type".into()))?,
            );
        }
        let mut operation = super::assistant_service_execution::http_operation(
            &resolved.target,
            self.method.as_str(),
            &self.path,
            self.query.as_deref(),
            self.body.as_deref().unwrap_or_default(),
        );
        super::assistant_service_execution::bind_headers(&mut operation, &self.parameter_headers);
        operation["endpoint_id"] = serde_json::json!(endpoint.endpoint_id);
        operation["endpoint_contract"] = serde_json::json!(endpoint_contract_digest(endpoint));
        super::execution_permission_dispatch::admit_http(
            state,
            auth,
            Some(user_service_id),
            Some(effective_owner_id),
            &mut resolved.target,
            self.method.as_str(),
            &self.path,
            self.literal_path.as_deref(),
            self.query.as_deref(),
            self.body.as_deref().unwrap_or_default(),
            &headers,
            Some(&endpoint.endpoint_id),
            &self.operation_descriptor(),
            resolved.is_auto_connected,
            Some(&operation),
        )
        .await
    }
    pub(crate) fn bind_resource(
        &mut self,
        source: crate::models::assistant_resource::ResourceSource,
    ) {
        self.resource_source = Some(source);
    }

    pub(crate) fn with_automatic_receipt(
        mut self,
        choice: Option<super::assistant_acknowledgement_service::AutoAllowed>,
        tool: &str,
        arguments: &serde_json::Value,
        summary: &str,
    ) -> Self {
        self.automatic_receipt = choice.map(|choice| AutomaticReceipt {
            choice,
            tool: tool.into(),
            arguments: arguments.clone(),
            summary: summary.into(),
        });
        self
    }
    pub(crate) fn with_async_submission(
        mut self,
        watch: Option<&crate::models::async_service_operation::AsyncServiceOperation>,
    ) -> Self {
        self.async_submission = watch.map(|w| w.id.clone());
        self
    }
    pub(crate) fn with_async_continuation(
        mut self,
        authority: super::assistant_service_execution::AsyncContinuation,
    ) -> Self {
        self.async_continuation = Some(authority);
        self
    }
    pub(crate) fn with_acknowledgement(mut self, id: Option<&str>) -> Self {
        self.acknowledgement_id = id.map(str::to_owned);
        self
    }

    fn destination_canonical_path(&self) -> AppResult<super::proxy_authorization::CanonicalPath> {
        let canonical =
            crate::services::proxy_authorization::CanonicalPath::from_mcp_built(&self.path)?;
        if let Some(literal) = self.literal_path.as_deref()
            && crate::services::proxy_authorization::CanonicalPath::from_mcp_literal(literal)?
                != canonical
        {
            return Err(AppError::BadRequest("Invalid proxy path".to_string()));
        }
        Ok(canonical)
    }

    pub(crate) fn resolve_destination(
        &self,
        target: &mut proxy_service::ProxyTarget,
    ) -> AppResult<()> {
        if target.service.proxy_operation_policy.is_none()
            && target.service.destination_targets.is_empty()
            && self.endpoint_target.as_ref().is_none_or(Option::is_none)
        {
            return Ok(());
        }
        let canonical = self.destination_canonical_path()?;
        crate::services::destination_routing::resolve_target(
            target,
            self.method.as_str(),
            &canonical,
            self.endpoint_target.as_ref().map(|id| id.as_deref()),
        )?;
        Ok(())
    }

    fn validate_destination(&self, target: &proxy_service::ProxyTarget) -> AppResult<()> {
        if target.service.destination_targets.is_empty() && target.target_id.is_none() {
            return Ok(());
        }
        let canonical = self.destination_canonical_path()?;
        let (_, id) = crate::services::destination_routing::select_target(
            &target.service,
            self.method.as_str(),
            &canonical,
        )?;
        if id != target.target_id
            || self
                .endpoint_target
                .as_ref()
                .is_some_and(|expected| expected != &id)
            || id.as_ref().is_some_and(|id| {
                target.service.destination_targets.get(id) != Some(&target.base_url)
            })
        {
            return Err(AppError::ValidationError(
                "Resolved operation destination changed before dispatch".into(),
            ));
        }
        Ok(())
    }

    /// Platform chat consent must bind the materialized bytes too: an attachment
    /// id alone does not describe the request that leaves this process.
    pub(crate) fn attachment_confirmation_arguments(
        &self,
        endpoint: &McpToolEndpoint,
        args: &serde_json::Value,
    ) -> Option<serde_json::Value> {
        if let Some(publication) = &self.operation.image_publication {
            return Some(publication.binding());
        }
        let binding = self.operation.attachment_binding.as_ref()?;
        use sha2::Digest;
        let body_sha256 = hex::encode(sha2::Sha256::digest(
            self.body.as_deref().unwrap_or_default(),
        ));
        let mut arguments = serde_json::json!({
            "endpoint_contract": endpoint_contract_digest(endpoint),
            "method": self.method.as_str(), "path": self.path, "query": self.query,
            "body_sha256": body_sha256,
            "content_type": self.body_content_type,
            "acknowledgement_id": args.get("acknowledgement_id"),
        });
        if binding.is_raw() {
            arguments["attachment"] = serde_json::json!(binding.display());
            arguments["parameters"] = serde_json::json!(args.as_object().map(|args| {
                args.iter()
                    .filter(|(name, _)| name.as_str() != "acknowledgement_id")
                    .collect::<std::collections::BTreeMap<_, _>>()
            }));
            arguments["headers"] = serde_json::json!(self.parameter_headers);
        }
        Some(arguments)
    }

    pub(crate) fn attachment_policy_floor(&self) -> bool {
        self.operation
            .image_publication
            .as_ref()
            .is_some_and(|p| p.upload())
            || self
                .operation
                .attachment_binding
                .as_ref()
                .is_some_and(super::lark_attachment_tool::Binding::is_raw)
    }

    // A service approval can take precedence over the access-mode receipt.
    // Keep the selected environments in either case, including on platform calls.
    pub(crate) fn service_approval_summary(
        &self,
        service: &McpToolService,
        endpoint: &McpToolEndpoint,
        operation: &operation_descriptor::OperationDescriptor,
    ) -> String {
        if (endpoint.name == "review_pending_deployments" || self.operation.git_ref.is_some())
            && let Some(review) = self.confirmation_summary(endpoint, &serde_json::Value::Null)
        {
            return format!("{review} on {}", service.service_slug);
        }
        format!(
            "{} on {}",
            operation.operation_summary(),
            service.service_name
        )
    }

    pub(crate) fn confirmation_summary(
        &self,
        endpoint: &McpToolEndpoint,
        args: &serde_json::Value,
    ) -> Option<String> {
        if let Some(update) = &self.operation.git_ref {
            return Some(update.summary());
        }
        if endpoint.name == "review_pending_deployments"
            && let Some(summary) = github::review_summary(
                self.method.as_str(),
                &self.path,
                self.body.as_deref()?,
                self.operation.review_environments.as_deref(),
            )
        {
            return Some(summary);
        }
        if let Some(publication) = &self.operation.image_publication {
            return Some(publication.summary());
        }
        let display = self.operation.attachment_binding.as_ref()?.display()?;
        let parameters = args
            .as_object()
            .filter(|args| !args.is_empty())
            .map(|args| {
                args.iter()
                    .filter(|(key, _)| {
                        key.as_str() != "acknowledgement_id" && key.as_str() != "attachment_id"
                    })
                    .collect::<std::collections::BTreeMap<_, _>>()
            });
        Some(format!(
            "Upload {} ({} bytes) with {}. Parameters: {}",
            display["name"],
            display["size"],
            endpoint.name,
            serde_json::to_string(
                &parameters
                    .map(|params| serde_json::json!(params))
                    .unwrap_or_else(|| display["parameters"].clone())
            )
            .unwrap_or_default()
            .chars()
            .take(1600)
            .collect::<String>()
        ))
    }

    pub fn operation_descriptor(&self) -> operation_descriptor::OperationDescriptor {
        let mut descriptor = operation_descriptor::build_mcp_descriptor(
            self.method.as_str(),
            &self.path,
            self.body.as_ref().map(|bytes| bytes.as_ref()),
        );
        operation_descriptor::apply_operation_effects(
            &mut descriptor,
            self.effects(),
            self.carries_method_override(),
        );
        descriptor
    }

    pub(crate) fn authorize_agent_operations(
        &self,
        scopes: &crate::models::agent_operation_scope::OperationScopes,
        service: &McpToolService,
        endpoint: &McpToolEndpoint,
    ) -> AppResult<()> {
        let (body, mime) = self.scope_input();
        self.authorize_operation_inputs(
            scopes,
            service,
            endpoint,
            super::agent_operation_scope_service::InputBody::Request(body, mime),
        )
        .map(|_| ())
    }

    pub(crate) fn scope_input(&self) -> (&[u8], Option<&str>) {
        if let Some(json) = self
            .operation
            .attachment_binding
            .as_ref()
            .and_then(|b| b.scope_json())
        {
            (json, Some("application/json"))
        } else {
            (
                self.body.as_deref().unwrap_or_default(),
                self.body_content_type.as_deref(),
            )
        }
    }

    fn authorize_operation_inputs(
        &self,
        scopes: &crate::models::agent_operation_scope::OperationScopes,
        service: &McpToolService,
        endpoint: &McpToolEndpoint,
        input: super::agent_operation_scope_service::InputBody<'_>,
    ) -> AppResult<bool> {
        use super::agent_operation_scope_service as operations;
        if operations::applicable(
            scopes,
            &service.service_id,
            operations::mcp_catalog_id(service),
        )
        .next()
        .is_none()
        {
            return Ok(false);
        }
        let path = self.operation_scope_path()?;
        let endpoint_id = (!self.is_generic_proxy_endpoint
            && producer_operation_generation(service, endpoint).is_some())
        .then_some(endpoint.endpoint_id.as_str());
        operations::authorize(
            scopes,
            &service.service_id,
            operations::mcp_catalog_id(service),
            endpoint_id,
            self.method.as_str(),
            &path,
            self.carries_override(true),
            false,
        )?;
        operations::evaluate_inputs(
            scopes,
            &service.service_id,
            operations::mcp_catalog_id(service),
            endpoint_id,
            self.method.as_str(),
            &path,
            self.query.as_deref(),
            input,
        )
    }

    pub(crate) fn action_facts(&self) -> super::assistant_acknowledgement_service::ActionFacts {
        use super::assistant_acknowledgement_service as acks;
        let effects = self.effects();
        // A method override leaves the actual effect unknown.
        let overridden = self.carries_method_override();
        acks::ActionFacts::of(acks::service_action_class(
            effects.reads && !overridden,
            effects.destructive || overridden,
        ))
    }

    pub(crate) fn effects(&self) -> OperationEffects {
        if let Some(publication) = &self.operation.image_publication {
            let reads = publication.read_only();
            return OperationEffects {
                reads,
                uses: !reads,
                destructive: false,
            };
        }
        let mut metadata = self.approval_metadata;
        if let Some(update) = &self.operation.git_ref {
            metadata.destructive |= update.ask_like_merge();
            metadata.changes_existing = Some(true);
        }
        let method_override = (metadata.append_only || metadata.generic_spec_key.is_some())
            && self.carries_method_override();
        let effects = request_effects(&self.method, metadata, self.query(), method_override);
        if let Some(key) = metadata.generic_spec_key
            && let Ok(path) = self.canonical_path()
            && super::catalog_spec_registry::compiled_effects(
                key,
                &self.method,
                &path,
                self.query(),
                method_override,
            )
            .is_some_and(|compiled| compiled.destructive)
        {
            return OperationEffects {
                reads: false,
                uses: false,
                destructive: true,
            };
        }
        effects
    }

    pub(crate) fn query(&self) -> Option<&str> {
        self.query.as_deref()
    }

    pub(crate) fn operation_scope_path(
        &self,
    ) -> AppResult<super::proxy_authorization::CanonicalPath> {
        if self.is_generic_proxy_endpoint {
            self.canonical_path()
        } else {
            super::proxy_authorization::CanonicalPath::from_typed_endpoint(&self.path)
        }
    }

    pub(crate) fn canonical_path(&self) -> AppResult<super::proxy_authorization::CanonicalPath> {
        if self.is_generic_proxy_endpoint {
            let literal = self.literal_path.as_deref().unwrap_or(&self.path);
            let canonical = super::proxy_authorization::CanonicalPath::from_mcp_literal(literal)?;
            if self.literal_path.is_some()
                && super::proxy_authorization::CanonicalPath::from_mcp_built(&self.path)?
                    != canonical
            {
                return Err(AppError::BadRequest("Invalid proxy path".to_string()));
            }
            Ok(canonical)
        } else {
            super::proxy_authorization::CanonicalPath::from_mcp_built(&self.path)
        }
    }

    pub(crate) async fn authorize_guest_data(
        &self,
        db: &mongodb::Database,
        turn: &crate::models::channel_guest_access::GuestTurn,
        service: &McpToolService,
        endpoint: &McpToolEndpoint,
    ) -> AppResult<()> {
        use super::channel_guest_access::{google_sheets, guest_tools, policy};
        let McpToolSource::UserManaged {
            user_service_id,
            catalog_service_id: Some(id),
            node_id: None,
            ..
        } = &service.source
        else {
            return Err(policy::denied());
        };
        if self.is_generic_proxy_endpoint
            || self.carries_method_override()
            || !self.parameter_headers.is_empty()
            || !self.server_owned_headers.is_empty()
            || !service
                .durable_endpoint_metadata
                .get(&endpoint.endpoint_id)
                .is_some_and(|metadata| metadata.catalog_contract)
        {
            return Err(policy::denied());
        }
        let catalog = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! {"_id": id, "is_active": true})
            .await?
            .ok_or_else(policy::denied)?;
        let operation = google_sheets::classify(
            &catalog.slug,
            user_service_id,
            &self.method,
            &self.canonical_path()?,
            self.query.as_deref(),
            self.body.as_deref().unwrap_or_default(),
            self.body_content_type.as_deref(),
        )
        .ok_or_else(policy::denied)?;
        if guest_tools::sheets_endpoint_action(endpoint) != Some(operation.action) {
            return Err(policy::denied());
        }
        guest_tools::authorize_sheets_operation(db, turn, &operation).await
    }

    /// The prepared path without the query.
    pub(crate) fn card_path(&self) -> &str {
        &self.path
    }

    /// The HTTP method this call is sent with.
    pub fn method(&self) -> &reqwest::Method {
        &self.method
    }

    /// Whether this call carries a method override: a header like
    /// `X-HTTP-Method-Override`, a `_method` (or Salesforce-style
    /// `_HttpMethod`) field in its query or body, or a `method` field naming
    /// a changing verb other than the one the call is sent with (Facebook
    /// Graph's `method=delete`), which a downstream framework may honour in
    /// place of the method the call is sent with. Keys are normalised as a
    /// superset of how PHP reads them (cut at a NUL or control byte, leading
    /// spaces dropped, `.`, `-` and spaces as `_`, `_method[]` as `_method`,
    /// any case); anything starting `_method` counts; `;` separates fields as
    /// `&` does. The body is read by the content type it is sent with: a JSON
    /// body by its top-level fields, one that does not parse counting (a
    /// server's parser may read it); a form body as a form (and JSON); text
    /// and binary bodies not at all. An empty body carries nothing.
    pub fn carries_method_override(&self) -> bool {
        self.carries_override(false)
    }

    fn carries_override(&self, exact: bool) -> bool {
        Self::request_carries_override(
            &self.method,
            self.parameter_headers.iter().map(|(name, _)| name.as_str()),
            self.query.as_deref(),
            self.body.as_deref(),
            self.body_content_type.as_deref().unwrap_or_default(),
            exact,
        )
    }

    fn request_carries_override<'a>(
        method: &reqwest::Method,
        mut header_names: impl Iterator<Item = &'a str>,
        query: Option<&str>,
        body: Option<&[u8]>,
        content_type: &str,
        exact: bool,
    ) -> bool {
        fn normalized(key: &str) -> String {
            key.split(|c: char| c.is_control() || c == '[')
                .next()
                .unwrap_or_default()
                .trim_start_matches(' ')
                .chars()
                .map(|c| match c {
                    '.' | ' ' | '-' => '_',
                    c => c.to_ascii_lowercase(),
                })
                .collect()
        }
        let sent = method.as_str();
        let override_field = |key: &str, value: Option<&str>| {
            let key = normalized(key);
            if key.starts_with("_method") || key == "_httpmethod" {
                return true;
            }
            let verb = value.unwrap_or_default().trim().to_ascii_uppercase();
            matches!(
                key.as_str(),
                "method" | "x_http_method_override" | "x_http_method" | "x_method_override"
            ) && (matches!(verb.as_str(), "POST" | "PUT" | "PATCH" | "DELETE" | "MERGE")
                || (exact
                    && matches!(
                        verb.as_str(),
                        "GET" | "HEAD" | "OPTIONS" | "CONNECT" | "TRACE"
                    )))
                && !verb.eq_ignore_ascii_case(sent)
        };
        let override_header = |name: &str| {
            let name = name.to_ascii_lowercase().replace('_', "-");
            name.contains("method-override") || name.contains("http-method") || name == "x-method"
        };
        let form = |bytes: &[u8]| {
            let text = String::from_utf8_lossy(bytes).replace(';', "&");
            url::form_urlencoded::parse(text.as_bytes())
                .any(|(key, value)| override_field(&key, Some(&value)))
        };
        let json_fields = |body: &[u8]| {
            let text = String::from_utf8_lossy(body);
            let json = text.trim_start_matches('\u{feff}').trim_start();
            serde_json::from_str::<serde_json::Value>(json).map(|value| {
                value.as_object().is_some_and(|fields| {
                    fields
                        .iter()
                        .any(|(key, value)| override_field(key, value.as_str()))
                })
            })
        };
        let sent_as_json = super::content_type::is_json_content_type(content_type);
        let sent_as_form = content_type
            .to_ascii_lowercase()
            .contains("application/x-www-form-urlencoded");
        header_names.any(override_header)
            || query.is_some_and(|query| form(query.as_bytes()))
            || body.is_some_and(|body| {
                // An empty body carries nothing.
                if body.iter().all(u8::is_ascii_whitespace) {
                    false
                } else if sent_as_json {
                    json_fields(body).unwrap_or(true)
                } else if sent_as_form {
                    form(body) || json_fields(body).unwrap_or(false)
                } else {
                    // Text and binary bodies: servers read `_method` only
                    // from forms (and JSON).
                    false
                }
            })
    }
}

pub(crate) fn http_carries_method_override(
    method: &str,
    headers: &axum::http::HeaderMap,
    query: Option<&str>,
    body: &[u8],
) -> bool {
    let Ok(method) = reqwest::Method::from_bytes(method.as_bytes()) else {
        return true;
    };
    PreparedProxyCall::request_carries_override(
        &method,
        headers.keys().map(|name| name.as_str()),
        query,
        Some(body),
        headers
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default(),
        true,
    )
}

/// Build and authorize the exact request before any approval, billing, node,
/// or downstream side effect. Execution consumes this value and never rebuilds
/// method/path/body from caller arguments.
pub fn prepare_proxy_tool_call(
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
    args: &serde_json::Value,
) -> AppResult<PreparedProxyCall> {
    published::require_ordinary(endpoint)?;
    prepare_proxy_tool_call_inner(service, endpoint, args)
}

fn prepare_proxy_tool_call_inner(
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
    args: &serde_json::Value,
) -> AppResult<PreparedProxyCall> {
    let is_generic_proxy_endpoint = is_generic_proxy_dispatch(service, endpoint);
    let mut wire_args;
    let mut job_log = None;
    let args = if github::job_log::enabled(endpoint) {
        wire_args = args.clone();
        job_log = Some(Box::new(github::job_log::Options::take(&mut wire_args)?));
        &wire_args
    } else {
        args
    };
    let (method, path, query, parameter_headers, body) = if is_generic_proxy_endpoint {
        build_generic_proxy_args(args)?
    } else {
        build_proxy_args(endpoint, args)?
    };
    if service.workspace_destinations_pending {
        let canonical = if is_generic_proxy_endpoint {
            crate::services::proxy_authorization::CanonicalPath::from_mcp_literal(&path)?
        } else {
            crate::services::proxy_authorization::CanonicalPath::from_mcp_built(&path)?
        };
        if super::destination_routing::workspace_editor_operation(method.as_str(), &canonical) {
            return Err(AppError::WorkspaceDestinationsNotActivated);
        }
    }
    let (path, literal_path) = if service.proxy_operation_policy.is_some() {
        let canonical_path = if is_generic_proxy_endpoint {
            crate::services::proxy_authorization::CanonicalPath::from_mcp_literal(&path)?
        } else {
            crate::services::proxy_authorization::CanonicalPath::from_mcp_built(&path)?
        };
        let forwarding_path =
            crate::services::proxy_authorization::authorize_proxy_operation_fields(
                &service.service_id,
                &service.service_slug,
                service.proxy_operation_policy.as_ref(),
                method.as_str(),
                &canonical_path,
            )?;
        if !is_generic_proxy_endpoint {
            let selected = crate::services::proxy_authorization::rule_from_endpoint(
                &endpoint.method,
                &endpoint.path,
                endpoint.parameters.as_ref(),
            )?;
            if crate::services::proxy_authorization::rule_forwarding_path(
                &selected,
                method.as_str(),
                &canonical_path,
            )
            .as_deref()
                != Some(forwarding_path.as_str())
            {
                return Err(AppError::NotFound(
                    "Service operation not found".to_string(),
                ));
            }
        }
        (forwarding_path, is_generic_proxy_endpoint.then_some(path))
    } else {
        (path, None)
    };

    let mut body = body;
    let mut operation = published::prepare(endpoint, &mut body)?;
    operation.job_log = job_log;
    if method == reqwest::Method::PATCH
        && endpoint.name == "update_ref"
        && endpoint.path == super::catalog_spec_registry::GITHUB_REFS
    {
        operation.git_ref = Some(Box::new(github::RefUpdate::parse(
            &path,
            query.as_deref(),
            body.as_deref().unwrap_or_default(),
        )?));
    }
    Ok(PreparedProxyCall {
        operation,
        resource_source: None,
        service_approval: None,
        channel_guest_approval: None,
        automatic_receipt: None,
        async_submission: None,
        async_continuation: None,
        acknowledgement_id: None,
        endpoint_target: (!is_generic_proxy_endpoint
            && (endpoint.target_id.is_some()
                || producer_operation_generation(service, endpoint).is_some()))
        .then(|| endpoint.target_id.clone()),
        method,
        path,
        literal_path,
        query,
        parameter_headers,
        server_owned_headers: Vec::new(),
        body_content_type: body
            .is_some()
            .then(|| request_content_type_or_default(endpoint).to_string()),
        body,
        is_generic_proxy_endpoint,
        approval_metadata: service
            .durable_endpoint_metadata
            .get(&endpoint.endpoint_id)
            .copied()
            .unwrap_or_default(),
    })
}

/// Prepare an exact-approved call with a server-owned provider idempotency
/// header. The caller can never supply or override this header. When the
/// producer contract declares `Idempotency-Key` as a required header, the
/// server value participates in required-parameter validation; otherwise it is
/// appended after the ordinary MCP arguments have been validated.
pub fn prepare_exact_proxy_tool_call(
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
    args: &serde_json::Value,
    effect_idempotency_key: Option<&str>,
) -> AppResult<PreparedProxyCall> {
    if super::lark_im_tool::image_candidate(endpoint) {
        return Err(AppError::BadRequest("Message image uploads require hosted MCP execution; exact/background dispatch is not supported".into()));
    }
    let Some(effect_idempotency_key) = effect_idempotency_key else {
        return prepare_proxy_tool_call(service, endpoint, args);
    };
    reqwest::header::HeaderValue::from_str(effect_idempotency_key).map_err(|_| {
        AppError::BadRequest("idempotency_key is not a valid HTTP header value".to_string())
    })?;

    let args_object = args
        .as_object()
        .ok_or_else(|| AppError::BadRequest("arguments must be a JSON object".to_string()))?;
    if args_object
        .keys()
        .any(|name| normalize_header_name(name) == "idempotency-key")
    {
        return Err(AppError::BadRequest(
            "Idempotency-Key is server-owned for exact approvals".to_string(),
        ));
    }

    let declared_header_name = endpoint
        .parameters
        .as_ref()
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|parameter| {
            let name = parameter.get("name").and_then(serde_json::Value::as_str)?;
            (parameter.get("in").and_then(serde_json::Value::as_str) == Some("header")
                && normalize_header_name(name) == "idempotency-key")
                .then(|| name.to_string())
        });

    let mut server_arguments = args.clone();
    if let Some(header_name) = declared_header_name.as_ref() {
        server_arguments
            .as_object_mut()
            .expect("validated arguments object")
            .insert(
                header_name.clone(),
                serde_json::Value::String(effect_idempotency_key.to_string()),
            );
    }

    let mut prepared = prepare_proxy_tool_call(service, endpoint, &server_arguments)?;
    prepared
        .parameter_headers
        .retain(|(name, _)| normalize_header_name(name) != "idempotency-key");
    prepared.server_owned_headers.push((
        "Idempotency-Key".to_string(),
        effect_idempotency_key.to_string(),
    ));
    Ok(prepared)
}

pub fn build_mcp_operation_descriptor(
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
    args: &serde_json::Value,
) -> AppResult<operation_descriptor::OperationDescriptor> {
    if super::lark_im_tool::image_candidate(endpoint) {
        return Err(AppError::BadRequest(
            "Message image uploads require hosted MCP execution; exact/background dispatch is not supported".into(),
        ));
    }
    Ok(prepare_proxy_tool_call(service, endpoint, args)?.operation_descriptor())
}

pub(crate) fn is_generic_proxy_dispatch(
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
) -> bool {
    service.is_generic_proxy && endpoint.endpoint_id == GENERIC_PROXY_ENDPOINT_ID
}

// MCP callers can skip inputSchema validation. Guard the fields whose
// omission would let GitHub choose the default branch or merge a new head.
fn validate_github_write(endpoint: &McpToolEndpoint, body: &serde_json::Value) -> AppResult<()> {
    use super::catalog_spec_registry::{GITHUB_CONTENTS, GITHUB_MERGE};
    let (field, message) = match (endpoint.method.as_str(), endpoint.path.as_str()) {
        ("PUT", GITHUB_CONTENTS) => (
            "branch",
            "Specify a non-empty branch name for the GitHub file commit.",
        ),
        ("PUT", GITHUB_MERGE) => (
            "sha",
            "Specify the head sha for the GitHub pull request merge.",
        ),
        _ => return Ok(()),
    };
    let Some(schema) = endpoint.request_body_schema.as_ref() else {
        return Ok(());
    };
    if !schema["required"]
        .as_array()
        .is_some_and(|fields| fields.iter().any(|f| f == field))
    {
        return Ok(());
    }
    if body[field].as_str().is_none_or(|s| s.trim().is_empty()) {
        return Err(AppError::BadRequest(message.into()));
    }
    if endpoint.path == GITHUB_MERGE
        && schema["properties"]["merge_method"]["enum"]
            .as_array()
            .is_some_and(|methods| !methods.contains(&body["merge_method"]))
    {
        return Err(AppError::BadRequest(
            "Specify a supported merge_method for the GitHub pull request merge.".into(),
        ));
    }
    Ok(())
}

fn build_request_body(
    endpoint: &McpToolEndpoint,
    body_fields: serde_json::Map<String, serde_json::Value>,
) -> AppResult<Option<bytes::Bytes>> {
    if body_fields.is_empty() {
        if request_body_is_required(endpoint) {
            return Err(missing_required_request_body_error(endpoint));
        }
        return Ok(None);
    }

    if !endpoint_has_request_body(endpoint) {
        return Err(unexpected_request_body_error(endpoint, &body_fields));
    }

    match request_body_mode(endpoint) {
        RequestBodyMode::Json => {
            let mut body_value = if json_body_uses_wrapper(endpoint) {
                extract_body_field(body_fields, endpoint, "a JSON value")?
            } else {
                serde_json::Value::Object(body_fields)
            };
            validate_github_write(endpoint, &body_value)?;
            github::prepare_body(endpoint, &mut body_value)?;
            let bytes = serde_json::to_vec(&body_value).map_err(|e| {
                AppError::BadRequest(format!("Failed to serialize request body as JSON: {e}"))
            })?;
            Ok(Some(bytes::Bytes::from(bytes)))
        }
        RequestBodyMode::Binary => {
            let body = extract_body_field(body_fields, endpoint, "a base64-encoded string")?;
            let body_field_name = request_body_field_name(endpoint);
            let encoded = body.as_str().ok_or_else(|| {
                AppError::BadRequest(format!(
                    "Request body for {} must be a base64-encoded string in the `{}` field",
                    request_content_type_or_default(endpoint),
                    body_field_name
                ))
            })?;

            use base64::Engine as _;

            let decoded = base64::engine::general_purpose::STANDARD
                .decode(encoded.trim())
                .map_err(|e| {
                    AppError::BadRequest(format!(
                        "Failed to decode base64 body for {}: {e}",
                        request_content_type_or_default(endpoint)
                    ))
                })?;

            if decoded.is_empty() {
                return Err(AppError::BadRequest(format!(
                    "Binary upload body in `{body_field_name}` must not be empty; no file was uploaded. Supply non-empty base64 file bytes, or use `attachment_id` when uploading a chat attachment."
                )));
            }

            Ok(Some(bytes::Bytes::from(decoded)))
        }
        RequestBodyMode::Raw => {
            let body = extract_body_field(body_fields, endpoint, "a raw string")?;
            let body_field_name = request_body_field_name(endpoint);
            let text = body.as_str().ok_or_else(|| {
                AppError::BadRequest(format!(
                    "Request body for {} must be a raw string in the `{}` field",
                    request_content_type_or_default(endpoint),
                    body_field_name
                ))
            })?;

            Ok(Some(bytes::Bytes::from(text.to_owned())))
        }
        RequestBodyMode::Multipart => {
            let body_field_name = request_body_field_name(endpoint);
            Err(AppError::BadRequest(format!(
                "multipart/form-data request bodies are not yet supported by the NyxID MCP proxy for {}. Use the `{}` field for the body payload when support is added.",
                request_content_type_or_default(endpoint),
                body_field_name
            )))
        }
    }
}

fn missing_required_request_body_error(endpoint: &McpToolEndpoint) -> AppError {
    match request_body_mode(endpoint) {
        RequestBodyMode::Json if !json_body_uses_wrapper(endpoint) => {
            AppError::BadRequest(format!(
                "Request body for {} must include at least one body field",
                request_content_type_or_default(endpoint)
            ))
        }
        RequestBodyMode::Json => AppError::BadRequest(format!(
            "Request body for {} must be provided as a JSON value in the `{}` field",
            request_content_type_or_default(endpoint),
            request_body_field_name(endpoint)
        )),
        RequestBodyMode::Binary => AppError::BadRequest(format!(
            "Request body for {} must be provided as a base64-encoded string in the `{}` field",
            request_content_type_or_default(endpoint),
            request_body_field_name(endpoint)
        )),
        RequestBodyMode::Raw => AppError::BadRequest(format!(
            "Request body for {} must be provided as a raw string in the `{}` field",
            request_content_type_or_default(endpoint),
            request_body_field_name(endpoint)
        )),
        RequestBodyMode::Multipart => AppError::BadRequest(format!(
            "multipart/form-data request bodies are not yet supported by the NyxID MCP proxy for {}. Use the `{}` field for the body payload when support is added.",
            request_content_type_or_default(endpoint),
            request_body_field_name(endpoint)
        )),
    }
}

fn unexpected_request_body_error(
    endpoint: &McpToolEndpoint,
    body_fields: &serde_json::Map<String, serde_json::Value>,
) -> AppError {
    let mut field_names: Vec<&str> = body_fields.keys().map(String::as_str).collect();
    field_names.sort_unstable();

    AppError::BadRequest(format!(
        "Endpoint {} does not define a request body, but received unexpected argument(s): {}",
        endpoint.name,
        field_names.join(", ")
    ))
}

fn missing_required_parameter_error(
    endpoint: &McpToolEndpoint,
    required_params: &HashSet<String>,
    provided_params: &HashSet<String>,
    location: &str,
) -> Option<AppError> {
    let mut missing_params: Vec<&str> = required_params
        .iter()
        .filter(|name| !provided_params.contains(name.as_str()))
        .map(String::as_str)
        .collect();

    if missing_params.is_empty() {
        return None;
    }

    missing_params.sort_unstable();
    Some(AppError::BadRequest(format!(
        "Endpoint {} is missing required {} parameter(s): {}",
        endpoint.name,
        location,
        missing_params.join(", ")
    )))
}

fn unresolved_path_parameter_error(endpoint: &McpToolEndpoint, path: &str) -> Option<AppError> {
    let mut remaining = path;
    let mut unresolved_params = Vec::new();

    while let Some(start) = remaining.find('{') {
        let after_start = &remaining[start + 1..];
        let Some(end) = after_start.find('}') else {
            break;
        };

        let name = after_start[..end].trim();
        if !name.is_empty() && !name.contains('/') {
            unresolved_params.push(name.to_string());
        }

        remaining = &after_start[end + 1..];
    }

    if unresolved_params.is_empty() {
        return None;
    }

    unresolved_params.sort_unstable();
    unresolved_params.dedup();

    Some(AppError::BadRequest(format!(
        "Endpoint {} has unresolved path parameter(s): {}",
        endpoint.name,
        unresolved_params.join(", ")
    )))
}

fn extract_body_field(
    mut body_fields: serde_json::Map<String, serde_json::Value>,
    endpoint: &McpToolEndpoint,
    expected_shape: &str,
) -> AppResult<serde_json::Value> {
    let body_field_name = request_body_field_name(endpoint);
    if body_fields.len() == 1 && body_fields.contains_key(&body_field_name) {
        return Ok(body_fields.remove(&body_field_name).unwrap());
    }

    Err(AppError::BadRequest(format!(
        "Request body for {} must be provided as {} in the `{}` field",
        request_content_type_or_default(endpoint),
        expected_shape,
        body_field_name
    )))
}

fn build_parameter_headers(
    endpoint: &McpToolEndpoint,
    header_params: Vec<(String, String)>,
    cookie_params: Vec<(String, String)>,
) -> AppResult<Vec<(String, String)>> {
    let mut headers =
        Vec::with_capacity(header_params.len() + usize::from(!cookie_params.is_empty()));

    for (name, value) in header_params {
        reqwest::header::HeaderValue::from_str(&value).map_err(|e| {
            AppError::BadRequest(format!(
                "Invalid value for header parameter `{name}` on endpoint {}: {e}",
                endpoint.name
            ))
        })?;
        headers.push((name, value));
    }

    if !cookie_params.is_empty() {
        let mut cookie_pairs = Vec::with_capacity(cookie_params.len());
        for (name, value) in cookie_params {
            if value.contains(';') {
                return Err(AppError::BadRequest(format!(
                    "Cookie parameter `{name}` on endpoint {} cannot contain `;`",
                    endpoint.name
                )));
            }
            cookie_pairs.push(format!("{name}={value}"));
        }

        let cookie_header = cookie_pairs.join("; ");
        reqwest::header::HeaderValue::from_str(&cookie_header).map_err(|e| {
            AppError::BadRequest(format!(
                "Invalid cookie parameters for endpoint {}: {e}",
                endpoint.name
            ))
        })?;
        headers.push((reqwest::header::COOKIE.as_str().to_string(), cookie_header));
    }

    Ok(headers)
}

fn json_body_is_flattened(
    endpoint: &McpToolEndpoint,
    body_mode: RequestBodyMode,
    body_schema: &serde_json::Value,
) -> bool {
    if !request_body_is_required(endpoint)
        || !matches!(body_mode, RequestBodyMode::Json)
        || body_schema.get("type").and_then(|v| v.as_str()) != Some("object")
    {
        return false;
    }

    let Some(properties) = body_schema.get("properties").and_then(|v| v.as_object()) else {
        return false;
    };

    let has_param_collision = endpoint
        .parameters
        .as_ref()
        .and_then(|params| params.as_array())
        .into_iter()
        .flatten()
        .any(|param| {
            properties
                .keys()
                .any(|name| request_argument_name_conflicts(param, name))
        });

    !has_param_collision
}

fn json_body_uses_wrapper(endpoint: &McpToolEndpoint) -> bool {
    let body_mode = request_body_mode(endpoint);

    if let Some(body_schema) = endpoint.request_body_schema.as_ref() {
        !json_body_is_flattened(endpoint, body_mode, body_schema)
    } else {
        endpoint.request_content_type.is_some() && matches!(body_mode, RequestBodyMode::Json)
    }
}

// ---------------------------------------------------------------------------
// Tool execution
// ---------------------------------------------------------------------------

/// Execute a resolved tool by calling `proxy_service` directly (no HTTP self-call).
/// Returns (http_status, response_body).
///
/// For user-managed services, resolves by exact UserService ID (not slug) and
/// routes through nodes when the service has a `node_id`, matching the same
/// node/failover behavior as `handlers/proxy.rs::execute_proxy_inner`.
/// This text-only form is a test convenience; MCP transport uses
/// [`execute_tool_response`], which also carries verified image bytes.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub async fn execute_tool(
    http_client: &reqwest::Client,
    db: &mongodb::Database,
    encryption_keys: &std::sync::Arc<EncryptionKeys>,
    node_ws_manager: &std::sync::Arc<NodeWsManager>,
    billing: &std::sync::Arc<crate::services::billing::BillingService>,
    user_id: &str,
    billing_principal_user_id: &str,
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
    prepared: PreparedProxyCall,
    jwt_keys: &crate::crypto::jwt::JwtKeys,
    config: &crate::config::AppConfig,
    connection_expiry_notifier:
        &crate::services::connection_expiry_service::ConnectionExpiryNotifier,
    token_exchange_cache: &crate::services::provider_token_exchange_service::TokenExchangeCache,
    cloud_response_cache: &crate::services::cloud_response_cache::CloudResponseCache,
    exec_ctx: &McpExecContext<'_>,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
) -> AppResult<(u16, String)> {
    execute_tool_response(
        http_client,
        db,
        encryption_keys,
        node_ws_manager,
        billing,
        user_id,
        billing_principal_user_id,
        service,
        endpoint,
        prepared,
        jwt_keys,
        config,
        connection_expiry_notifier,
        token_exchange_cache,
        cloud_response_cache,
        exec_ctx,
        billing_egress_permit,
    )
    .await
    .map(|response| (response.status, response.text))
}

/// Guest and scoped calls authorize one operation; never follow a redirect
/// away from it. Guest selections are live on the agent, not mirrored on keys.
fn scoped_execution(exec_ctx: &McpExecContext<'_>, service: &McpToolService) -> bool {
    exec_ctx.assistant_chat.is_some_and(|chat| chat.guest)
        || exec_ctx.operation_scopes.is_some_and(|scopes| {
            super::agent_operation_scope_service::is_scoped(
                scopes,
                &service.service_id,
                super::agent_operation_scope_service::mcp_catalog_id(service),
            )
        })
}

// MCP has no opaque-stream admission/relay. Check before credential resolution
// and again for callers that supply an already-resolved exact target.
fn require_tool_transport(
    exec_ctx: &McpExecContext<'_>,
    prepared: &PreparedProxyCall,
) -> AppResult<bool> {
    let shared = exec_ctx
        .org_agent_access
        .is_some_and(|a| a.shared().is_some())
        || exec_ctx
            .assistant_chat
            .is_some_and(super::assistant_service_execution::is_shared_chat);
    if shared
        && (prepared.method == reqwest::Method::CONNECT
            || prepared
                .parameter_headers
                .iter()
                .chain(&prepared.server_owned_headers)
                .any(|(name, _)| name.eq_ignore_ascii_case("upgrade")))
    {
        return Err(AppError::Forbidden(
            "Shared streams require admitted server HTTP proxy execution".into(),
        ));
    }
    Ok(shared)
}

// Resolve before polling dispatch so credential/node resolution's debug poll frame
// is no longer on the stack while the final admission performs database reads.
struct ToolResolutionContext<'a> {
    db: &'a mongodb::Database,
    encryption_keys: &'a EncryptionKeys,
    node_ws_manager: &'a std::sync::Arc<NodeWsManager>,
    user_id: &'a str,
    billing_principal_user_id: &'a str,
    service: &'a McpToolService,
    prepared: &'a PreparedProxyCall,
    config: &'a crate::config::AppConfig,
    connection_expiry_notifier:
        &'a crate::services::connection_expiry_service::ConnectionExpiryNotifier,
    exec_ctx: &'a McpExecContext<'a>,
}

struct ResolvedToolTarget {
    target: proxy_service::ProxyTarget,
    node_route: Option<node_routing_service::NodeRoute>,
    has_server_credential: bool,
    billing_context_builder: McpBillingRouteContextBuilder,
    catalog_service_slug: Option<String>,
    reader_principal: Option<super::lark_base_attachment_read::Principal>,
}

fn resolve_tool_target(
    context: ToolResolutionContext<'_>,
) -> futures::future::BoxFuture<'_, AppResult<ResolvedToolTarget>> {
    Box::pin(async move {
        let ToolResolutionContext {
            db,
            encryption_keys,
            node_ws_manager,
            user_id,
            billing_principal_user_id,
            service,
            prepared,
            config,
            connection_expiry_notifier,
            exec_ctx,
        } = context;
        require_tool_transport(exec_ctx, prepared)?;
        let resolved = match &service.source {
            McpToolSource::Internal => {
                return Err(AppError::Forbidden(
                    "Native tools require chat acknowledgement dispatch".into(),
                ));
            }
            McpToolSource::UserManaged {
                user_service_id,
                catalog_service_id,
                ..
            } => {
                // Shared tools intentionally expose an exact connection alias
                // (`shared_<user-service-id>`) so same-slug owner and actor
                // connections cannot shadow one another.  That display slug
                // is not the persisted UserService slug and must not be used
                // as the route identity during execution.  The exact ID is
                // already authoritative; retain the catalog check when one
                // exists and only apply the slug check on ordinary MCP paths.
                let shared = exec_ctx
                    .org_agent_access
                    .and_then(|access| access.shared())
                    .is_some();
                let mut resolution = proxy_service::resolve_proxy_target_by_user_service_id(
                    db,
                    encryption_keys,
                    user_id,
                    user_service_id,
                    (!shared).then_some(service.service_slug.as_str()),
                    catalog_service_id.as_deref(),
                    proxy_service::ProxyExecutionContext::new(
                        Some(connection_expiry_notifier),
                        crate::mw::rate_limit::PlatformUserRateLimitPolicy::new(
                            config.platform_service_rate_limit_per_second,
                            config.platform_service_rate_limit_burst,
                        ),
                    )
                    .with_assistant_access(exec_ctx.org_agent_access)
                    .with_assistant_chat(exec_ctx.assistant_chat),
                )
                .await?
                .ok_or_else(|| {
                    AppError::NotFound(format!("User service '{}' not found", service.service_slug))
                })?;
                prepared.resolve_destination(&mut resolution.target)?;
                let mut override_audit = super::destination_routing::DestinationAudit::new(
                    db,
                    super::audit_service::AuditActor {
                        user_id: user_id.into(),
                        api_key_id: exec_ctx.api_key_id.map(str::to_string),
                        api_key_name: None,
                        ip_address: None,
                        user_agent: None,
                    },
                    &resolution.target,
                );
                if let Some(api_key_id) = exec_ctx.api_key_id {
                    super::destination_routing::validate_selected_override(
                        db,
                        user_id,
                        api_key_id,
                        user_service_id,
                        &resolution.target,
                    )
                    .await?;
                }
                let has_cred = resolution.has_server_credential;

                let mut agent_override = if resolution.target.credential_deferred
                    && exec_ctx.agent_owner.is_none_or(|owner| owner == user_id)
                    && let Some(key) = exec_ctx.api_key_id
                {
                    proxy_service::read_agent_credential_override_identity(
                        db,
                        user_id,
                        key,
                        user_service_id,
                        &resolution.target,
                    )
                    .await?
                    .is_some()
                } else {
                    false
                };
                // Per-agent credential override: when acting as an API key with
                // an agent binding, swap in the override credential before execute.
                // Matches `execute_proxy_inner` in handlers/proxy.rs.
                if !resolution.target.credential_deferred
                    && exec_ctx.agent_owner.is_none_or(|owner| owner == user_id)
                    && let Some(ak_id) = exec_ctx.api_key_id
                    && let Some(override_cred) = proxy_service::resolve_agent_credential_override(
                        db,
                        encryption_keys,
                        user_id,
                        ak_id,
                        user_service_id,
                        &resolution.target,
                        Some(connection_expiry_notifier),
                    )
                    .await?
                {
                    resolution.target.credential = override_cred;
                    agent_override = true;
                }

                // Build the full NodeRoute (primary + fallbacks) from the resolution.
                let effective_owner = resolution
                    .org_routing
                    .as_ref()
                    .map(|r| r.org_user_id.as_str())
                    .unwrap_or(user_id);
                // Treat legacy `resolution.node_id == Some("")` as unset:
                // some `UserService` rows still carry the empty string
                // instead of `None`, and building a `NodeRoute` around an
                // empty node id would deterministically return `NodeOffline`
                // on every call and block the direct-credential fallback.
                // Matches the normalization applied in `classify_credential`
                // and in the PUT /keys handler. Fifteenth-round Codex P1.
                //
                // This normalization runs BEFORE the scope-check below so a
                // legacy row with `node_id: ""` is treated as "no node" by
                // both discovery and execution. Otherwise a scoped API key
                // would 403 on a legacy direct-routed service that
                // `classify_credential`/`load_callable_user_services`
                // already reported as directly executable (twenty-fifth-
                // round Codex P2).
                let effective_primary_node_id =
                    resolution.node_id.as_deref().filter(|n| !n.is_empty());

                // Enforce node allow-list for scoped API keys on the primary
                // node, using the normalized value so legacy `""` rows
                // bypass the check entirely.
                if !exec_ctx.allow_all_nodes
                    && let Some(nid) = effective_primary_node_id
                    && !exec_ctx.allowed_node_ids.contains(&nid.to_string())
                {
                    return Err(AppError::ApiKeyScopeForbidden(
                        "API key does not have access to this node".to_string(),
                    ));
                }
                let nr = if let Some(primary_nid) = effective_primary_node_id {
                    let mut fallback_ids: Vec<String> =
                        node_routing_service::list_dispatchable_binding_node_ids(
                            db,
                            effective_owner,
                            &resolution.target.service.id,
                            node_ws_manager.as_ref(),
                        )
                        .await?
                        .into_iter()
                        .filter(|nid| nid != primary_nid)
                        .collect();
                    // Trim failover candidates for scoped API keys.
                    if !exec_ctx.allow_all_nodes {
                        fallback_ids.retain(|nid| exec_ctx.allowed_node_ids.contains(nid));
                    }
                    Some(node_routing_service::NodeRoute {
                        node_id: primary_nid.to_string(),
                        fallback_node_ids: fallback_ids,
                    })
                } else {
                    None
                };
                // A configured node route is a hard "route via node" contract,
                // regardless of whether the backend also happens to hold the
                // credential bytes server-side (NyxID#418 server-held model).
                // Forcing `has_server_credential = false` here disables the
                // "all nodes failed → try direct" fallback below, so MCP
                // never bypasses the node for user-managed node-routed tools.
                // (Sixth-round Codex review P1.)
                let has_cred_for_fallback = has_cred && nr.is_none();
                override_audit.dismiss();
                let mut billing_context_builder =
                    McpBillingRouteContextBuilder::from_user_service_resolution(
                        billing_principal_user_id,
                        &resolution,
                    );
                if exec_ctx
                    .org_agent_access
                    .is_some_and(|a| a.shared().is_some())
                    && let McpToolSource::UserManaged {
                        effective_owner_id, ..
                    } = &service.source
                {
                    billing_context_builder
                        .effective_owner_id
                        .clone_from(effective_owner_id);
                }
                if agent_override {
                    billing_context_builder.credential_class_override =
                        Some(CredentialClass::AgentOverrideUserOwned);
                }
                let reader_principal = if prepared.operation.base_attachment_read.is_some() {
                    if resolution.master_credential || agent_override {
                        return Err(super::lark_base_attachment_read::forbidden());
                    }
                    Some(super::lark_base_attachment_read::Principal {
                        id: resolution
                            .api_key_id
                            .take()
                            .ok_or_else(super::lark_base_attachment_read::forbidden)?,
                        epoch: resolution.credential_epoch,
                    })
                } else {
                    None
                };
                (
                    resolution.target,
                    nr,
                    has_cred_for_fallback,
                    billing_context_builder,
                    resolution.catalog_service_slug,
                    reader_principal,
                )
            }
            McpToolSource::Platform {
                downstream_service_id,
            } => {
                // For platform services, resolve node route first. When a node
                // route exists, use the lenient resolver (credential may be
                // absent if the node manages it). Otherwise, use the strict
                // resolver which requires a credential.
                let mut nr = node_routing_service::resolve_node_route(
                    db,
                    user_id,
                    downstream_service_id,
                    node_ws_manager.as_ref(),
                )
                .await?;

                // Enforce node allow-list for scoped API keys: reject the primary
                // node if it is out of scope, and prune out-of-scope failover
                // candidates. Mirrors the UserManaged branch and the REST proxy
                // check in `execute_proxy_inner`.
                if !exec_ctx.allow_all_nodes
                    && let Some(route) = nr.as_mut()
                {
                    if !exec_ctx.allowed_node_ids.contains(&route.node_id) {
                        return Err(AppError::ApiKeyScopeForbidden(
                            "API key does not have access to this node".to_string(),
                        ));
                    }
                    route
                        .fallback_node_ids
                        .retain(|nid| exec_ctx.allowed_node_ids.contains(nid));
                }

                let (t, has_cred) = if nr.is_some() {
                    proxy_service::resolve_proxy_target_lenient(
                        db,
                        encryption_keys,
                        user_id,
                        downstream_service_id,
                        crate::mw::rate_limit::PlatformUserRateLimitPolicy::new(
                            config.platform_service_rate_limit_per_second,
                            config.platform_service_rate_limit_burst,
                        ),
                    )
                    .await?
                } else {
                    let t = proxy_service::resolve_proxy_target(
                        db,
                        encryption_keys,
                        user_id,
                        downstream_service_id,
                        crate::mw::rate_limit::PlatformUserRateLimitPolicy::new(
                            config.platform_service_rate_limit_per_second,
                            config.platform_service_rate_limit_burst,
                        ),
                    )
                    .await?;
                    (t, true)
                };
                if proxy_service::uses_server_held_master(&t) {
                    nr = None;
                }
                // Platform services resolve their node route through
                // `NodeServiceBinding` rows, which are opt-in routing hints
                // rather than an explicit `UserService.node_id` contract.
                // The REST proxy mirrors this distinction via
                // `user_service_has_explicit_node()` — it only hard-requires
                // node routing for the UserManaged branch and allows direct
                // fallback for binding-based routes. Keep the same semantic
                // here: a transient node failure on a platform service can
                // fall back to direct HTTP if a server credential exists.
                let catalog_service_slug = t.catalog_slug.clone();
                (
                    t,
                    nr,
                    has_cred,
                    McpBillingRouteContextBuilder::for_platform_service(billing_principal_user_id),
                    catalog_service_slug,
                    None,
                )
            }
        };

        let (
            mut target,
            node_route,
            has_server_credential,
            billing_context_builder,
            catalog_service_slug,
            reader_principal,
        ) = resolved;
        prepared.resolve_destination(&mut target)?;
        target.execution_request = exec_ctx
            .execution_permission
            .filter(|c| c.participating())
            .cloned();
        if let Some(permit) = exec_ctx.execution_permission.and_then(|c| c.permit()) {
            target.execution_permission = Some(permit.clone());
        }
        Ok(ResolvedToolTarget {
            target,
            node_route,
            has_server_credential,
            billing_context_builder,
            catalog_service_slug,
            reader_principal,
        })
    })
}

#[allow(clippy::too_many_arguments)]
pub fn execute_tool_response<'a>(
    http_client: &'a reqwest::Client,
    db: &'a mongodb::Database,
    encryption_keys: &'a std::sync::Arc<EncryptionKeys>,
    node_ws_manager: &'a std::sync::Arc<NodeWsManager>,
    billing: &'a std::sync::Arc<crate::services::billing::BillingService>,
    user_id: &'a str,
    billing_principal_user_id: &'a str,
    service: &'a McpToolService,
    endpoint: &'a McpToolEndpoint,
    prepared: PreparedProxyCall,
    jwt_keys: &'a crate::crypto::jwt::JwtKeys,
    config: &'a crate::config::AppConfig,
    connection_expiry_notifier:
        &'a crate::services::connection_expiry_service::ConnectionExpiryNotifier,
    token_exchange_cache: &'a crate::services::provider_token_exchange_service::TokenExchangeCache,
    cloud_response_cache: &'a crate::services::cloud_response_cache::CloudResponseCache,
    exec_ctx: &'a McpExecContext<'a>,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
) -> futures::future::BoxFuture<'a, AppResult<ToolResponse>> {
    Box::pin(async move {
        execute_tool_response_with_outcome(
            http_client,
            db,
            encryption_keys,
            node_ws_manager,
            billing,
            user_id,
            billing_principal_user_id,
            service,
            endpoint,
            prepared,
            jwt_keys,
            config,
            connection_expiry_notifier,
            token_exchange_cache,
            cloud_response_cache,
            exec_ctx,
            billing_egress_permit,
        )
        .await?
        .into_response()
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_tool_response_with_outcome<'a>(
    http_client: &'a reqwest::Client,
    db: &'a mongodb::Database,
    encryption_keys: &'a std::sync::Arc<EncryptionKeys>,
    node_ws_manager: &'a std::sync::Arc<NodeWsManager>,
    billing: &'a std::sync::Arc<crate::services::billing::BillingService>,
    user_id: &'a str,
    billing_principal_user_id: &'a str,
    service: &'a McpToolService,
    endpoint: &'a McpToolEndpoint,
    mut prepared: PreparedProxyCall,
    jwt_keys: &'a crate::crypto::jwt::JwtKeys,
    config: &'a crate::config::AppConfig,
    connection_expiry_notifier:
        &'a crate::services::connection_expiry_service::ConnectionExpiryNotifier,
    token_exchange_cache: &'a crate::services::provider_token_exchange_service::TokenExchangeCache,
    cloud_response_cache: &'a crate::services::cloud_response_cache::CloudResponseCache,
    exec_ctx: &'a McpExecContext<'a>,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
) -> futures::future::BoxFuture<'a, AppResult<McpToolExecutionOutcome>> {
    let is_reader = super::lark_base_attachment_read::candidate(endpoint);
    let execution = Box::pin(async move {
        super::org_agent_service::authorize_service_with_access(
            db,
            user_id,
            exec_ctx.agent_owner,
            Some(&service.service_id),
            exec_ctx.org_agent_access,
        )
        .await?;
        if let Some(scopes) = exec_ctx.operation_scopes {
            prepared.authorize_agent_operations(scopes, service, endpoint)?;
        }
        let ResolvedToolTarget {
            target,
            node_route,
            has_server_credential,
            billing_context_builder,
            catalog_service_slug,
            reader_principal,
        } = resolve_tool_target(ToolResolutionContext {
            db,
            encryption_keys,
            node_ws_manager,
            user_id,
            billing_principal_user_id,
            service,
            prepared: &prepared,
            config,
            connection_expiry_notifier,
            exec_ctx,
        })
        .await?;
        if let Some(reader) = prepared.operation.base_attachment_read.as_mut() {
            reader.principal = reader_principal;
        }

        match Box::pin(execute_tool_resolved(
            http_client,
            db,
            encryption_keys,
            node_ws_manager,
            billing,
            user_id,
            billing_principal_user_id,
            service,
            endpoint,
            prepared,
            jwt_keys,
            config,
            connection_expiry_notifier,
            token_exchange_cache,
            cloud_response_cache,
            exec_ctx,
            billing_egress_permit,
            target,
            node_route,
            has_server_credential,
            billing_context_builder,
            catalog_service_slug.as_deref(),
            None,
        ))
        .await?
        {
            McpToolExecutionOutcome::Response(response) => {
                if super::lark_attachment_tool::is_upload(endpoint)
                    && matches!(response.origin, ToolResponseOrigin::Downstream)
                    && let Some(failure) = upload_failure(endpoint, &response)
                {
                    return Ok(failure);
                }
                Ok(McpToolExecutionOutcome::Response(response))
            }
            outcome => Ok(outcome),
        }
    });
    if is_reader {
        Box::pin(async move {
            tokio::time::timeout(super::lark_base_attachment_read::DEADLINE, execution)
                .await
                .map_err(|_| super::lark_base_attachment_read::timeout())?
        })
    } else {
        execution
    }
}

/// Outcome of an MCP provider dispatch. Exact approvals need to distinguish a
/// normal failure from a transport failure after the provider may already have
/// committed the effect; collapsing both into `AppError` would make fallback
/// replay unsafe.
/// Largest downstream image kept as bytes for MCP image content and chat display.
pub const MAX_TOOL_IMAGE_BYTES: usize = 5 * 1024 * 1024;

/// An image a tool returned, verified by content type and magic bytes.
pub struct ToolMedia {
    pub content_type: String,
    pub bytes: Vec<u8>,
}
impl std::fmt::Debug for ToolMedia {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolMedia")
            .field("content_type", &self.content_type)
            .field("len", &self.bytes.len())
            .finish()
    }
}

/// Ordinary responses retain their existing text/media and strict artifact decoding.
/// Live owner-turn binary files return short attachment metadata instead;
/// downstream status and provenance stay independent of body validity.
#[derive(Debug)]
pub struct ToolResponse {
    pub(crate) provider_detail: Option<String>,
    pub resources: Option<Box<super::resource_adapter::ResourceRead>>,
    pub concurrency: Option<super::service_concurrency_service::Lease>,
    pub status: u16,
    pub text: String,
    pub media: Option<ToolMedia>,
    html_error_page: bool,
    origin: ToolResponseOrigin,
    body_error: Option<ToolResponseBodyError>,
    raw_downstream_status: Option<u16>,
    product_error_code: Option<&'static str>,
    receipt_body_error_code: Option<&'static str>,
}

#[derive(Debug, PartialEq, Eq)]
enum ToolResponseBodyError {
    TooLarge,
    MalformedUtf8,
    SupervisorWriteUnconfirmed,
}

#[derive(Debug)]
enum ToolResponseOrigin {
    Downstream,
    CmaConsent {
        refused_submission: Option<(String, String)>,
    },
    PublicationReceipt,
    PublicationUnconfirmed,
    LarkRefusal,
    AssistantPolicy,
}

fn upload_failure(
    endpoint: &McpToolEndpoint,
    response: &ToolResponse,
) -> Option<McpToolExecutionOutcome> {
    let error =
        super::lark_attachment_tool::validate_response(endpoint, response.status, &response.text)
            .err()?;
    let status = response.wire_downstream_status().unwrap_or(response.status);
    if super::service_tool_outcome::program_active()
        && response.response_body_error_code().is_none()
        && let Ok(body) = serde_json::from_str(&response.text)
        && super::lark_attachment_tool::upload_refused(status, &body)
    {
        return Some(ToolResponse::lark_refusal(status, error));
    }
    Some(McpToolExecutionOutcome::ProviderResponseBodyError {
        status,
        error_code: "response_validation_failed",
        error,
    })
}

impl ToolResponse {
    fn lark_refusal(status: u16, error: AppError) -> McpToolExecutionOutcome {
        McpToolExecutionOutcome::Response(Self {
            origin: ToolResponseOrigin::LarkRefusal,
            ..Self::execution_receipt(
                status,
                format!("Tool execution failed: {}", error.public_message()),
            )
        })
    }

    pub(crate) fn is_lark_refusal(&self) -> bool {
        matches!(self.origin, ToolResponseOrigin::LarkRefusal)
    }

    pub(crate) fn execution_receipt(status: u16, text: String) -> Self {
        Self {
            provider_detail: None,
            resources: None,
            concurrency: None,
            status,
            text,
            media: None,
            html_error_page: false,
            origin: ToolResponseOrigin::Downstream,
            body_error: None,
            raw_downstream_status: Some(status),
            product_error_code: None,
            receipt_body_error_code: None,
        }
    }

    /// Only the server's execution gate can construct this control response.
    /// Provider bodies are always downstream content, even if they resemble it.
    fn policy_refusal(refusal: impl std::fmt::Display) -> Self {
        Self {
            provider_detail: None,
            resources: None,
            concurrency: None,
            status: 409,
            text: refusal.to_string(),
            media: None,
            html_error_page: false,
            origin: ToolResponseOrigin::AssistantPolicy,
            body_error: None,
            raw_downstream_status: None,
            product_error_code: None,
            receipt_body_error_code: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn synthetic_policy_refusal_for_test(
        status: u16,
        refusal: impl std::fmt::Display,
    ) -> Self {
        Self {
            status,
            ..Self::policy_refusal(refusal)
        }
    }

    pub(crate) fn is_body_too_large(&self) -> bool {
        self.body_error == Some(ToolResponseBodyError::TooLarge)
    }

    pub(crate) fn is_malformed_utf8(&self) -> bool {
        self.body_error == Some(ToolResponseBodyError::MalformedUtf8)
    }

    pub(crate) fn refused_cma_binding(&self, watch: &str) -> Option<&str> {
        match &self.origin {
            ToolResponseOrigin::CmaConsent {
                refused_submission: Some((id, binding)),
            } if id == watch => Some(binding),
            _ => None,
        }
    }

    pub(crate) fn is_policy_refusal(&self) -> bool {
        matches!(self.origin, ToolResponseOrigin::AssistantPolicy)
    }

    pub(crate) fn program_settled(&self) -> bool {
        if matches!(self.origin, ToolResponseOrigin::PublicationUnconfirmed) {
            return false;
        }
        matches!(self.origin, ToolResponseOrigin::PublicationReceipt)
            || super::service_tool_outcome::program_response_settled(
                self.wire_downstream_status(),
                None,
                self.is_supervisor_write_unconfirmed(),
            )
    }

    pub(crate) fn is_supervisor_write_unconfirmed(&self) -> bool {
        self.body_error == Some(ToolResponseBodyError::SupervisorWriteUnconfirmed)
    }

    /// Exact HTTP wire status received from the downstream service, kept
    /// independent of synthetic receipt overrides and always `None` for
    /// server-authored policy refusals.
    pub(crate) fn wire_downstream_status(&self) -> Option<u16> {
        if self.is_policy_refusal() {
            None
        } else {
            self.raw_downstream_status
        }
    }

    /// Closed allowlisted product error code extracted from the raw non-2xx
    /// downstream JSON body before any response-text projection.
    pub(crate) fn product_error_code(&self) -> Option<&'static str> {
        if self.is_policy_refusal() {
            None
        } else {
            self.product_error_code
        }
    }

    /// Closed body-handling failure code when a wire status line was received
    /// but the response body failed size, UTF-8, or receipt checks.
    pub(crate) fn response_body_error_code(&self) -> Option<&'static str> {
        if self.is_policy_refusal() {
            return None;
        }
        if let Some(code) = self.receipt_body_error_code {
            return Some(code);
        }
        match self.body_error {
            Some(ToolResponseBodyError::TooLarge) => Some("response_body_too_large"),
            Some(ToolResponseBodyError::MalformedUtf8) => Some("response_body_malformed"),
            Some(ToolResponseBodyError::SupervisorWriteUnconfirmed) => {
                Some("response_validation_failed")
            }
            None => None,
        }
    }

    fn has_html_error_page(&self) -> bool {
        let body = self
            .text
            .trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '\u{feff}');
        self.html_error_page
            || ["<!doctype html", "<html"].iter().any(|tag| {
                body.get(..tag.len())
                    .is_some_and(|start| start.eq_ignore_ascii_case(tag))
                    && body
                        .as_bytes()
                        .get(tag.len())
                        .is_some_and(|c| c.is_ascii_whitespace() || *c == b'>')
            })
    }

    pub(crate) fn service_error_text(&self) -> String {
        if matches!(self.origin, ToolResponseOrigin::CmaConsent { .. }) {
            return self.text.clone();
        }
        const MAX_DETAIL_BYTES: usize = 2048;
        if self.has_html_error_page() {
            let status = http::StatusCode::from_u16(self.status)
                .map_or_else(|_| self.status.to_string(), |s| s.to_string());
            return format!(
                "The upstream service returned HTTP {status}. HTML error page omitted."
            );
        }
        if self.text.len() > MAX_DETAIL_BYTES {
            let end = self.text.floor_char_boundary(MAX_DETAIL_BYTES - "…".len());
            return format!("Error ({}): {}…", self.status, &self.text[..end]);
        }
        format!("Error ({}): {}", self.status, self.text)
    }
}

fn html_error_page(status: u16, content_type: Option<&str>) -> bool {
    !(200..300).contains(&status)
        && content_type.is_some_and(|mime| {
            matches!(
                super::content_type::normalize_content_type(mime).as_str(),
                "text/html" | "application/xhtml+xml"
            )
        })
}

/// Only raster formats browsers render without script (never SVG).
const TOOL_IMAGE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

pub(super) fn tool_image_type(content_type: Option<&str>) -> Option<&'static str> {
    let normalized =
        crate::services::content_type::normalize_content_type(content_type.unwrap_or_default());
    TOOL_IMAGE_TYPES
        .into_iter()
        .find(|allowed| *allowed == normalized)
}

pub(crate) fn image_magic_matches(content_type: &str, bytes: &[u8]) -> bool {
    match content_type {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        _ => false,
    }
}

/// Keep a successful image body as media when its declared type and magic bytes agree.
pub fn tool_media(status: u16, content_type: Option<&str>, body: &[u8]) -> Option<ToolMedia> {
    let content_type = tool_image_type(content_type)?;
    ((200..300).contains(&status)
        && !body.is_empty()
        && body.len() <= MAX_TOOL_IMAGE_BYTES
        && image_magic_matches(content_type, body))
    .then(|| ToolMedia {
        content_type: content_type.to_owned(),
        bytes: body.to_vec(),
    })
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

pub(crate) fn tool_response(status: u16, content_type: Option<&str>, body: &[u8]) -> ToolResponse {
    let is_html = html_error_page(status, content_type);
    let product_error_code =
        super::service_tool_outcome::safe_downstream_error_code(status, is_html, body);
    ToolResponse {
        provider_detail: None,
        resources: None,
        concurrency: None,
        status,
        text: String::from_utf8_lossy(body).to_string(),
        media: tool_media(status, content_type, body),
        html_error_page: is_html,
        origin: ToolResponseOrigin::Downstream,
        body_error: None,
        raw_downstream_status: Some(status),
        product_error_code,
        receipt_body_error_code: None,
    }
}

// Node bodies and bounded direct bodies are already owned. Strict decoding
// consumes that allocation and never makes an image or replacement-text copy.
fn owned_tool_response(
    status: u16,
    content_type: Option<&str>,
    mut body: Vec<u8>,
    limit: Option<usize>,
    strict_utf8: bool,
) -> ToolResponse {
    if let Some(limit) = limit {
        body.truncate(limit.saturating_add(1));
    }
    if !strict_utf8 {
        return tool_response(status, content_type, &body);
    }
    let (text, body_error) = if limit.is_some_and(|n| body.len() > n) {
        // A cap+1 prefix may split a valid UTF-8 character. Size wins.
        drop(body);
        (String::new(), Some(ToolResponseBodyError::TooLarge))
    } else {
        match String::from_utf8(body) {
            Ok(text) => (text, None),
            Err(error) => {
                drop(error); // Drop malformed raw bytes before returning the marker.
                (String::new(), Some(ToolResponseBodyError::MalformedUtf8))
            }
        }
    };
    let is_html = html_error_page(status, content_type);
    let product_error_code = if body_error.is_none() {
        super::service_tool_outcome::safe_downstream_error_code(status, is_html, text.as_bytes())
    } else {
        None
    };
    ToolResponse {
        provider_detail: None,
        resources: None,
        concurrency: None,
        status,
        text,
        media: None,
        html_error_page: is_html,
        origin: ToolResponseOrigin::Downstream,
        body_error,
        raw_downstream_status: Some(status),
        product_error_code,
        receipt_body_error_code: None,
    }
}

pub enum McpToolExecutionOutcome {
    Response(ToolResponse),
    ProviderResponseBodyError {
        status: u16,
        error_code: &'static str,
        error: AppError,
    },
    ProviderOutcomeUnknown(AppError),
    ProviderUnreachable(AppError),
    /// Proven unsent for the program journal. Keep the ordinary application
    /// error for activity classification, even after entering forwarding.
    ProgramPreDispatchError(AppError),
}

impl McpToolExecutionOutcome {
    pub(crate) fn into_response(self) -> AppResult<ToolResponse> {
        match self {
            Self::Response(response) => Ok(response),
            Self::ProviderResponseBodyError { error, .. }
            | Self::ProviderOutcomeUnknown(error)
            | Self::ProviderUnreachable(error)
            | Self::ProgramPreDispatchError(error) => Err(error),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NodeDispatchFailureDisposition {
    TryFallback,
    StopProviderOutcomeUnknown,
}

fn node_dispatch_failure_disposition(dispatched: bool) -> NodeDispatchFailureDisposition {
    if dispatched {
        NodeDispatchFailureDisposition::StopProviderOutcomeUnknown
    } else {
        NodeDispatchFailureDisposition::TryFallback
    }
}

// Stop at cap+1 before any decoding, including a split multibyte prefix.
async fn read_bounded_tool_body(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<(Vec<u8>, usize), reqwest::Error> {
    let mut bytes = Vec::new();
    let mut received = 0usize;
    while let Some(chunk) = response.chunk().await? {
        received = received.saturating_add(chunk.len());
        let take = chunk
            .len()
            .min(limit.saturating_add(1).saturating_sub(bytes.len()));
        bytes.extend_from_slice(&chunk[..take]);
        if bytes.len() > limit {
            break;
        }
    }
    Ok((bytes, received))
}

#[cfg_attr(not(test), allow(dead_code))]
async fn collect_node_stream_response(
    stream: impl Into<crate::services::node_ws_manager::NodeProxyStream>,
    limit: Option<usize>,
) -> AppResult<(u16, Vec<(String, String)>, Vec<u8>, usize)> {
    collect_node_stream_response_with_status(stream, limit)
        .await
        .map_err(|(_, error)| error)
}

async fn collect_node_stream_response_with_status(
    stream: impl Into<crate::services::node_ws_manager::NodeProxyStream>,
    limit: Option<usize>,
) -> Result<(u16, Vec<(String, String)>, Vec<u8>, usize), (Option<u16>, AppError)> {
    let mut stream = stream.into();
    use crate::services::node_ws_manager::StreamChunk;

    let mut status = 200u16;
    let mut seen_status = None;
    let mut headers = Vec::new();
    let mut body = Vec::new();
    let mut received = 0usize;
    while let Some(chunk) = stream.recv().await {
        match chunk {
            StreamChunk::Start {
                status: stream_status,
                headers: stream_headers,
            } => {
                status = stream_status;
                seen_status = Some(stream_status);
                headers = stream_headers;
            }
            StreamChunk::Data(data) => {
                received = received.saturating_add(data.len());
                let take = limit.map_or(data.len(), |n| {
                    data.len()
                        .min(n.saturating_add(1).saturating_sub(body.len()))
                });
                body.extend_from_slice(&data[..take]);
                if limit.is_some_and(|n| body.len() > n) {
                    return Ok((status, headers, body, received));
                }
            }
            StreamChunk::End => return Ok((status, headers, body, received)),
            StreamChunk::Error(error) => {
                tracing::error!(%error, "Node stream failed after provider dispatch");
                return Err((
                    seen_status,
                    AppError::Internal("Node stream failed after provider dispatch".to_string()),
                ));
            }
        }
    }

    Err((
        seen_status,
        AppError::Internal("Node stream closed before its terminal frame".to_string()),
    ))
}

/// Re-enter reqwest's original text decoder after inspecting a candidate body.
/// This preserves its charset/BOM behavior under the exact enabled features.
async fn legacy_buffered_response_text(
    headers: reqwest::header::HeaderMap,
    bytes: zeroize::Zeroizing<Vec<u8>>,
) -> Result<String, reqwest::Error> {
    let mut response = http::Response::new(bytes::Bytes::from_owner(bytes));
    *response.headers_mut() = headers;
    reqwest::Response::from(response).text().await
}

struct NodeFileResponse {
    received: usize,
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    reservation: Option<super::assistant_upload_service::byte_budget::ByteReservation>,
}

async fn collect_file_node_stream_response(
    stream: impl Into<crate::services::node_ws_manager::NodeProxyStream>,
    ordinary_limit: Option<usize>,
) -> Result<NodeFileResponse, (Option<u16>, AppError)> {
    use crate::services::node_ws_manager::StreamChunk;
    let mut stream = stream.into();
    let mut seen_status = None;
    let mut result = NodeFileResponse {
        received: 0,
        status: 200,
        headers: Vec::new(),
        body: Vec::new(),
        reservation: None,
    };
    while let Some(chunk) = stream.recv().await {
        match chunk {
            StreamChunk::Start { status, headers } => {
                result.status = status;
                seen_status = Some(status);
                result.headers = headers;
                let mime = header_value(&result.headers, "content-type").unwrap_or_default();
                if super::assistant_tool_files::candidate(status, mime)
                    && !header_value(&result.headers, "content-length")
                        .and_then(|value| value.parse::<u64>().ok())
                        .is_some_and(|size| size > super::attachment_extraction::MAX_BYTES as u64)
                {
                    result.reservation = super::assistant_tool_files::reserve().await;
                }
            }
            StreamChunk::Data(data) => {
                result.received = result.received.saturating_add(data.len());
                let take = ordinary_limit.map_or(data.len(), |n| {
                    data.len()
                        .min(n.saturating_add(1).saturating_sub(result.body.len()))
                });
                result.body.extend_from_slice(&data[..take]);
                if result.body.len() > super::attachment_extraction::MAX_BYTES {
                    // It may be mislabeled text. Release the file budget and
                    // finish with exactly the ordinary node reader's behavior.
                    result.reservation = None;
                }
                if ordinary_limit.is_some_and(|n| result.body.len() > n) {
                    result.reservation = None;
                    return Ok(result);
                }
            }
            StreamChunk::End => return Ok(result),
            StreamChunk::Error(error) => {
                tracing::error!(%error,"Node stream failed after provider dispatch");
                return Err((
                    seen_status,
                    AppError::Internal("Node stream failed after provider dispatch".into()),
                ));
            }
        }
    }
    Err((
        seen_status,
        AppError::Internal("Node stream closed before its terminal frame".into()),
    ))
}

/// Execute an already-resolved proxy target. Exact-service redemption uses
/// this so the attested resolution is the one that produces the effect.
#[allow(clippy::too_many_arguments)]
pub fn execute_tool_resolved<'a>(
    _http_client: &'a reqwest::Client,
    db: &'a mongodb::Database,
    encryption_keys: &'a std::sync::Arc<EncryptionKeys>,
    node_ws_manager: &'a std::sync::Arc<NodeWsManager>,
    billing: &'a std::sync::Arc<crate::services::billing::BillingService>,
    user_id: &'a str,
    billing_principal_user_id: &'a str,
    service: &'a McpToolService,
    endpoint: &'a McpToolEndpoint,
    prepared: PreparedProxyCall,
    jwt_keys: &'a crate::crypto::jwt::JwtKeys,
    config: &'a crate::config::AppConfig,
    connection_expiry_notifier: &'a crate::services::connection_expiry_service::ConnectionExpiryNotifier,
    token_exchange_cache: &'a crate::services::provider_token_exchange_service::TokenExchangeCache,
    cloud_response_cache: &'a crate::services::cloud_response_cache::CloudResponseCache,
    exec_ctx: &'a McpExecContext<'a>,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    target: proxy_service::ProxyTarget,
    node_route: Option<node_routing_service::NodeRoute>,
    has_server_credential: bool,
    billing_context_builder: McpBillingRouteContextBuilder,
    catalog_service_slug: Option<&'a str>,
    attested_delegated_credentials: Option<Vec<super::delegation_service::DelegatedCredential>>,
) -> futures::future::BoxFuture<'a, AppResult<McpToolExecutionOutcome>> {
    Box::pin(async move {
        let shared = require_tool_transport(exec_ctx, &prepared)?;
        if shared
            && (node_route.is_some()
                || target
                    .catalog_default_headers
                    .configured()
                    .iter()
                    .chain(&target.user_service_default_headers)
                    .any(|header| header.name.eq_ignore_ascii_case("upgrade")))
        {
            return Err(AppError::Forbidden(
                "Shared streams require admitted server HTTP proxy execution".into(),
            ));
        }
        let resource_source = super::resource_adapter::source(
            service,
            endpoint,
            &target,
            node_route.is_some(),
            catalog_service_slug,
        );
        if let Some(expected) = &prepared.resource_source
            && resource_source.as_ref() != Some(expected)
        {
            return Err(super::assistant_resource_service::stale());
        }
        let resource_arguments = (prepared.method == reqwest::Method::GET
            && prepared.body.is_none()
            && prepared.parameter_headers.is_empty()
            && prepared.server_owned_headers.is_empty())
        .then(|| {
            super::resource_adapter::read_arguments(
                &endpoint.path,
                &prepared.path,
                prepared.query.as_deref(),
            )
        })
        .flatten();
        let wiki_slug = catalog_service_slug
            .filter(|_| super::lark_wiki::matches(catalog_service_slug, service, endpoint));
        let redirects = if super::assistant_everyday::checks::active()
            || resource_source.is_some()
            || wiki_slug.is_some()
            || prepared.operation.job_log.is_some()
            || scoped_execution(exec_ctx, service)
        {
            proxy_service::Redirects::Return
        } else {
            proxy_service::Redirects::SameOrigin
        };
        let sheets = catalog_service_slug == Some("api-google-sheets")
            || (matches!(
                catalog_service_slug,
                Some("api-google-drive" | "api-google-workspace")
            ) && target.target_id.as_deref() == Some("sheets"));
        let managed = proxy_service::protocol::managed_executor(&target).is_some();
        // A connected human decision can outlive a service's capacity budget.
        // Acquire its slot only once the owner has decided.
        let lease = if prepared.service_approval.is_some() {
            None
        } else {
            super::service_concurrency_service::acquire(
                db,
                &target.service,
                exec_ctx.actor_user_id.unwrap_or(user_id),
            )
            .await?
        };
        let projection = prepared.operation.response_projection(endpoint);
        let execution = execute_tool_resolved_boxed(
            redirects,
            db,
            encryption_keys,
            node_ws_manager,
            billing,
            user_id,
            billing_principal_user_id,
            service,
            endpoint,
            prepared,
            jwt_keys,
            config,
            connection_expiry_notifier,
            token_exchange_cache,
            cloud_response_cache,
            exec_ctx,
            billing_egress_permit,
            target,
            node_route,
            has_server_credential,
            billing_context_builder,
            catalog_service_slug,
            attested_delegated_credentials,
            lease.clone(),
        );
        // Preserve uncertain outcomes so approval redemption cannot replay
        // a dispatched call after capacity-lease loss.
        if managed {
            return execution.await;
        }
        let mut outcome = hold_tool_capacity(lease, execution).await?;
        if super::assistant_everyday::checks::active() {
            return Ok(outcome);
        }
        if let McpToolExecutionOutcome::Response(response) = &mut outcome
            && let Some(status @ (400 | 403 | 404 | 409 | 422)) = response.wire_downstream_status()
            && response.body_error.is_none()
            && !response.has_html_error_page()
        {
            let hint = github::hint(catalog_service_slug, endpoint, status).or_else(|| {
                if matches!(status, 403 | 404)
                    && exec_ctx.assistant_chat.is_some_and(|chat| !chat.guest)
                {
                    github_access_hint(catalog_service_slug, &endpoint.path)
                } else {
                    None
                }
            });
            if let Some(hint) = hint {
                response.text.insert_str(0, hint);
            }
        }
        if sheets
            && let McpToolExecutionOutcome::Response(response) = &mut outcome
            && response.status == 400
            && !response.is_policy_refusal()
        {
            if response.has_html_error_page() {
                response.html_error_page = true;
                response.text.clear();
            } else {
                (response.text, response.provider_detail) =
                    super::google_workspace::sheets_bad_request(&response.text);
            }
        }
        projection.apply(&mut outcome)?;
        if let (Some(slug), McpToolExecutionOutcome::Response(response)) =
            (&wiki_slug, &mut outcome)
            && matches!(response.origin, ToolResponseOrigin::Downstream)
            && response.body_error.is_none()
        {
            (response.status, response.text) = super::lark_wiki::response(
                response.status,
                &response.text,
                slug,
                exec_ctx.assistant_chat,
                &config.frontend_url,
            );
        }
        if let (Some(source), Some(arguments), McpToolExecutionOutcome::Response(response)) =
            (resource_source, resource_arguments, &mut outcome)
            && (200..300).contains(&response.status)
        {
            let candidates = super::resource_adapter::candidates(&arguments, &response.text);
            response.resources = Some(Box::new(super::resource_adapter::ResourceRead {
                source,
                arguments,
                candidates,
            }));
        }
        Ok(outcome)
    })
}

// A 404 can hide a private repository or simply mean the file or ref is absent.
// Preserve the provider detail and never infer which permissions were granted.
fn github_access_hint(slug: Option<&str>, path: &str) -> Option<&'static str> {
    if !matches!(
        path,
        "/repos/{owner}/{repo}/git/ref/{ref}"
            | "/repos/{owner}/{repo}/git/refs"
            | super::catalog_spec_registry::GITHUB_CONTENTS
            | "/repos/{owner}/{repo}/pulls"
    ) {
        return None;
    }
    match slug {
        Some("api-github") => Some(
            "Check the repository, resource and selected account. If access is missing, manage scopes on this GitHub connection. Public writes need public_repo and private repositories need repo.\n",
        ),
        Some("api-github-pat") => Some(
            "Check the repository and resource. For a fine-grained PAT, check repository selection and Contents access (write for branches and commits) or Pull requests access (write to open a PR). For a classic PAT, check public_repo or repo.\n",
        ),
        _ => None,
    }
}

async fn hold_tool_capacity(
    lease: Option<super::service_concurrency_service::Lease>,
    execution: futures::future::BoxFuture<'_, AppResult<McpToolExecutionOutcome>>,
) -> AppResult<McpToolExecutionOutcome> {
    let Some(lease) = lease else {
        return execution.await;
    };
    let mut outcome = lease.run(execution).await?;
    if let McpToolExecutionOutcome::Response(response) = &mut outcome {
        response.concurrency = Some(lease);
    }
    Ok(outcome)
}

#[allow(clippy::too_many_arguments)]
fn execute_tool_resolved_boxed<'a>(
    redirects: proxy_service::Redirects,
    db: &'a mongodb::Database,
    encryption_keys: &'a std::sync::Arc<EncryptionKeys>,
    node_ws_manager: &'a std::sync::Arc<NodeWsManager>,
    billing: &'a std::sync::Arc<crate::services::billing::BillingService>,
    user_id: &'a str,
    billing_principal_user_id: &'a str,
    service: &'a McpToolService,
    endpoint: &'a McpToolEndpoint,
    prepared: PreparedProxyCall,
    jwt_keys: &'a crate::crypto::jwt::JwtKeys,
    config: &'a crate::config::AppConfig,
    connection_expiry_notifier: &'a crate::services::connection_expiry_service::ConnectionExpiryNotifier,
    token_exchange_cache: &'a crate::services::provider_token_exchange_service::TokenExchangeCache,
    cloud_response_cache: &'a crate::services::cloud_response_cache::CloudResponseCache,
    exec_ctx: &'a McpExecContext<'a>,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    target: proxy_service::ProxyTarget,
    node_route: Option<node_routing_service::NodeRoute>,
    has_server_credential: bool,
    billing_context_builder: McpBillingRouteContextBuilder,
    catalog_service_slug: Option<&'a str>,
    attested_delegated_credentials: Option<Vec<super::delegation_service::DelegatedCredential>>,
    service_lease: Option<super::service_concurrency_service::Lease>,
) -> futures::future::BoxFuture<'a, AppResult<McpToolExecutionOutcome>> {
    Box::pin(execute_tool_resolved_inner(
        redirects,
        db,
        encryption_keys,
        node_ws_manager,
        billing,
        user_id,
        billing_principal_user_id,
        service,
        endpoint,
        prepared,
        jwt_keys,
        config,
        connection_expiry_notifier,
        token_exchange_cache,
        cloud_response_cache,
        exec_ctx,
        billing_egress_permit,
        target,
        node_route,
        has_server_credential,
        billing_context_builder,
        catalog_service_slug,
        attested_delegated_credentials,
        service_lease,
    ))
}

/// Keep the one-use decision available until this exact request is funded.
pub(crate) async fn fund_action(
    db: &mongodb::Database,
    billing: &super::billing::BillingService,
    billing_ctx: &super::billing::BillingRouteContext,
    assistant_chat: Option<&super::assistant_acknowledgement_service::ChatAuthority>,
    funded_action: Option<super::assistant_acknowledgement_service::FundedAction>,
) -> AppResult<super::billing::MeteredProxyContext> {
    let metered = box_mcp_forwarding(|| billing.open(billing_ctx))
        .await?
        .with_hold_lease(db);
    if let Some(action) = funded_action {
        let consumed = match (assistant_chat, billing_ctx.workspace.as_ref()) {
            (Some(chat), Some(_)) => Box::pin(action.consume(db, chat)).await,
            _ => Err(AppError::AssistantTurnRequired),
        };
        if let Err(error) = consumed {
            billing
                .reject_before_send(&metered, "assistant_authority_changed", false)
                .await?;
            return Err(error);
        }
    }
    Ok(metered)
}

// Keep forwarding-only temporaries off the authorization/acknowledgement stack.
// Invoke the constructor outside the caller's poll frame before boxing.
fn box_mcp_forwarding<'a, F>(make: impl FnOnce() -> F) -> futures::future::BoxFuture<'a, F::Output>
where
    F: std::future::Future + Send + 'a,
{
    Box::pin(make())
}

fn forward_with_capacity<'a, F>(
    lease: Option<super::service_concurrency_service::Lease>,
    make: impl FnOnce() -> F,
) -> futures::future::BoxFuture<'a, AppResult<McpToolExecutionOutcome>>
where
    F: std::future::Future<Output = AppResult<McpToolExecutionOutcome>> + Send + 'a,
{
    // Mark before constructing any adapter future, including early returns,
    // protocol-specific forwarding and workers that outlive this request.
    super::mcp_programs::dispatching();
    Box::pin(hold_tool_capacity(lease, box_mcp_forwarding(make)))
}

/// Preserve ordinary error mapping outside programs. Only use where the
/// transport has excluded dispatch for every attempt, including fallbacks.
fn pre_dispatch_error(error: AppError) -> AppResult<McpToolExecutionOutcome> {
    if super::service_tool_outcome::program_active() {
        Ok(McpToolExecutionOutcome::ProgramPreDispatchError(error))
    } else {
        Err(error)
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_tool_resolved_inner(
    redirects: proxy_service::Redirects,
    db: &mongodb::Database,
    encryption_keys: &std::sync::Arc<EncryptionKeys>,
    node_ws_manager: &std::sync::Arc<NodeWsManager>,
    billing: &std::sync::Arc<crate::services::billing::BillingService>,
    user_id: &str,
    billing_principal_user_id: &str,
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
    mut prepared: PreparedProxyCall,
    jwt_keys: &crate::crypto::jwt::JwtKeys,
    config: &crate::config::AppConfig,
    connection_expiry_notifier: &crate::services::connection_expiry_service::ConnectionExpiryNotifier,
    token_exchange_cache: &crate::services::provider_token_exchange_service::TokenExchangeCache,
    cloud_response_cache: &crate::services::cloud_response_cache::CloudResponseCache,
    exec_ctx: &McpExecContext<'_>,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    mut target: proxy_service::ProxyTarget,
    node_route: Option<node_routing_service::NodeRoute>,
    has_server_credential: bool,
    billing_context_builder: McpBillingRouteContextBuilder,
    catalog_service_slug: Option<&str>,
    attested_delegated_credentials: Option<Vec<super::delegation_service::DelegatedCredential>>,
    service_lease: Option<super::service_concurrency_service::Lease>,
) -> AppResult<McpToolExecutionOutcome> {
    let response_body_limit = if super::lark_wiki::matches(catalog_service_slug, service, endpoint)
    {
        Some(
            exec_ctx
                .response_body_limit
                .unwrap_or(256 * 1024)
                .min(256 * 1024),
        )
    } else {
        exec_ctx.response_body_limit
    };
    if super::lark_base_attachment_read::candidate(endpoint)
        && (prepared.operation.base_attachment_read.is_none()
            || !exec_ctx.attachment_owner_key
            || exec_ctx.assistant_chat.is_none()
            || node_route.is_some()
            || attested_delegated_credentials.is_some()
            || prepared.async_submission.is_some()
            || prepared.async_continuation.is_some()
            || target.execution_permission.is_some())
    {
        return Err(super::lark_base_attachment_read::forbidden());
    }
    if super::lark_im_tool::kind(endpoint) == Some(super::lark_im_tool::Kind::Image)
        && (prepared.async_submission.is_some() || prepared.async_continuation.is_some())
    {
        return Err(AppError::BadRequest(
            "Message image uploads require hosted MCP execution".into(),
        ));
    }
    if (super::lark_attachment_tool::is_attachment_operation(endpoint)
        || prepared.operation.attachment_binding.is_some())
        && prepared.operation.managed_base.is_none()
    {
        let binding = prepared
            .operation
            .attachment_binding
            .as_ref()
            .ok_or_else(|| {
                super::lark_attachment_tool::eligibility::Reason::LiveExecutionRequired.error()
            })?;
        if !super::lark_attachment_tool::binding_matches(binding, user_id, exec_ctx.api_key_id) {
            return Err(super::lark_attachment_tool::eligibility::Reason::BindingChanged.error());
        }
        if prepared.async_submission.is_some() || prepared.async_continuation.is_some() {
            return Err(super::lark_attachment_tool::eligibility::Reason::AsyncUnsupported.error());
        }
        if binding.is_raw()
            && (!exec_ctx.attachment_owner_key
                || node_route.is_some()
                || attested_delegated_credentials.is_some())
        {
            return Err(super::lark_attachment_tool::refused());
        }
        if binding.scope_json().is_some()
            && proxy_service::credential_header_name(&target)
                .is_some_and(|name| name.eq_ignore_ascii_case("content-type"))
        {
            return Err(AppError::ApiKeyScopeForbidden(
                "The credential conflicts with the scoped upload content type".into(),
            ));
        }
        super::lark_attachment_tool::validate_binding(db, service, endpoint, binding).await?;
    }
    if let Some(publication) = &prepared.operation.image_publication
        && (exec_ctx.api_key_id != Some(publication.chat.api_key_id.as_str())
            || publication.chat.user_id != user_id
            || node_route.is_some()
            || prepared.async_submission.is_some()
            || prepared.async_continuation.is_some())
    {
        return Err(super::image_publication::refused(
            "live_hosted_chat_required",
        ));
    }
    if let Some(base) = &prepared.operation.managed_base {
        use super::lark_attachment_tool::eligibility::Reason;
        if base.chat.user_id != user_id
            || exec_ctx.api_key_id != Some(base.chat.api_key_id.as_str())
        {
            return Err(Reason::BindingChanged.error());
        }
        if prepared.async_submission.is_some() || prepared.async_continuation.is_some() {
            return Err(Reason::AsyncUnsupported.error());
        }
        if node_route.is_some() {
            return Err(Reason::HostedRequired.error());
        }
    }
    super::org_agent_service::authorize_service_with_access(
        db,
        user_id,
        exec_ctx.agent_owner,
        Some(&service.service_id),
        exec_ctx.org_agent_access,
    )
    .await?;
    if let Some(scopes) = exec_ctx.operation_scopes {
        prepared.authorize_agent_operations(scopes, service, endpoint)?;
        if super::agent_operation_scope_service::is_scoped(
            scopes,
            &service.service_id,
            super::agent_operation_scope_service::mcp_catalog_id(service),
        ) {
            super::agent_operation_scope_service::validate_target(
                &target,
                prepared.method().as_str(),
            )?;
        }
    }
    if exec_ctx.assistant_chat.is_some_and(|chat| chat.guest) {
        super::agent_operation_scope_service::validate_target(&target, prepared.method().as_str())?;
    }
    use crate::models::service_account::{COLLECTION_NAME as SERVICE_ACCOUNTS, ServiceAccount};
    use crate::models::user::{COLLECTION_NAME as USERS, User};
    use crate::services::node_ws_manager::{NodeProxyRequest, ProxyResponseType};
    use crate::services::{delegation_service, identity_service, node_service};

    let mut destination_audit = super::destination_routing::DestinationAudit::new(
        db,
        super::audit_service::AuditActor {
            user_id: user_id.into(),
            api_key_id: exec_ctx.api_key_id.map(str::to_string),
            api_key_name: None,
            ip_address: None,
            user_agent: None,
        },
        &target,
    );
    prepared.validate_destination(&target)?;
    // A response from a custom destination or a node cannot lower risk.
    let github_origin = matches!(catalog_service_slug, Some("api-github" | "api-github-pat"))
        && github::job_log::api_origin(&target.base_url)
        && target.target_id.is_none()
        && node_route.is_none();
    if !github_origin {
        if prepared.operation.git_branch_read {
            return Err(AppError::BadRequest(
                "GitHub branch information is unavailable.".into(),
            ));
        }
        if let Some(update) = prepared.git_ref_update() {
            update.status = github::Branch::Unverified;
        }
    }
    // A generic or differently named mounted operation has no branch lookup.
    if prepared.method == reqwest::Method::PATCH
        && matches!(catalog_service_slug, Some("api-github" | "api-github-pat"))
        && super::catalog_spec_registry::matched_template(
            "api-github",
            "PATCH",
            &prepared.canonical_path()?,
        ) == Some(super::catalog_spec_registry::GITHUB_REFS)
        && prepared.operation.git_ref.is_none()
    {
        github::validate_ref_body(
            prepared.query(),
            prepared.body.as_deref().unwrap_or_default(),
        )?;
        prepared.approval_metadata.destructive = true;
    }
    if prepared.operation.job_log.is_some() {
        if !github::job_log::enabled(endpoint)
            || !matches!(catalog_service_slug, Some("api-github" | "api-github-pat"))
            || !github::job_log::api_origin(&target.base_url)
            || target.target_id.is_some()
            || prepared.is_generic_proxy_endpoint
            || prepared.method != reqwest::Method::GET
            || prepared.query.is_some()
            || producer_operation_generation(service, endpoint).is_none()
        {
            return Err(github::job_log::refused());
        }
        Box::pin(super::lark_attachment_tool::validate_contract(
            db, service, endpoint,
        ))
        .await
        .map_err(|_| github::job_log::refused())?;
    }
    let assistant_chat = if let Some(chat) = exec_ctx.assistant_chat {
        Some(chat.clone())
    } else {
        super::assistant_acknowledgement_service::chat_for_key_version(
            db,
            user_id,
            exec_ctx.api_key_id,
            0,
            None,
        )
        .await?
    };
    use super::channel_guest_access::guest_tools;
    let channel_guest_sheets = if let Some(chat) = assistant_chat
        .as_ref()
        .filter(|chat| chat.channel_guest.is_some())
    {
        let McpToolSource::UserManaged {
            user_service_id,
            catalog_service_id: Some(_),
            ..
        } = &service.source
        else {
            return Err(super::channel_guest_access::policy::denied());
        };
        if node_route.is_some()
            || !has_server_credential
            || prepared.is_generic_proxy_endpoint
            || prepared.carries_method_override()
            || prepared.async_submission.is_some()
            || prepared.async_continuation.is_some()
            || !prepared.parameter_headers.is_empty()
            || !prepared.server_owned_headers.is_empty()
            || !service
                .durable_endpoint_metadata
                .get(&endpoint.endpoint_id)
                .is_some_and(|metadata| metadata.catalog_contract)
        {
            return Err(super::channel_guest_access::policy::denied());
        }
        let path = prepared.canonical_path()?;
        let mut authorized = guest_tools::authorize_sheets(
            db,
            chat,
            guest_tools::SheetsRequest {
                catalog_slug: catalog_service_slug,
                connection_id: Some(user_service_id),
                target: &target,
                method: &prepared.method,
                path: &path,
                query: prepared.query.as_deref(),
                body: prepared.body.as_deref().unwrap_or_default(),
                content_type: prepared.body_content_type.as_deref(),
            },
        )
        .await?;
        if guest_tools::sheets_endpoint_action(endpoint) != Some(authorized.action) {
            return Err(super::channel_guest_access::policy::denied());
        }
        authorized.approval = Some(
            *prepared
                .channel_guest_approval
                .take()
                .ok_or_else(super::channel_guest_access::policy::denied)?,
        );
        Some((chat.clone(), authorized))
    } else {
        None
    };
    let mut assistant_admission = None;
    let mut submission_binding = None;
    let mut funded_action = None;
    let mut assistant_auto = None;
    let facts = prepared.action_facts();
    let deferred = prepared.service_approval.take();
    let approval_deferred = deferred.is_some();
    if let Some(chat) = assistant_chat.as_ref()
        && let McpToolSource::UserManaged {
            user_service_id,
            effective_owner_id,
            ..
        } = &service.source
    {
        super::assistant_service_execution::verify_mcp_resolved(
            db,
            encryption_keys,
            chat,
            user_service_id,
            &target,
            prepared.method.as_str(),
            &prepared.path,
            prepared.async_continuation.as_ref(),
        )
        .await?;
        let mut operation = super::assistant_service_execution::http_operation(
            &target,
            prepared.method.as_str(),
            &prepared.path,
            prepared.query.as_deref(),
            prepared.body.as_deref().unwrap_or_default(),
        );
        super::assistant_service_execution::bind_headers(
            &mut operation,
            &prepared.parameter_headers,
        );
        operation["endpoint_id"] = serde_json::json!(endpoint.endpoint_id);
        operation["endpoint_contract"] = serde_json::json!(endpoint_contract_digest(endpoint));
        if prepared.attachment_policy_floor()
            && let Some(mut attachment) =
                prepared.attachment_confirmation_arguments(endpoint, &serde_json::json!({}))
        {
            attachment
                .as_object_mut()
                .expect("attachment arguments")
                .remove("acknowledgement_id");
            operation["attachment_upload"] = attachment;
        }
        if let Some(publication) = &prepared.operation.image_publication {
            operation["image_publication"] = publication.binding();
            if let Some(review) = publication.review() {
                operation["image_publication_review"] = serde_json::to_value(review)
                    .map_err(|_| AppError::Internal("Invalid publication review".into()))?;
            }
        }
        if endpoint.async_operation.is_some() {
            operation["async_contract"] = serde_json::json!(
                super::assistant_service_execution::async_contract_binding(service, endpoint)?
            );
        }
        let display = super::assistant_card_text::service_action(
            service,
            endpoint,
            &prepared.path,
            catalog_service_slug,
        );
        let summary = super::cma_operation::control_confirmation(
            catalog_service_slug,
            prepared.method.as_str(),
            &endpoint.path,
            prepared
                .body
                .as_deref()
                .and_then(|body| std::str::from_utf8(body).ok()),
        )
        .map(str::to_owned)
        .or_else(|| {
            prepared
                .confirmation_summary(endpoint, &serde_json::json!({}))
                .map(|review| {
                    format!(
                        "{} {review} on {}",
                        prepared.method(),
                        super::assistant_card_text::label(&service.service_name)
                    )
                })
        })
        .unwrap_or_else(|| {
            if chat.guild.is_some() {
                super::assistant_card_text::summary(&display)
            } else {
                format!(
                    "{} {} on {}",
                    prepared.method(),
                    super::assistant_card_text::operation(&endpoint.name),
                    super::assistant_card_text::label(&service.service_name)
                )
            }
        });
        let semantic_input = if prepared.operation.attachment_binding.is_some() {
            prepared.scope_input()
        } else {
            (
                prepared.body.as_deref().unwrap_or_default(),
                Some("application/json"),
            )
        };
        let (decision, action) = super::assistant_acknowledgement_service::FundedAction::prepare(
            chat,
            Box::pin(async {
                let decision = if let Some(authority) = prepared.async_continuation.as_ref() {
                    authority
                        .admit(db, chat, user_service_id, &target, &operation)
                        .await?
                } else {
                    super::assistant_service_execution::check_mcp(
                        db,
                        node_ws_manager,
                        chat,
                        user_service_id,
                        effective_owner_id,
                        &operation,
                        facts,
                        prepared.acknowledgement_id.as_deref(),
                        &summary,
                        &target,
                        Some(semantic_input),
                        prepared.resource_source.is_some(),
                        &display,
                        (jwt_keys, config),
                    )
                    .await?
                };
                Ok(decision)
            }),
        )
        .await?;
        funded_action = action;
        assistant_auto = decision.automatic;
        if let Some(refusal) = decision.refusal {
            return Ok(McpToolExecutionOutcome::Response(
                ToolResponse::policy_refusal(refusal),
            ));
        }
        let supervisor_permit = if let Some(wait) = deferred {
            let effect = if node_route.is_none()
                && prepared.operation.managed_base.is_none()
                && prepared.operation.attachment_binding.is_none()
                && prepared.async_submission.is_none()
                && prepared.async_continuation.is_none()
                && prepared.server_owned_headers.is_empty()
            {
                super::supervisor_write::effect(
                    catalog_service_slug.unwrap_or_default(),
                    prepared.method.as_str(),
                    &prepared.path,
                    prepared.query(),
                    prepared.body.as_deref().unwrap_or_default(),
                    !prepared.parameter_headers.is_empty(),
                )
            } else {
                None
            };
            match wait(effect, target.base_url.clone()).await {
                Ok(permit) => permit,
                Err(message) => {
                    return Ok(McpToolExecutionOutcome::Response(
                        ToolResponse::policy_refusal(message),
                    ));
                }
            }
        } else {
            None
        };
        if target
            .execution_request
            .as_ref()
            .is_some_and(|c| c.supervisor().is_some())
            && supervisor_permit.is_none()
        {
            return Err(AppError::Forbidden(
                "The independent original-chat write decision is required".into(),
            ));
        }
        if supervisor_permit.is_some() && decision.admission.is_none() {
            return Err(AppError::Forbidden(
                "Exact write admission is unavailable".into(),
            ));
        }
        if let Some(mut admission) = decision.admission {
            admission.bind_supervisor(supervisor_permit);
            if let Some(watch) = prepared.async_submission.as_deref() {
                submission_binding =
                    Some(admission.bind_async_submission(db, watch, &target).await?);
            }
            admission
                .materialize_http(
                    db,
                    encryption_keys,
                    &mut target,
                    prepared.method.as_str(),
                    &prepared.path,
                    &super::assistant_service_execution::HttpProjection::default(),
                )
                .await?;
            admission
                .revalidate(db, user_service_id, Some(&target))
                .await?;
            assistant_admission = Some(admission);
        }
    } else if approval_deferred {
        return Err(AppError::Forbidden(
            "Assistant service approval requires a chat connection".into(),
        ));
    }

    target.require_credential_materialized()?;
    let caller_bearer = Box::pin(proxy_service::admit_caller_bearer(
        db,
        exec_ctx.actor_user_id.unwrap_or(user_id),
        billing_context_builder.user_service_id.as_deref(),
        &target,
        node_route.as_ref(),
        exec_ctx.caller_token,
        &prepared.server_owned_headers,
    ))
    .await?;
    let deferred_lease = if approval_deferred {
        super::service_concurrency_service::acquire(
            db,
            &target.service,
            exec_ctx.actor_user_id.unwrap_or(user_id),
        )
        .await?
    } else {
        None
    };
    let managed = proxy_service::protocol::managed_executor(&target).is_some();
    let service_lease = service_lease.or_else(|| deferred_lease.clone());
    let capacity = deferred_lease.filter(|_| !managed);
    forward_with_capacity(capacity, move || async move {
        // Like ? for checks that precede every possible send. Keep ordinary
        // errors (including any new unclassified failure) fail-closed.
        macro_rules! before_send {
            ($check:expr) => {
                match $check {
                    Ok(value) => value,
                    Err(error) => return pre_dispatch_error(error),
                }
            };
        }

        if let Some(permit) = &target.execution_permission {
            let mut headers = axum::http::HeaderMap::new();
            for (name, value) in &prepared.parameter_headers {
                headers.insert(before_send!(axum::http::HeaderName::from_bytes(name.as_bytes()).map_err(|_| AppError::BadRequest("Invalid header".into()))),
                    before_send!(axum::http::HeaderValue::from_str(value).map_err(|_| AppError::BadRequest("Invalid header".into()))));
            }
            if let Some(content_type) = &prepared.body_content_type {
                headers.insert(axum::http::header::CONTENT_TYPE, before_send!(content_type.parse().map_err(|_| AppError::BadRequest("Invalid content type".into()))));
            }
            before_send!(permit.validate_prepared_headers(&headers));
        }
        let PreparedProxyCall {
            service_approval: _,
            channel_guest_approval: _,
            operation: published::Prepared { managed_base, base_attachment_read, image_publication, attachment_binding, job_log, .. },
            resource_source: _,
            automatic_receipt,
            async_submission,
            async_continuation: _,
            acknowledgement_id: _,
            endpoint_target: _,
            method,
            path,
            literal_path: _,
            query,
            parameter_headers,
            mut server_owned_headers,
            mut body,
            mut body_content_type,
            is_generic_proxy_endpoint,
            approval_metadata: _,
        } = prepared;

        // Only a persisted CMA task watch can detach after the durable receipt.
        // Ordinary proxy/streaming calls keep their existing full-body behavior.
        let cma_receipt_agent = (catalog_service_slug == Some("cma")
            && async_submission.is_some()
            && endpoint.method == "POST"
            && endpoint.path == "/api/v2/agents/{agent_id}/responses"
            && method == reqwest::Method::POST
            && endpoint.async_operation.as_ref().is_some_and(|contract|
                contract.presentation == Some(crate::models::async_service_operation::CmaOperationKind::Response)))
            .then(|| super::cma_operation::submission::agent_from_path(&path))
            .flatten();

        if let Err(error) = published::prepare_send(db,service,endpoint,&mut body,&mut body_content_type).await {
            // Image materialization only fetches and decodes input.
            return pre_dispatch_error(error);
        }

        before_send!(proxy_service::validate_protocol_request(
            &target,
            &method,
            &path,
            query.as_deref(),
            body.as_deref(),
            node_route.is_some(),
        ));

        // Build identity headers if configured on the service (CR-8)
        let mut identity_headers = crate::models::default_request_header::SecretHeaders::default();
        if target.service.identity_propagation_mode != "none" {
            // Resolve the propagation principal — a human user OR a service account.
            // MCP tool calls are reachable by SA tokens (authenticate_mcp accepts
            // `claims.sa` and uses the SA id), and an SA has no users doc; without this
            // fallback the identity token would never be emitted for an SA on this path.
            // Some exact approvals resolve the owner's connection for an SA.
            // Keep the assertion bound to its authenticated actor when opted in.
            let subject = if target.service.identity_include_principal
                && matches!(target.service.identity_propagation_mode.as_str(), "jwt" | "both")
            {
                exec_ctx.actor_user_id.unwrap_or(user_id)
            } else {
                user_id
            };
            let principal: Option<identity_service::Principal> = match before_send!(db
                .collection::<User>(USERS)
                .find_one(doc! { "_id": subject })
                .await.map_err(AppError::from))
            {
                Some(user) => Some(identity_service::Principal::from(&user)),
                None => before_send!(db
                    .collection::<ServiceAccount>(SERVICE_ACCOUNTS)
                    .find_one(doc! { "_id": subject })
                    .await.map_err(AppError::from))
                    .as_ref()
                    .map(identity_service::Principal::from),
            };

            if let Some(ref principal) = principal {
                if matches!(
                    target.service.identity_propagation_mode.as_str(),
                    "headers" | "both"
                ) {
                    identity_headers =
                        identity_service::build_identity_headers(principal, &target.service);
                }

                if matches!(
                    target.service.identity_propagation_mode.as_str(),
                    "jwt" | "both"
                ) {
                    match identity_service::generate_destination_identity_assertion(
                        jwt_keys,
                        config,
                        principal,
                        &exec_ctx.principal,
                        &target,
                        billing_context_builder.user_service_id.as_deref(),
                        node_route.as_ref(),
                        db,
                    )
                    .await
                    {
                        Ok(assertion) => {
                            identity_headers.push_secret(("X-NyxID-Identity-Token".to_string(), assertion));
                        }
                        Err(e) => {
                            tracing::warn!(
                                service_id = %service.service_id,
                                error = %e,
                                "Failed to generate identity assertion for MCP tool"
                            );
                        }
                    }
                }
            }

            match crate::services::rbac_helpers::resolve_user_rbac(db, user_id).await {
                Ok(rbac) => {
                    if !rbac.role_slugs.is_empty() {
                        identity_headers
                            .push(("X-NyxID-User-Roles".to_string(), rbac.role_slugs.join(",")));
                    }
                    if !rbac.permissions.is_empty() {
                        identity_headers.push((
                            "X-NyxID-User-Permissions".to_string(),
                            rbac.permissions.join(","),
                        ));
                    }
                    if !rbac.group_slugs.is_empty() {
                        identity_headers.push((
                            "X-NyxID-User-Groups".to_string(),
                            rbac.group_slugs.join(","),
                        ));
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        user_id = %user_id,
                        error = %e,
                        "Failed to resolve RBAC for delegation headers"
                    );
                }
            }
        }

        // Build before the direct/node split, exactly as the REST proxy does.
        if target.service.inject_delegation_token {
            // See the REST proxy: delegated tokens cannot carry operation limits.
            if exec_ctx.assistant_chat.is_some_and(|chat| chat.guest) || exec_ctx
                .operation_scopes
                .is_some_and(|scopes| !scopes.is_empty())
            {
                return pre_dispatch_error(AppError::ApiKeyScopeForbidden(
                    "Services that receive a delegation token are unavailable to guests or operation-scoped keys"
                        .into(),
                ));
            }
            let subject = before_send!(uuid::Uuid::parse_str(user_id)
                .map_err(|_| AppError::Internal("Invalid authenticated MCP subject".into())));
            match identity_service::generate_proxy_delegation_token(
                jwt_keys,
                config,
                &subject,
                &target.service.delegation_token_scope,
                &target.service.slug,
                catalog_service_slug,
                Some(&exec_ctx.delegation_restrictions),
            ) {
                Ok(token) => identity_headers.push_secret(("X-NyxID-Delegation-Token".into(), token)),
                Err(_) => tracing::warn!(service_id = %service.service_id,
                    "Failed to generate delegation token for MCP tool"),
            }
        }

        identity_headers.extend(parameter_headers);

        // Resolve legacy delegation or the guarded automatic no-auth exception.
        // When a node route exists, swallow errors -- the node agent may inject
        // the credential locally, matching proxy.rs:891 behavior.
        // Exact redemption supplies the same vector whose metadata authority
        // was checked after materialization. Re-resolving here would reopen it.
        let delegated = if let Some(credentials) = attested_delegated_credentials {
            credentials
        } else { match &service.source {
            McpToolSource::UserManaged {
                user_service_id,
                catalog_service_id: Some(catalog_service_id),
                effective_owner_id,
                ..
            } if node_route.is_none() => {
                before_send!(delegation_service::resolve_optional_auto_provision_credentials(
                    db, encryption_keys, effective_owner_id, user_service_id,
                    catalog_service_id, &target, Some(connection_expiry_notifier),
                ).await)
            }
            McpToolSource::UserManaged { .. } | McpToolSource::Internal => Vec::new(),
            McpToolSource::Platform {
                downstream_service_id,
            } => {
                // This principal is resolved from authentication, just like REST's
                // AuthUser::proxy_resolution_user_id: a service account uses its
                // verified effective owner. It is not the later billing payer.
                let delegated_owner =
                    proxy_service::delegated_credential_owner(billing_principal_user_id, None);
                match delegation_service::resolve_delegated_credentials(
                    db,
                    encryption_keys,
                    delegated_owner,
                    downstream_service_id,
                    Some(connection_expiry_notifier),
                )
                .await
                {
                    Ok(creds) => creds,
                    Err(e) if node_route.is_some() => {
                        tracing::debug!(
                            service_id = %service.service_id,
                            error_code = e.error_code(),
                            "Server-side provider credentials unavailable; \
                             node agent will inject credentials"
                        );
                        vec![]
                    }
                    Err(e) => {
                        return pre_dispatch_error(delegation_service::dispatch_error(e));
                    }
                }
            }
        }};

        before_send!(proxy_service::validate_protocol_delegation(&target, &delegated));

        // Content-Type header
        let mut req_headers = if is_generic_proxy_endpoint {
            let mut h = reqwest::header::HeaderMap::new();
            if body.is_some() {
                h.insert(
                    reqwest::header::CONTENT_TYPE,
                    "application/json".parse().unwrap(),
                );
            }
            h
        } else {
            before_send!(build_downstream_request_headers(endpoint, body.is_some()))
        };
        if attachment_binding.is_some()
            || super::lark_im_tool::kind(endpoint) == Some(super::lark_im_tool::Kind::Image)
        {
            req_headers.insert(reqwest::header::CONTENT_TYPE,
                before_send!(body_content_type.as_deref().and_then(|s| s.parse().ok())
                .ok_or_else(super::lark_attachment_tool::refused)));
        }
        let dispatch_caller = super::service_dispatch_registry::DispatchCaller {
            actor_user_id: exec_ctx.actor_user_id.unwrap_or(user_id),
            resource_owner_id: match &service.source {
                McpToolSource::UserManaged { effective_owner_id, .. } => effective_owner_id,
                _ => user_id,
            },
            user_service_id: match &service.source {
                McpToolSource::UserManaged { user_service_id, .. } => Some(user_service_id),
                _ => None,
            },
        };
        let has_server_owned_headers = !server_owned_headers.is_empty();
        server_owned_headers.push(super::llm_usage_service::identity_encoding_header());

        let dispatch_admission = {
            before_send!(super::service_dispatch_registry::admit(db,encryption_keys,jwt_keys,config,&dispatch_caller,
                exec_ctx.org_agent_access.is_none()
                    && exec_ctx.actor_user_id.is_none_or(|actor| actor == user_id)
                    && exec_ctx.assistant_chat.is_none_or(|chat| !chat.guest && !super::assistant_service_execution::is_shared_chat(chat))
                    && match &service.source { McpToolSource::UserManaged { effective_owner_id, .. } => effective_owner_id == user_id, _ => true },
                &target,method.as_str(),&path,query.as_deref(),body.as_deref().unwrap_or_default(),|| {
                    let prepared_headers = proxy_service::prepare_delegated_request(&path, query.as_deref(), &delegated)?;
                    let initial = proxy_service::collect_forward_headers_with_defaults(&req_headers, &[target.catalog_headers(), target.user_service_default_headers.as_slice()]);
                    Ok(proxy_service::build_effective_outbound_headers(&target, initial, &identity_headers, &prepared_headers.delegated_headers, &server_owned_headers))
                },node_route.is_some()).await)
        };
        let auto_connected = billing_context_builder.auto_connected;
        let resource_owner_id = billing_context_builder.effective_owner_id.clone();
        let billing_ctx = before_send!(billing_context_builder
            .build(
                exec_ctx.org_agent_access,
                billing.as_ref(),
                user_id,
                billing_principal_user_id,
                exec_ctx.api_key_id,
                &target,
                node_route.as_ref(),
                has_server_credential,
                // Generic dispatch exists only for services without endpoint rows,
                // so it can never select an operation price.
                (!is_generic_proxy_endpoint).then_some(endpoint.name.as_str()),
            )
            .await);
        let billing_ctx = billing_ctx.with_assistant_payer(assistant_chat.as_ref());
        let mut billing_ctx = billing_ctx.with_assistant_provenance(
            assistant_chat.is_some(), false,
            super::llm_usage_service::model_execution(super::llm_usage_service::inference_service(&target.service), method.as_str(), &path, false),
        ).with_request_body(body.as_deref());
        if let Some(body) = body.as_deref() { billing_ctx.capture_requested_model(body); }
        if super::assistant_everyday::checks::active() &&
            (billing_ctx.service_platform_billable || billing_ctx.has_billable_layers()
             || billing_ctx.model_tariff.is_some() || proxy_service::protocol::managed_executor(&target).is_some()) {
            return pre_dispatch_error(super::assistant_everyday::checks::billable());
        }
        let attribution = exec_ctx.attribution.clone().unwrap_or_else(|| {
            super::service_insights_activity::RequestAttribution {
                actor: super::audit_service::AuditActor {
                    user_id: user_id.into(),
                    api_key_id: exec_ctx.api_key_id.map(str::to_owned),
                    api_key_name: None,
                    ip_address: None,
                    user_agent: None,
                },
                auth_kind: if exec_ctx.api_key_id.is_some() {
                    "api_key"
                } else {
                    "unknown"
                }
                .into(),
                oauth_client_id: None,
                acting_client_id: None,
                api_key_credential_id: None,
            }
        });
        let mut request_audit = super::service_insights_activity::RequestAudit::from_attribution(
            db,
            attribution,
            billing_ctx.user_service_id.as_deref(),
            &target.service.id,
            &resource_owner_id,
            &billing_ctx.billing_request_id,
            billing_ctx.credential_class,
        );
        let lark_fields = published::bind_fields(service,endpoint,catalog_service_slug,is_generic_proxy_endpoint);
        if managed_base.is_some() || attachment_binding.is_some() || lark_fields {
            request_audit.attachment_write();
        }
        request_audit.assistant(assistant_chat.as_ref());
        request_audit.business_service(assistant_chat.as_ref(), &target.service, auto_connected);
        if let Some(execute_managed) = proxy_service::protocol::managed_executor(&target) {

            if node_route.is_some() || !delegated.is_empty() || has_server_owned_headers {
                return pre_dispatch_error(AppError::BadRequest(
                    "This Telnyx platform operation requires direct managed execution".into(),
                ));
            }
            let managed_guard = before_send!(super::assistant_service_execution::OwnedHttpEgressGuard::for_managed(
                assistant_admission.as_ref(),
                None,
                db,
                encryption_keys.clone(),
                &target,
                (method.as_str(), &path),
                (&billing_ctx, &resource_owner_id, assistant_chat.as_ref()),
            )).after_funding(funded_action);
            destination_audit.dispatch();
            let managed = match box_mcp_forwarding(|| execute_managed(
                db,
                billing.clone(),
                billing_ctx,
                target,
                method.as_str(),
                &path,
                query.as_deref(),
                body.as_deref().unwrap_or_default(),
                service_lease,
                managed_guard,
            ))
            .await
            {
                Ok(response) => response,
                Err(super::telnyx_platform_service::ManagedExecutionError::OutcomeUnknown(error)) => {
                    return Ok(McpToolExecutionOutcome::ProviderOutcomeUnknown(error));
                }
                Err(super::telnyx_platform_service::ManagedExecutionError::Rejected(error)) => {
                    request_audit.admission_error(&error);
                    return pre_dispatch_error(error);
                }
            };
            destination_audit.complete(managed.status);
            request_audit.response(managed.status).await;
            if let (Some(chat), Some(admission)) =
                (assistant_chat.as_ref(), assistant_admission.as_ref())
            {
                if let Some(receipt) = &automatic_receipt {
                    receipt.record(db, chat).await;
                } else {
                    admission.receipt(db, chat, assistant_auto).await;
                }
            }
            return Ok(McpToolExecutionOutcome::Response(ToolResponse::execution_receipt(
                managed.status,
                String::from_utf8(managed.body.to_vec())
                    .map_err(|_| AppError::Internal("Invalid managed response encoding".into()))?,
            )));
        }
        let metered = match box_mcp_forwarding(|| fund_action(db,billing,&billing_ctx,assistant_chat.as_ref(),funded_action)).await {
            Ok(metered) => metered,
            Err(error) => {
                request_audit.admission_error(&error);
                return pre_dispatch_error(error);
            }
        };
        let request_len = body.as_ref().map(|body| body.len() as i64).unwrap_or(0);
        let node_file_chat = super::assistant_tool_files::eligible(assistant_chat.as_ref())
            .filter(|_| exec_ctx.attachment_owner_key && node_route.is_some());

        if let Some(read) = base_attachment_read.as_ref() {
            use super::lark_base_attachment_read as reader;
            return box_mcp_forwarding(|| async move {
                let admission = before_send!(assistant_admission.as_ref().ok_or_else(reader::forbidden));
                let chat = before_send!(assistant_chat.as_ref().ok_or_else(reader::forbidden));
                if !delegated.is_empty() || caller_bearer.is_some() || has_server_owned_headers {
                    return pre_dispatch_error(reader::forbidden());
                }
                let guard = reader::Guard {
                    db, keys: encryption_keys, admission, target: &target, chat, service,
                    endpoint, path: &path, query: query.as_deref(),
                };
                before_send!(billing.mark_forwarded(&metered).await);
                destination_audit.dispatch();
                let result = reader::execute(read, &guard, &reader::Transport {
                    tokens: token_exchange_cache, cache: cloud_response_cache, permit: billing_egress_permit,
                }).await;
                let status = result.as_ref().err().map_or(200, |error| error.status_code().as_u16());
                let usage = mcp_platform_usage_for_path(&[], request_len, &target.service, &path, status);
                billing.settle(&metered, usage, None, None).await?;
                destination_audit.complete(status);
                request_audit.response(status).await;
                let value = result?;
                if let Some(receipt) = &automatic_receipt {
                    receipt.record(db, chat).await;
                } else {
                    admission.receipt(db, chat, assistant_auto).await;
                }
                Ok(McpToolExecutionOutcome::Response(ToolResponse::execution_receipt(status, value.to_string())))
            }).await;
        }

        if let Some(publication) = image_publication.as_ref() {
            return box_mcp_forwarding(|| async move {
                let admission = before_send!(assistant_admission.as_ref()
                    .ok_or_else(|| super::image_publication::refused("admission_required")));
                let guard = super::image_publication::Guard {
                    db, keys: encryption_keys, admission, target: &target,
                    service, endpoint, prepared: publication, row: None,
                };
                let evidence = super::image_publication::transport::Evidence::new(billing, &metered);
                let transport = super::image_publication::transport::Transport {
                    target: &target, tokens: token_exchange_cache,
                    cache: cloud_response_cache, permit: billing_egress_permit,
                    evidence: &evidence,
                };
                let result = super::image_publication::execute(&guard, transport).await;
                let provider_effect = evidence.has_effect();
                if provider_effect {
                    destination_audit.dispatch();
                } else {
                    destination_audit.dismiss();
                    before_send!(billing.reject_before_send(
                        &metered, "image_publication_not_dispatched", false,
                    ).await);
                }
                let value = match result {
                    Ok(value) => value,
                    Err(error) => {
                        let status = error.status_code().as_u16();
                        if provider_effect {
                            let usage = mcp_platform_usage_for_path(
                                &[], request_len, &target.service, &path, status,
                            );
                            billing.settle(&metered, usage, None, None).await?;
                            destination_audit.complete(status);
                            request_audit.response(status).await;
                        } else {
                            request_audit.not_dispatched(status);
                            return pre_dispatch_error(error);
                        }
                        return Err(error);
                    }
                };
                let status = super::image_publication::result_status(
                    &publication.action, &value, provider_effect, evidence.status(),
                );
                request_audit.connector_outcome(
                    value["state"].as_str().unwrap_or("unavailable"),
                    value["stage"].as_str().unwrap_or("unavailable"),
                    value["verification"].as_str().unwrap_or("unavailable"),
                    provider_effect, evidence.status(),
                );
                let text = serde_json::to_vec(&value)
                    .map_err(|_| AppError::Internal("Invalid publication result".into()))?;
                if provider_effect {
                    let usage = mcp_platform_usage_for_path(
                        &text, request_len, &target.service, &path, status.audit,
                    );
                    billing.settle(&metered, usage, None, None).await?;
                    destination_audit.complete(status.audit);
                    request_audit.response(status.audit).await;
                } else {
                    request_audit.not_dispatched(status.tool);
                }
                if let Some(chat) = assistant_chat.as_ref() {
                    if let Some(receipt) = &automatic_receipt {
                        receipt.record(db, chat).await;
                    } else {
                        admission.receipt(db, chat, assistant_auto).await;
                    }
                }
                let mut response = tool_response(status.tool, Some("application/json"), &text);
                // A local receipt and a confirmed creation are authoritative
                // even if the last wire response was a failed verification GET.
                response.raw_downstream_status = evidence.status();
                if publication.action == "publish"
                    && matches!(value["state"].as_str(), Some("unknown" | "dispatching"))
                {
                    response.origin = ToolResponseOrigin::PublicationUnconfirmed;
                } else if !provider_effect || value["state"] == "created" {
                    response.origin = ToolResponseOrigin::PublicationReceipt;
                }
                Ok(McpToolExecutionOutcome::Response(response))
            }).await;
        }
        if let Some(base)=managed_base.as_ref() {
            return box_mcp_forwarding(|| async move {
            let admission=before_send!(assistant_admission.as_ref().ok_or_else(|| super::lark_attachment_tool::eligibility::Reason::NotLive.error()));
            let guard=before_send!(super::assistant_service_execution::LarkManagedGuard::new(db,encryption_keys,admission,
                &target,service,endpoint,base,&path,body.as_deref().unwrap_or_default()));
            before_send!(guard.revalidate().await);
            before_send!(billing.mark_forwarded(&metered).await);
            destination_audit.dispatch();
            let result=super::lark_base_writes::execute(db,encryption_keys,base,&guard,
                super::lark_base_writes::transport::Transport {
                    target:&target,tokens:token_exchange_cache,cache:cloud_response_cache,
                    permit:billing_egress_permit,identity:identity_headers,delegated,caller:caller_bearer,
                }).await;
            let (status,text)=match result {
                Ok(value)=>(200,serde_json::to_string(&value).map_err(|_|AppError::Internal("Invalid Base result".into()))?),
                Err(failure)=>{
                    use super::lark_base_writes::RunError;
                    let (RunError::BeforeWrite(error) | RunError::NotSent(error) | RunError::Refused(_, error) | RunError::Other(error)) = &failure;
                    super::lark_attachment_tool::diagnostics::error(error);
                    let settlement = billing.settle(&metered,mcp_platform_usage_for_path(&[],request_len,&target.service,&path,409),None,None).await;
                    return match failure {
                        RunError::BeforeWrite(error) => {
                            before_send!(settlement);
                            pre_dispatch_error(error)
                        }
                        RunError::Refused(status, error) => {
                            settlement?;
                            Ok(ToolResponse::lark_refusal(status, error))
                        }
                        RunError::NotSent(error) | RunError::Other(error) => {
                            settlement?;
                            Err(error)
                        }
                    };
                }
            };
            billing.settle(&metered,mcp_platform_usage_for_path(text.as_bytes(),request_len,&target.service,&path,status),None,None).await?;
            destination_audit.complete(status);
            request_audit.response(status).await;
            if let Some(chat)=assistant_chat.as_ref() {
                if let Some(receipt)=&automatic_receipt {receipt.record(db,chat).await;}
                else {admission.receipt(db,chat,assistant_auto).await;}
            }
            Ok(McpToolExecutionOutcome::Response(tool_response(status,Some("application/json"),text.as_bytes())))
            }).await;
        }

        // -------------------------------------------------------------------
        // Route through node when a node route exists (primary + fallbacks).
        // Always attempt all nodes regardless of primary connection state --
        // send_proxy_request returns NodeOffline for disconnected nodes, then
        // we try fallbacks. Only fall through to direct forward_request when
        // all nodes fail AND the server holds a real credential.
        // -------------------------------------------------------------------
        if let Some(ref nr) = node_route {
            let method_str = method.to_string();

            let base_headers: crate::models::default_request_header::SecretHeaders = req_headers
                .iter()
                .filter_map(|(name, value)| {
                    value
                        .to_str()
                        .ok()
                        .map(|value| (name.to_string(), value.to_string()))
                })
                .collect::<Vec<_>>()
                .into();
            before_send!(super::destination_routing::validate_node_outbound_destination(
                &target,
                method.as_str(),
                &path,
                &delegated,
            ));
            let prepared = before_send!(proxy_service::prepare_node_request(
                &target,
                &path,
                query.as_deref(),
                base_headers,
                &identity_headers,
                &delegated,
                caller_bearer,
                &server_owned_headers,
            ));
            let node_request = NodeProxyRequest {
                target_id: target.target_id.clone(),
                request_id: uuid::Uuid::new_v4().to_string(),
                service_id: target.service.id.clone(),
                service_slug: target.service.slug.clone(),
                base_url: target.base_url.clone(),
                method: method_str,
                path: prepared.path,
                query: prepared.query,
                headers: (prepared.headers),
                body: body.as_ref().map(|b| b.to_vec()),
            };

            let all_node_ids: Vec<&str> = std::iter::once(nr.node_id.as_str())
                .chain(nr.fallback_node_ids.iter().map(|s| s.as_str()))
                .collect();

            let mut last_error: Option<AppError> = None;
            let mut node_failure_evidence =
                super::assistant_service_execution::NodeFailureEvidence::default();
            let mut nodes = all_node_ids.iter().peekable();
            let mut retry = None;
            let mut waited = false;
            while let Some(nid) = retry.take().or_else(|| nodes.next()) {
                let mut attempt = node_request.clone();
                attempt.request_id = uuid::Uuid::new_v4().to_string();

                let signing_secret = if config.node_hmac_signing_enabled {
                    match node_service::get_node_signing_secret(db, encryption_keys, nid).await {
                        Ok(secret) => Some(secret),
                        Err(e @ AppError::NodeNotFound(_) | e @ AppError::NodeOffline(_)) => {
                            // Signing preparation failures are not credential outages.
                            node_failure_evidence.disqualify();
                            last_error = Some(e);
                            continue;
                        }
                        Err(e) => return pre_dispatch_error(e),
                    }
                } else {
                    None
                };

                if target.target_id.is_some() {
                    before_send!(node_ws_manager
                        .require_http_signature_v2(nid, signing_secret.is_some())
                        .await);
                }
                destination_audit.dispatch();
                if let Some(admission) = assistant_admission.as_ref() {
                    let validation = admission
                        .http_egress(db, encryption_keys, &target, method.as_str(), &path)
                        .routed(node_route.as_ref())
                        .revalidate()
                        .await;
                    if let Err(error) = validation {
                        before_send!(billing
                            .reject_before_send(&metered, "assistant_authority_changed", false)
                            .await);
                        return pre_dispatch_error(error);
                    }
                }
                before_send!(billing.mark_forwarded(&metered).await);
                if let Some(admission) = assistant_admission.as_ref()
                    && let Err(error) = admission
                        .http_egress(db, encryption_keys, &target, method.as_str(), &path)
                        .routed(node_route.as_ref())
                        .revalidate()
                        .await
                {
                    before_send!(billing
                        .reject_before_send(&metered, "assistant_authority_changed", false)
                        .await);
                    return pre_dispatch_error(error);
                }
                if let Some(binding)=attachment_binding.as_ref() {
                    before_send!(super::lark_attachment_tool::validate_binding(db,service,endpoint,binding).await);
                } else if super::lark_im_tool::kind(endpoint).is_some() {
                    before_send!(super::lark_attachment_tool::validate_contract(db,service,endpoint).await);
                }
                if let Some(context) = &target.execution_request
                    && let Err(error) = context.check_drain().await {
                        before_send!(billing.reject_before_send(&metered, "execution_enrollment_changed", false).await);
                        return pre_dispatch_error(error);
                }
                if let Some(permit) = &target.execution_permission {
                    let validation = async {
                        permit.validate_effect(&target, method.as_str(), &path, query.as_deref(), body.as_deref().unwrap_or_default(), &req_headers)?;
                        permit.before_send(&target).await
                    }.await;
                    if let Err(error) = validation {
                        before_send!(billing.reject_before_send(&metered, "execution_permission_changed", false).await);
                        return pre_dispatch_error(error);
                    }
                }
                super::assistant_everyday::checks::dispatching();
                let node_result = node_ws_manager
                    .send_proxy_request_classified(
                        nid,
                        attempt,
                        signing_secret.as_ref().map(|s| s.as_slice()),
                        billing_egress_permit,
                    )
                    .await;
                if let Err(failure) = &node_result
                    && matches!(failure.error, AppError::NodeCredentialDestinationMismatch) {
                    if failure.dispatched && super::service_tool_outcome::program_active() {
                        return Ok(McpToolExecutionOutcome::ProviderOutcomeUnknown(AppError::NodeCredentialDestinationMismatch));
                    }
                    destination_audit.denied();
                    if let Some(permit) = &target.execution_permission { before_send!(permit.node_not_sent().await); }
                    before_send!(billing.reject_before_send(&metered, "node_credential_destination_mismatch", false).await);
                    return pre_dispatch_error(AppError::NodeCredentialDestinationMismatch);
                }
                if let Err(failure) = &node_result
                    && !failure.dispatched && !matches!(failure.error, AppError::NodeCredentialMissing(_)) {
                    if let Some(permit) = target.execution_permission.as_ref().filter(|permit| permit.single_dispatch()) {
                        before_send!(permit.node_not_sent().await);
                        destination_audit.denied();
                        before_send!(billing.reject_before_send(&metered, "node_not_sent", false).await);
                        return pre_dispatch_error(AppError::NodeOffline("Nothing was sent to the node".into()));
                    }
                    if !waited && nodes.peek().is_none() && let Some(handover) = &failure.handover
                        && handover.wait(db, node_ws_manager, nid).await {
                        waited = true;
                        retry = Some(nid);
                        continue;
                    }
                }
                if let Some(permit) = &target.execution_permission
                    && let Err(error) = permit.complete(node_result.is_ok()).await {
                    if matches!(&node_result, Err(failure) if !failure.dispatched) {
                        return pre_dispatch_error(error);
                    }
                    return Err(error);
                }
                match node_result {
                    Ok(ProxyResponseType::Complete(resp)) => {
                        super::llm_usage_service::warn_node_usage_encoding(&target.service.id, resp.status, &resp.headers);
                        box_mcp_forwarding(|| billing.settle(
                                &metered,
                                if exec_ctx.strict_response_utf8 {
                                    mcp_artifact_usage(
                                        &resp.body[..response_body_limit.map_or(resp.body.len(), |n| resp.body.len().min(n.saturating_add(1)))],
                                        resp.body.len(), request_len, &target.service, &path, resp.status,
                                    )
                                } else {
                                    mcp_platform_usage_for_path(&resp.body, request_len, &target.service, &path, resp.status)
                                },
                                None,
                                None,
                            ))
                            .await?;
                        destination_audit.complete(resp.status);
                        request_audit.response(resp.status).await;
                        if (200..300).contains(&resp.status)
                            && let (Some(chat), Some(admission)) =
                                (assistant_chat.as_ref(), assistant_admission.as_ref())
                        {
                            if let Some(receipt) = &automatic_receipt {
                                receipt.record(db, chat).await;
                            } else {
                                admission.receipt(db, chat, assistant_auto).await;
                            }
                        }
                        if let Some(log) = job_log {
                            let location = header_value(&resp.headers, "location");
                            let result = Box::pin(log.response(resp.status, location, response_body_limit)).await;
                            return Ok(McpToolExecutionOutcome::Response(result));
                        }
                        // Complete replies already passed the legacy frame buffer.
                        let mime = header_value(&resp.headers,"content-type").unwrap_or_default();
                        if let Some(chat) = node_file_chat.filter(|_| super::assistant_tool_files::candidate(resp.status,mime)) {
                            let reservation = if resp.body.len() <= super::attachment_extraction::MAX_BYTES
                                && !header_value(&resp.headers,"content-length").and_then(|n|n.parse::<u64>().ok())
                                    .is_some_and(|n| n > super::attachment_extraction::MAX_BYTES as u64) {
                                super::assistant_tool_files::reserve().await
                            } else { None };
                            let text = if reservation.is_some() && !response_body_limit.is_some_and(|n| resp.body.len() > n) {
                                let legacy_text = std::str::from_utf8(&resp.body).ok();
                                super::assistant_tool_files::response_text(db,encryption_keys,chat,resp.status,
                                    mime,header_value(&resp.headers,"content-disposition"),&endpoint.name,
                                    legacy_text,&resp.body).await
                            } else { None };
                            if let Some(text) = text {
                                return Ok(McpToolExecutionOutcome::Response(ToolResponse::execution_receipt(resp.status, text)));
                            }
                        }
                        return Ok(McpToolExecutionOutcome::Response(owned_tool_response(
                            resp.status,
                            header_value(&resp.headers, "content-type"),
                            resp.body,
                            response_body_limit,
                            exec_ctx.strict_response_utf8,
                        )));
                    }
                    Ok(ProxyResponseType::Streaming(rx)) => {
                        let collected = if node_file_chat.is_some() {
                            collect_file_node_stream_response(rx, response_body_limit).await
                        } else {
                            collect_node_stream_response_with_status(rx, response_body_limit).await
                                .map(|(status, headers, body, received)| NodeFileResponse {
                                    status, headers, body, received, reservation: None,
                                })
                        };
                        let NodeFileResponse { status, headers, body: body_buf, received,
                            reservation: file_reservation } = match collected {
                            Ok(response) => {
                                super::llm_usage_service::warn_node_usage_encoding(&target.service.id, response.status, &response.headers);
                                response
                            },
                            Err((Some(status), error)) => {
                                return Ok(McpToolExecutionOutcome::ProviderResponseBodyError {
                                    status,
                                    error_code: "response_body_read_failed",
                                    error,
                                });
                            }
                            Err((None, error)) => return Ok(McpToolExecutionOutcome::ProviderOutcomeUnknown(error)),
                        };
                        box_mcp_forwarding(|| billing.settle(
                                &metered,
                                if exec_ctx.strict_response_utf8 {
                                    mcp_artifact_usage(&body_buf, received, request_len, &target.service, &path, status)
                                } else {
                                    mcp_platform_usage_for_path(&body_buf, request_len, &target.service, &path, status)
                                },
                                None,
                                None,
                            ))
                            .await?;
                        destination_audit.complete(status);
                        request_audit.response(status).await;
                        if let Some(log) = job_log {
                            let location = header_value(&headers, "location");
                            let result = Box::pin(log.response(status, location, response_body_limit)).await;
                            return Ok(McpToolExecutionOutcome::Response(result));
                        }
                        if (200..300).contains(&status)
                            && let (Some(chat), Some(admission)) =
                                (assistant_chat.as_ref(), assistant_admission.as_ref())
                        {
                            if let Some(receipt) = &automatic_receipt {
                                receipt.record(db, chat).await;
                            } else {
                                admission.receipt(db, chat, assistant_auto).await;
                            }
                        }
                        if file_reservation.is_some()
                            && let Some(chat) = node_file_chat
                            && let Some(text) = super::assistant_tool_files::response_text(db,encryption_keys,chat,status,
                                header_value(&headers,"content-type").unwrap_or_default(),
                                header_value(&headers,"content-disposition"),&endpoint.name,
                                std::str::from_utf8(&body_buf).ok(),&body_buf).await {
                            return Ok(McpToolExecutionOutcome::Response(ToolResponse::execution_receipt(status, text)));
                        }
                        return Ok(McpToolExecutionOutcome::Response(owned_tool_response(
                            status,
                            header_value(&headers, "content-type"),
                            body_buf,
                            response_body_limit,
                            exec_ctx.strict_response_utf8,
                        )));
                    }
                    Err(failure) => match node_dispatch_failure_disposition(failure.dispatched) {
                        NodeDispatchFailureDisposition::StopProviderOutcomeUnknown => {
                            return Ok(McpToolExecutionOutcome::ProviderOutcomeUnknown(
                                failure.error,
                            ));
                        }
                        NodeDispatchFailureDisposition::TryFallback => {
                            destination_audit.denied();
                            node_failure_evidence.record(&failure.error, failure.dispatched);
                            last_error = Some(failure.error);
                            continue;
                        }
                    },
                }
            }

            if matches!(
                last_error.as_ref(),
                Some(AppError::NodeHttpSignatureUnsupported)
            ) {
                return pre_dispatch_error(AppError::NodeHttpSignatureUnsupported);
            }
            // All nodes failed. Fall through to direct only when the server
            // holds a decrypt-able credential. node_managed keys and node-only
            // platform services have no server credential.
            if !has_server_credential {
                if let (Some(chat), Some(admission)) =
                    (assistant_chat.as_ref(), assistant_admission.as_ref())
                {
                    before_send!(admission
                        .exhausted_node_routes(db, chat, &node_failure_evidence)
                        .await);
                }
                return pre_dispatch_error(last_error
                    .unwrap_or_else(|| AppError::NodeOffline("All node routes failed".to_string())));
            }
            // else: fall through to direct forward_request
        }

        // -------------------------------------------------------------------
        // Direct proxy (no node, or node offline with server credential fallback)
        // -------------------------------------------------------------------
        destination_audit.dispatch();
        if let Some(admission) = assistant_admission.as_ref() {
            let validation = admission
                .http_egress(db, encryption_keys, &target, method.as_str(), &path)
                .routed(node_route.as_ref())
                .revalidate()
                .await;
            if let Err(error) = validation {
                before_send!(billing
                    .reject_before_send(&metered, "assistant_authority_changed", false)
                    .await);
                return pre_dispatch_error(error);
            }
        }
        let proof_connection_id = match &service.source {
            McpToolSource::UserManaged { user_service_id, .. } => Some(user_service_id.as_str()),
            _ => None,
        };
        let resource_proof = match super::resource_request_proof::prepare_admitted(
            db, jwt_keys, config, user_id, exec_ctx.api_key_id, exec_ctx.api_key_credential_id,
            proof_connection_id, &target, &target.service.id, method.as_str(), &path,
            query.as_deref(), exec_ctx.assistant_chat.is_some()
                && assistant_admission.is_some() && node_route.is_none()
                && body.as_ref().is_none_or(|bytes| bytes.is_empty())
                && delegated.is_empty() && !has_server_owned_headers,
        ).await {
            Ok(proof) => proof,
            Err(error) => {
                before_send!(billing.reject_before_send(&metered, "resource_proof_authority_changed", false).await);
                return pre_dispatch_error(error);
            }
        };
        before_send!(billing.mark_forwarded(&metered).await);
        let egress_guard = assistant_admission.as_ref().map(|admission| {
            admission
                .http_egress(db, encryption_keys, &target, method.as_str(), &path)
                .routed(node_route.as_ref())
        });
        let egress_guard = super::assistant_service_execution::HttpEgressGuard::with_attachment(
            egress_guard,db,service,endpoint,attachment_binding.as_ref());
        let egress_guard = super::assistant_service_execution::HttpEgressGuard::with_channel_guest(
            egress_guard, db,
            channel_guest_sheets.as_ref().map(|(chat, _)| chat),
            channel_guest_sheets.as_ref().map(|(_, operation)| operation));
        if attachment_binding.is_some() {
            super::lark_attachment_tool::diagnostics::outcome(super::lark_attachment_tool::diagnostics::Outcome::Uncertain);
        }
        let catalog_route = before_send!(super::lark_attachment_tool::routing::for_call(db, &target, service, endpoint, &path).await);
        super::assistant_everyday::checks::dispatching();
        let redirects = match redirects {
            proxy_service::Redirects::SameOrigin if !facts.read_only => proxy_service::Redirects::SameOriginChange,
            policy => policy,
        };
        let response = match proxy_service::forward_request_with_resource_proof(
            redirects,
            &target,
            method.clone(),
            &path,
            query.as_deref(),
            req_headers,
            proxy_service::ProxyBody::Buffered(body),
            identity_headers,
            delegated,
            caller_bearer,
            token_exchange_cache,
            cloud_response_cache,
            server_owned_headers.into(),
            billing_egress_permit,
            egress_guard.as_ref(),
            resource_proof.as_ref(),
            Some(&dispatch_admission),
            Some(&dispatch_caller),
            catalog_route.as_ref(),
        )
        .await
        {
            Ok(response) => response,
            Err(proxy_service::ForwardRequestError::PreDispatchRejected(error)) => {
                if attachment_binding.is_some() {
                    super::lark_attachment_tool::diagnostics::outcome(super::lark_attachment_tool::diagnostics::Outcome::NotSent);
                    super::lark_attachment_tool::diagnostics::error(&error);
                }
                before_send!(billing
                    .reject_before_send(&metered, "assistant_authority_changed", false)
                    .await);
                if matches!(error, AppError::PoolAttemptTransport(crate::errors::PoolAttemptTransportKind::ResolutionUnavailable)) {
                    if let (Some(chat), Some(admission)) = (assistant_chat.as_ref(), assistant_admission.as_ref()) {
                        before_send!(admission.record_unavailable(db, chat, "pre_dispatch").await);
                    }
                    return Ok(McpToolExecutionOutcome::ProviderUnreachable(error));
                }
                return pre_dispatch_error(error);
            }
            Err(failure @ (proxy_service::ForwardRequestError::Application(_)
                | proxy_service::ForwardRequestError::Preparation(_)
                | proxy_service::ForwardRequestError::TokenExchangeRejected(_))) => {
                let prepared_only = matches!(failure, proxy_service::ForwardRequestError::Preparation(_)
                    | proxy_service::ForwardRequestError::TokenExchangeRejected(_));
                let mut error = failure.into_app_error();
                if attachment_binding.is_some() && matches!(target.auth_method.as_str(), "bearer" | "token_exchange") && target.execution_permission.is_none() && !super::credential_verification::checking() {
                    super::lark_attachment_tool::diagnostics::outcome(super::lark_attachment_tool::diagnostics::Outcome::NotSent);
                    error = super::lark_attachment_tool::diagnostics::Reason::CredentialPreparation.error(error);
                }
                if prepared_only {
                    return pre_dispatch_error(error);
                }
                return Err(error);
            },
            Err(error @ proxy_service::ForwardRequestError::OutcomeUnknown) => {
                if attachment_binding.is_some() { super::lark_attachment_tool::diagnostics::failure(super::lark_attachment_tool::diagnostics::Reason::UploadTransport, None, None); }
                return Ok(McpToolExecutionOutcome::ProviderOutcomeUnknown(
                    error.into_app_error(),
                ));
            }
            Err(proxy_service::ForwardRequestError::Transport(error))
                if direct_transport_failure_is_pre_dispatch(&error) =>
            {
                if attachment_binding.is_some() {
                    super::lark_attachment_tool::diagnostics::failure(super::lark_attachment_tool::diagnostics::Reason::UploadTransport, None, None);
                    super::lark_attachment_tool::diagnostics::outcome(super::lark_attachment_tool::diagnostics::Outcome::NotSent);
                }
                if error.is_connect()
                    && let (Some(chat), Some(admission)) =
                        (assistant_chat.as_ref(), assistant_admission.as_ref())
                {
                    before_send!(admission
                        .record_unavailable(db, chat, "pre_dispatch")
                        .await);
                }
                tracing::warn!(
                    connect = error.is_connect(),
                    builder = error.is_builder(),
                    request = error.is_request(),
                    "Provider was unreachable before direct dispatch"
                );
                return Ok(McpToolExecutionOutcome::ProviderUnreachable(
                    AppError::Internal("Proxy request failed".to_string()),
                ));
            }
            Err(proxy_service::ForwardRequestError::Transport(error)) => {
                if attachment_binding.is_some() { super::lark_attachment_tool::diagnostics::failure(super::lark_attachment_tool::diagnostics::Reason::UploadTransport, None, None); }
                tracing::error!(
                    timeout = error.is_timeout(),
                    body = error.is_body(),
                    decode = error.is_decode(),
                    "Direct provider outcome is unknown"
                );
                return Ok(McpToolExecutionOutcome::ProviderOutcomeUnknown(
                    AppError::Internal("Direct provider outcome is unknown".to_string()),
                ));
            }
        };

        super::llm_usage_service::warn_http_usage_encoding(&target.service.id, &response);
        let unconfirmed_change = redirects == proxy_service::Redirects::SameOriginChange
            && proxy_service::RedirectedFailure::from_response(&response).is_some();
        let status = response.status().as_u16();
        let consent_advice = response.extensions().get::<super::assistant_cma_admission::ConsentAdvice>().cloned();
        if let (Some(chat), Some(admission)) = (assistant_chat.as_ref(), assistant_admission.as_ref()) {
            admission.response(db, chat, status).await?;
        }
        if let Some(log) = job_log {
            let usage = mcp_platform_usage_for_path(&[], request_len, &target.service, &path, status);
            billing.settle(&metered, usage, None, None).await?;
            destination_audit.complete(status);
            request_audit.response(status).await;
            let location = if status == 302 && github::job_log::api_origin(&response.url().origin().ascii_serialization()) {
                let mut values = response.headers().get_all(reqwest::header::LOCATION).iter();
                values.next().filter(|_| values.next().is_none()).and_then(|v| v.to_str().ok())
            } else {
                None
            };
            let result = Box::pin(log.response(status, location, response_body_limit)).await;
            return Ok(McpToolExecutionOutcome::Response(result));
        }
        let response_mime = response.headers().get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()).unwrap_or_default().to_owned();
        let disposition = response.headers().get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|value| value.to_str().ok()).map(str::to_owned);
        let cma_mp4 = super::assistant_tool_files::eligible(assistant_chat.as_ref())
            .filter(|chat| exec_ctx.attachment_owner_key && super::generated_artifacts::eligible(chat))
            .filter(|_| !is_generic_proxy_endpoint && response_body_limit.is_none())
            .and_then(|chat| {
                let name = super::assistant_tool_files::cma_mp4_name(
                    target.catalog_slug.as_deref(), &method, &path, query.as_deref(),
                )?;
                Some((chat, name))
            });
        let (cma_mp4, cma_eligibility_failed) = match cma_mp4 {
            Some((chat, name)) => match super::assistant_cma_tools::chat_eligible(db, chat).await {
                Ok(true) => (Some(name), false),
                Ok(false) => (None, false),
                Err(_) => (None, true),
            },
            None => (None, false),
        };
        let file_chat = super::assistant_tool_files::eligible(assistant_chat.as_ref())
            .filter(|_| !cma_eligibility_failed && exec_ctx.attachment_owner_key && super::assistant_tool_files::candidate(status,&response_mime));
        let mut file_reservation = if file_chat.is_some()
            && !response.content_length().is_some_and(|size| size > super::attachment_extraction::MAX_BYTES as u64) {
            super::assistant_tool_files::reserve().await
        } else { None };
        // Select candidates before reading, but retain only confirmed files.
        // If capture cannot be budgeted, preserve the original reader exactly.

        let image_type = tool_image_type(
            response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
        );
        let is_sse = response.headers().get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.split(';').next().is_some_and(|mime|
                mime.trim().eq_ignore_ascii_case("text/event-stream")));
        let cma_download_failed = if cma_eligibility_failed {
            Some((503, "cma_delivery_authority_unavailable"))
        } else { cma_mp4.as_ref().and_then(|_| {
            if !(200..300).contains(&status) { Some((status, "cma_file_download_failed")) }
            else if status != 200 || super::content_type::normalize_content_type(&response_mime) != "application/octet-stream" {
                Some((502, "cma_file_response_invalid"))
            } else if response.content_length().is_some_and(|size| size > super::attachment_extraction::MAX_BYTES as u64) {
                Some((413, "file_exceeds_20_mib"))
            } else if file_reservation.is_none() { Some((503, "attachment_busy")) }
            else { None }
        }) };
        let read = if let Some((receipt_status, reason)) = cma_download_failed {
            let usage = mcp_artifact_usage(&[], 0, request_len, &target.service, &path, status);
            let mut receipt = ToolResponse::execution_receipt(receipt_status, super::assistant_tool_files::omitted(reason));
            receipt.raw_downstream_status = Some(status);
            if (200..300).contains(&status) {
                receipt.receipt_body_error_code = Some(if reason == "file_exceeds_20_mib" {
                    "response_body_too_large"
                } else {
                    "response_validation_failed"
                });
            }
            Ok((receipt, Some(usage)))
        } else if let Some(agent) = cma_receipt_agent.filter(|_| (200..300).contains(&status) && is_sse) {
            match super::cma_operation::submission::read_receipt(
                response.bytes_stream(), &agent, exec_ctx.response_body_limit.unwrap_or(64 * 1024),
            ).await {
                Ok(receipt) => Ok((owned_tool_response(
                    status, None, receipt.into_bytes(), exec_ctx.response_body_limit,
                    exec_ctx.strict_response_utf8,
                ), None)),
                Err(reason) => {
                    tracing::warn!(reason, "CMA submission receipt could not be observed");
                    return Ok(McpToolExecutionOutcome::ProviderOutcomeUnknown(
                        AppError::Internal("CMA submission receipt unavailable".into()),
                    ));
                }
            }
        } else if let Some(chat) = file_chat.filter(|_| file_reservation.is_some()) {
            let mut response = response;
            let headers = response.headers().clone();
            let mut bytes = zeroize::Zeroizing::new(Vec::new());
            let mut received = 0usize;
            let result: Result<_, reqwest::Error> = async {
                while let Some(chunk) = response.chunk().await? {
                    received = received.saturating_add(chunk.len());
                    if cma_mp4.is_some() && received > super::attachment_extraction::MAX_BYTES {
                        file_reservation = None;
                        break;
                    }
                    let take = response_body_limit.map_or(chunk.len(), |limit| {
                        chunk.len().min(limit.saturating_add(1).saturating_sub(bytes.len()))
                    });
                    bytes.extend_from_slice(&chunk[..take]);
                    if bytes.len() > super::attachment_extraction::MAX_BYTES {
                        file_reservation = None;
                    }
                    if response_body_limit.is_some_and(|limit| bytes.len() > limit) {
                        file_reservation = None;
                        break;
                    }
                }
                if let Some(name) = cma_mp4 {
                    let (receipt_status, text, oversized) = if let Some(reservation) = file_reservation.take() {
                        let (receipt_status, text) = super::assistant_tool_files::retain_cma_mp4(db, encryption_keys, chat, &name, bytes, reservation).await;
                        (receipt_status, text, false)
                    } else {
                        (413, super::assistant_tool_files::omitted("file_exceeds_20_mib"), true)
                    };
                    let mut receipt = ToolResponse::execution_receipt(receipt_status, text);
                    receipt.raw_downstream_status = Some(status);
                    if oversized {
                        receipt.receipt_body_error_code = Some("response_body_too_large");
                    }
                    let usage = mcp_artifact_usage(&[], received, request_len, &target.service, &path, status);
                    return Ok((receipt, Some(usage)));
                }
                if file_reservation.is_some() {
                    let legacy_text = if std::str::from_utf8(&bytes).is_ok()
                        && super::assistant_tool_files::is_file(status, &response_mime, disposition.as_deref(), &bytes) {
                        // Large text remains readable from the attachment; drop
                        // its temporary decoder allocation before encryption.
                        Some(legacy_buffered_response_text(headers.clone(), bytes.clone()).await?)
                            .filter(|text| text.chars().take(8_001).count() <= 8_000)
                    } else {
                        None
                    };
                    if let Some(text) = super::assistant_tool_files::response_text(
                        db,
                        encryption_keys,
                        chat,
                        status,
                        &response_mime,
                        disposition.as_deref(),
                        &endpoint.name,
                        legacy_text.as_deref(),
                        &bytes,
                    )
                    .await
                    {
                        let usage = mcp_platform_usage_for_path(
                            &bytes, request_len, &target.service, &path, status,
                        );
                        return Ok((ToolResponse::execution_receipt(status, text), Some(usage)));
                    }
                }
                // Non-files keep the bounded/strict decoder and accounting,
                // or reqwest's exact original charset/BOM decoder when unbounded.
                let raw_usage = exec_ctx.strict_response_utf8.then(|| {
                    mcp_artifact_usage(&bytes, received, request_len, &target.service, &path, status)
                });
                let response = if response_body_limit.is_some() || exec_ctx.strict_response_utf8 {
                    owned_tool_response(status, None, std::mem::take(&mut *bytes),
                        response_body_limit, exec_ctx.strict_response_utf8)
                } else {
                    ToolResponse::execution_receipt(status, legacy_buffered_response_text(headers, bytes).await?)
                };
                Ok((response, raw_usage))
            }.await;
            result
        } else if let Some(limit) = response_body_limit {
            let result: Result<_, reqwest::Error> = async {
                let (bytes, received) = read_bounded_tool_body(response, limit).await?;
                // Preserve received-byte accounting before strict decoding consumes
                // the buffer. Ordinary callers retain their historical text meter.
                let raw_usage = exec_ctx.strict_response_utf8.then(|| {
                    mcp_artifact_usage(&bytes, received, request_len, &target.service, &path, status)
                });
                let response = owned_tool_response(
                    status, None, bytes, Some(limit), exec_ctx.strict_response_utf8,
                );
                Ok((response, raw_usage))
            }
            .await;
            result
        } else {
            match image_type {
                Some(content_type) => response.bytes().await.map(|bytes| {
                    let media = tool_media(status, Some(content_type), &bytes);
                    (String::from_utf8_lossy(&bytes).to_string(), media)
                }),
                None => response.text().await.map(|text| (text, None)),
            }.map(|(text, media)| (ToolResponse {
                media,
                ..ToolResponse::execution_receipt(status, text)
            }, None))
        };
        let (mut response, raw_usage) = match read {
            Ok(read) => read,
            Err(error) => {
                if attachment_binding.is_some() { super::lark_attachment_tool::diagnostics::failure(super::lark_attachment_tool::diagnostics::Reason::UploadTransport, Some(status), None); }
                tracing::error!(
                    timeout = error.is_timeout(),
                    body = error.is_body(),
                    decode = error.is_decode(),
                    "Failed to read downstream response"
                );
                return Ok(McpToolExecutionOutcome::ProviderResponseBodyError {
                    status,
                    error_code: "response_body_read_failed",
                    error: AppError::Internal("Failed to read downstream response".to_string()),
                });
            }
        };
        // A later hop's refusal is not a receipt for the original change.
        if unconfirmed_change && response.body_error.is_none() {
            response.receipt_body_error_code.get_or_insert("response_validation_failed");
        }
        response.html_error_page = html_error_page(status, Some(&response_mime));
        if response.product_error_code.is_none()
            && response.body_error.is_none()
            && response.receipt_body_error_code.is_none()
        {
            response.product_error_code = super::service_tool_outcome::safe_downstream_error_code(
                status,
                response.html_error_page,
                response.text.as_bytes(),
            );
        }
        box_mcp_forwarding(|| billing.settle(
                &metered,
                raw_usage.unwrap_or_else(|| mcp_platform_usage_for_path(
                    response.text.as_bytes(),
                    request_len,
                    &target.service,
                    &path,
                    status,
                )),
                None,
                None,
            ))
            .await?;

        if egress_guard.as_ref().is_some_and(|guard| guard.has_supervisor()) {
            use super::supervisor_write::{ProviderResult, provider_result};
            match provider_result(&path, status, response.text.as_bytes()) {
                ProviderResult::Succeeded => {}
                ProviderResult::Rejected => {
                    response.body_error = Some(ToolResponseBodyError::SupervisorWriteUnconfirmed);
                    response.text = format!("The provider rejected this write (HTTP {status}); this attempt is not confirmed as successful. An independent read reports observed state only. Do not repeat the write.");
                }
                ProviderResult::Unconfirmed => {
                    response.body_error = Some(ToolResponseBodyError::SupervisorWriteUnconfirmed);
                    response.text = format!("The provider response (HTTP {status}) did not confirm this exact record update. The write outcome and final row state are unconfirmed. Do not repeat the write.");
                }
            }
        }

        destination_audit.complete(status);
        if lark_fields
            && let Err(error) = super::lark_attachment_tool::validate_field_response(status, &response.text)
        {
            return Ok(McpToolExecutionOutcome::ProviderResponseBodyError {
                status,
                error_code: "response_validation_failed",
                error,
            });
        }
        if attachment_binding.is_some()
            && super::lark_attachment_tool::is_upload(endpoint)
            && let Some(failure) = upload_failure(endpoint, &response)
        {
            return Ok(failure);
        }
        request_audit.response(status).await;
        if (200..300).contains(&status)
            && let (Some(chat), Some(admission)) =
                (assistant_chat.as_ref(), assistant_admission.as_ref())
        {
            if let Some(receipt) = &automatic_receipt {
                receipt.record(db, chat).await;
            } else {
                admission.receipt(db, chat, assistant_auto).await;
            }
        }
        if let Some(advice) = consent_advice {
            let refused_submission = if advice.no_operation {
                async_submission.zip(submission_binding)
            } else {
                None
            };
            response.origin = ToolResponseOrigin::CmaConsent { refused_submission };
            response.text = advice.text;
        } else if response.body_error.is_none() {
            if let Some(receipt) = super::cma_operation::agent_lifecycle_receipt(
                catalog_service_slug, method.as_str(), &path, status, &response.text,
            ) {
                response.text = receipt;
            }
            if let Some(setup) = super::assistant_service_execution::cma::credential_setup_result(
                catalog_service_slug, &target.service, status, &response.text,
            ) {
                response.text = setup;
            }
        }
        Ok(McpToolExecutionOutcome::Response(response))
    })
    .await
}

#[cfg(test)]
fn mcp_platform_usage(body: &[u8], request_len: i64, service: &DownstreamService) -> PlatformUsage {
    mcp_platform_usage_for_path(body, request_len, service, "", 200)
}

fn mcp_platform_usage_for_path(
    body: &[u8],
    request_len: i64,
    service: &DownstreamService,
    path: &str,
    status: u16,
) -> PlatformUsage {
    use crate::services::llm_usage_service;
    // Reuse the already-read response and existing MCP transport limits. A
    // smaller proxy-specific cap would change legacy MCP token accounting.
    let usage = llm_usage_service::usage_from_body(body, path, (200..300).contains(&status));
    llm_usage_service::platform_usage(
        usage.as_ref(),
        request_len.saturating_add(body.len() as i64),
        crate::services::billing::metric_resolution::captures_tokens(service),
    )
}

fn mcp_artifact_usage(
    body: &[u8],
    received: usize,
    request_len: i64,
    service: &DownstreamService,
    path: &str,
    status: u16,
) -> PlatformUsage {
    use crate::services::llm_usage_service;
    // The ordinary usage extractor has a lossy SSE fallback. Never send
    // malformed artifact bytes there: validation borrows the bounded prefix.
    let usage = std::str::from_utf8(body)
        .ok()
        .and_then(|_| llm_usage_service::usage_from_body(body, path, (200..300).contains(&status)));
    llm_usage_service::platform_usage(
        usage.as_ref(),
        request_len.saturating_add(i64::try_from(received).unwrap_or(i64::MAX)),
        crate::services::billing::metric_resolution::captures_tokens(service),
    )
}

fn direct_transport_failure_is_pre_dispatch(error: &reqwest::Error) -> bool {
    error.is_connect() || error.is_builder()
}

/// Build proxy arguments from a generic proxy tool call.
/// Extracts method, path, query, and body from the tool arguments directly.
fn build_generic_proxy_args(args: &serde_json::Value) -> AppResult<ProxyArgs> {
    let requested_path = match args.get("path").and_then(|v| v.as_str()) {
        Some(path) => path,
        None => {
            return Err(AppError::BadRequest(
                "Missing required parameter: path".to_string(),
            ));
        }
    };

    let (path, embedded_query) = match requested_path.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (requested_path, None),
    };
    let explicit_query = match args.get("query") {
        Some(serde_json::Value::String(query)) => Some(query.as_str()),
        Some(_) => {
            return Err(AppError::BadRequest(
                "Invalid parameter: query must be a string".to_string(),
            ));
        }
        None => None,
    };

    if embedded_query.is_some() && explicit_query.is_some() {
        return Err(AppError::BadRequest(
            "Specify query parameters either in path or query, not both".to_string(),
        ));
    }

    let query = embedded_query.or(explicit_query);
    if query.is_some_and(|query| query.contains('#')) {
        return Err(AppError::BadRequest("Invalid proxy path".to_string()));
    }
    proxy_service::validate_requested_proxy_path(path)?;
    let path = path.trim_start_matches('/').to_string();

    let method = parse_proxy_method(args.get("method").and_then(|v| v.as_str()).unwrap_or("GET"))?;

    let body = args.get("body").and_then(|b| {
        if b.is_null() {
            return None;
        }
        let bytes = if let Some(s) = b.as_str() {
            s.as_bytes().to_vec()
        } else {
            serde_json::to_vec(b).ok()?
        };
        Some(bytes::Bytes::from(bytes))
    });

    Ok((method, path, query.map(str::to_string), Vec::new(), body))
}

fn parse_proxy_method(method: &str) -> AppResult<reqwest::Method> {
    match method.trim().to_ascii_uppercase().as_str() {
        "GET" => Ok(reqwest::Method::GET),
        "POST" => Ok(reqwest::Method::POST),
        "PUT" => Ok(reqwest::Method::PUT),
        "DELETE" => Ok(reqwest::Method::DELETE),
        "PATCH" => Ok(reqwest::Method::PATCH),
        "HEAD" => Ok(reqwest::Method::HEAD),
        "OPTIONS" => Ok(reqwest::Method::OPTIONS),
        other => Err(AppError::BadRequest(format!(
            "Unsupported HTTP method: {other}"
        ))),
    }
}

// ---------------------------------------------------------------------------
// Meta-tool: nyx__search_tools
// ---------------------------------------------------------------------------

pub(crate) const MAX_SEARCH_RESULTS: usize = 25;

/// Result of searching all tools across all services.
pub struct SearchResult {
    pub matches: Vec<McpToolDefinition>,
    /// Service IDs that had matching tools.
    #[allow(dead_code)]
    pub matched_service_ids: Vec<String>,
}

/// Words too common to say which tool a query names ("create an agent":
/// "an" is inside `channel`).
const FILLER_WORDS: &[&str] = &[
    "a", "an", "and", "the", "to", "for", "of", "in", "on", "or", "is", "it", "be", "me", "my",
    "i", "you", "with", "that", "this", "can", "please",
];

/// Shared word matching and ranking for service and native tool discovery.
pub struct ToolSearch {
    query: String,
    tokens: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ToolRank {
    exact: bool,
    matched: usize,
    identifier: usize,
    title: usize,
    summary: usize,
}

impl ToolSearch {
    pub fn new(query: &str) -> Self {
        let query = query.trim().to_lowercase();
        let mut tokens: Vec<_> = query
            .split(|c: char| !c.is_alphanumeric())
            .filter(|token| !token.is_empty() && !FILLER_WORDS.contains(token))
            .map(str::to_owned)
            .collect();
        tokens.sort_by_key(|token| std::cmp::Reverse(token.len()));
        Self { query, tokens }
    }
    pub(crate) fn matches_all(&self, name: &str, description: &str) -> bool {
        !self.tokens.is_empty()
            && self
                .rank(name, description)
                .is_some_and(|rank| rank.matched == self.tokens.len())
    }
    pub fn rank(&self, name: &str, description: &str) -> Option<ToolRank> {
        let name = name.to_lowercase();
        let description = description.to_lowercase();
        let (title, summary) = if name.starts_with("nyxid__") {
            let line = description.split_once('\n').map_or("", |(line, _)| line);
            (
                fixed_tool_title(&name).unwrap_or_default(),
                line.split_once("] ").map_or(line, |(_, text)| text),
            )
        } else {
            ("", "")
        };
        let mut matched = 0;
        let mut in_name = Vec::new();
        let mut in_title = 0;
        let mut in_summary = 0;
        for token in &self.tokens {
            let has_word = |text: &str| {
                text.split(|c: char| !c.is_alphanumeric())
                    .any(|word| word.eq_ignore_ascii_case(token))
            };
            // A single "workspace" matches both query words in "workspace work",
            // but only earns one name hit. Match the longer word first.
            let mut identifier = false;
            for (start, word) in name.match_indices(token.as_str()) {
                identifier = true;
                let end = start + word.len();
                if in_name.iter().all(|&(a, b)| b <= start || a >= end) {
                    in_name.push((start, end));
                    break;
                }
            }
            let titled = !identifier && has_word(title);
            if !identifier && !titled && !description.contains(token.as_str()) {
                continue;
            }
            matched += 1;
            in_title += usize::from(titled);
            in_summary += usize::from(has_word(summary));
        }
        (self.tokens.is_empty() || matched > 0).then_some(ToolRank {
            exact: name == self.query,
            matched,
            identifier: in_name.len(),
            title: in_title,
            summary: in_summary,
        })
    }
}

/// Permute only the original slots occupied by connections of each catalog group.
fn permute_same_group_slots<T>(
    items: &mut [T],
    group: impl Fn(&T) -> Option<&str>,
    rank: impl Fn(&T) -> Option<u32>,
) {
    let mut slots = HashMap::<String, Vec<usize>>::new();
    for (index, item) in items.iter().enumerate() {
        if let Some(group) = group(item) {
            slots.entry(group.into()).or_default().push(index);
        }
    }
    let mut desired: Vec<_> = (0..items.len()).collect();
    for indices in slots.values() {
        let mut sources = indices.clone();
        sources.sort_by_key(|&index| rank(&items[index]).unwrap_or(u32::MAX));
        for (&destination, source) in indices.iter().zip(sources) {
            desired[destination] = source;
        }
    }
    let mut at: Vec<_> = (0..items.len()).collect();
    let mut location = at.clone();
    for (destination, source) in desired.into_iter().enumerate() {
        let from = location[source];
        let displaced = at[destination];
        items.swap(destination, from);
        at.swap(destination, from);
        location[source] = destination;
        location[displaced] = from;
    }
}

fn discovery_group(service: &McpToolService) -> Option<&str> {
    match &service.source {
        McpToolSource::UserManaged {
            catalog_service_id, ..
        } => catalog_service_id.as_deref(),
        _ => None,
    }
}

#[cfg(test)]
fn order_services_by_preference(services: &mut [McpToolService], ranks: &HashMap<String, u32>) {
    if ranks.is_empty() {
        return;
    }
    permute_same_group_slots(services, discovery_group, |service| {
        preference_rank(service, ranks)
    });
}

fn preference_rank(service: &McpToolService, ranks: &HashMap<String, u32>) -> Option<u32> {
    if discovery_group(service).is_some() {
        ranks.get(&service.service_id).copied()
    } else {
        None
    }
}

#[cfg(test)]
pub fn search_all_tools(services: &[McpToolService], query: &str) -> SearchResult {
    search_all_tools_ranked(services, query, &HashMap::new())
}

/// Rank native and already preference-ordered service matches together.
pub fn rank_search_candidates(
    candidates: Vec<McpToolDefinition>,
    query: &str,
) -> Vec<McpToolDefinition> {
    let matcher = ToolSearch::new(query);
    let mut ranked: Vec<_> = candidates
        .into_iter()
        .filter_map(|tool| {
            matcher
                .rank(&tool.name, &tool.description)
                .map(|rank| (rank, tool))
        })
        .collect();
    ranked.sort_by_key(|(rank, _)| std::cmp::Reverse(*rank));
    ranked
        .into_iter()
        .take(MAX_SEARCH_RESULTS)
        .map(|(_, tool)| tool)
        .collect()
}

/// Return the one connected service named by an exact, trimmed, case-
/// insensitive connection-ID query. IDs are intentionally excluded from the
/// ordinary text matcher so UUID fragments cannot affect search results.
pub fn exact_connection_query<'a>(
    services: &'a [McpToolService],
    query: &str,
) -> Option<&'a McpToolService> {
    let query = query.trim();
    if query.is_empty() {
        return None;
    }
    services
        .iter()
        .find(|service| service.service_id.eq_ignore_ascii_case(query))
}

fn search_tool_definition(
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
) -> McpToolDefinition {
    let name = format!("{}__{}", service.service_slug, endpoint.name);
    let mut description = format!(
        "[{}] {}",
        service.service_name,
        endpoint.description.as_deref().unwrap_or(&endpoint.name),
    );
    if endpoint.async_operation.is_some() {
        description.push_str(
            " Asynchronous submit: NyxID resumes assistant threads with the result. Prefer for long work; end the turn instead of polling.",
        );
    }
    let input_schema = if service.is_generic_proxy {
        build_generic_proxy_input_schema()
    } else {
        build_input_schema(endpoint)
    };
    McpToolDefinition {
        name,
        description,
        input_schema,
    }
}

/// Search ALL user tools (regardless of activation state) and return matches
/// plus the service IDs they belong to.
pub fn search_all_tools_ranked(
    services: &[McpToolService],
    query: &str,
    ranks: &HashMap<String, u32>,
) -> SearchResult {
    if let Some(service) = exact_connection_query(services, query) {
        let matches = service
            .endpoints
            .iter()
            .take(MAX_SEARCH_RESULTS)
            .map(|endpoint| search_tool_definition(service, endpoint))
            .collect();
        return SearchResult {
            matches,
            matched_service_ids: vec![service.service_id.clone()],
        };
    }

    // Models phrase queries freely ("skill search", "light state"), so match
    // each query word independently against the qualified tool name and the
    // service description, then rank tools that contain every word above
    // partial matches. Words are substrings so concatenated operation names
    // such as `getentitystate` still match "entity state". A connection ID is
    // a separate exact-match escape hatch; it must never become searchable
    // text because UUID substrings would pollute ordinary discovery.
    let matcher = ToolSearch::new(query);
    let mut candidates = Vec::new();
    for service in services {
        for endpoint in &service.endpoints {
            let tool = search_tool_definition(service, endpoint);
            if let Some(rank) = matcher.rank(&tool.name, &tool.description) {
                candidates.push((rank, service, endpoint));
            }
        }
    }
    candidates.sort_by_key(|row| std::cmp::Reverse(row.0));
    if !ranks.is_empty() {
        for tied in candidates.chunk_by_mut(|a, b| a.0 == b.0) {
            permute_same_group_slots(
                tied,
                |row| discovery_group(row.1),
                |row| preference_rank(row.1, ranks),
            );
        }
    }
    candidates.truncate(MAX_SEARCH_RESULTS);

    let mut matches = Vec::with_capacity(candidates.len());
    let mut matched_ids: HashSet<String> = HashSet::new();
    for (_, service, endpoint) in candidates {
        matched_ids.insert(service.service_id.clone());
        matches.push(search_tool_definition(service, endpoint));
    }

    SearchResult {
        matches,
        matched_service_ids: matched_ids.into_iter().collect(),
    }
}

// ---------------------------------------------------------------------------
// Meta-tool: nyx__list_connected_services
// ---------------------------------------------------------------------------

/// Summarize the connected services already loaded for an MCP caller.
#[cfg(test)]
pub fn list_connected_services(
    services: &[McpToolService],
    query: Option<&str>,
) -> serde_json::Value {
    list_connected_services_ranked(services, query, &HashMap::new(), "")
}

pub fn list_connected_services_ranked(
    services: &[McpToolService],
    query: Option<&str>,
    ranks: &HashMap<String, u32>,
    actor_user_id: &str,
) -> serde_json::Value {
    let query = query
        .map(str::trim)
        .filter(|query| !query.is_empty())
        .map(str::to_lowercase);
    let exact_service_id = query
        .as_deref()
        .and_then(|query| exact_connection_query(services, query))
        .map(|service| service.service_id.as_str());

    let mut ordered: Vec<_> = services.iter().collect();
    if !ranks.is_empty() {
        permute_same_group_slots(
            &mut ordered,
            |service| discovery_group(service),
            |service| preference_rank(service, ranks),
        );
    }
    let results: Vec<serde_json::Value> = ordered
        .into_iter()
        .filter(|service| {
            exact_service_id.is_some_and(|id| service.service_id == id)
                || (exact_service_id.is_none()
                    && query.as_ref().is_none_or(|query| {
                        service.service_name.to_lowercase().contains(query)
                            || service.service_slug.to_lowercase().contains(query)
                            || service.description.as_deref().is_some_and(|description| {
                                description.to_lowercase().contains(query)
                            })
                    }))
        })
        .map(|service| {
            let source = match &service.source {
                McpToolSource::Internal => "internal",
                McpToolSource::Platform { .. } => "platform",
                McpToolSource::UserManaged { .. } => "user_service",
            };
            let owner_kind = match &service.source {
                McpToolSource::UserManaged {
                    effective_owner_id, ..
                } => Some(if effective_owner_id == actor_user_id {
                    "personal"
                } else {
                    "organization"
                }),
                _ => None,
            };
            serde_json::json!({
                "service_id": service.service_id,
                "name": service.service_name,
                "slug": service.service_slug,
                "description": service.description,
                "category": service.service_category,
                "source": source,
                "owner_kind": owner_kind,
                "executable": service.executable,
                "tool_count": service.endpoints.len(),
                "preference_rank": preference_rank(service, ranks),
                "is_generic_proxy": service.is_generic_proxy,
            })
        })
        .collect();

    let count = results.len();
    serde_json::json!({ "services": results, "count": count })
}

// ---------------------------------------------------------------------------
// Meta-tool: nyx__discover_services
// ---------------------------------------------------------------------------

/// List services the user has NOT yet connected to.
pub async fn discover_services(
    db: &mongodb::Database,
    user_id: &str,
    query: Option<&str>,
    category: Option<&str>,
) -> AppResult<serde_json::Value> {
    discover_services_with_scope(db, user_id, query, category, None).await
}

/// Restricted API-key discovery hides connection state outside the effective
/// allowlist. None keeps the behavior for humans, unrestricted keys and SAs.
pub async fn discover_services_with_scope(
    db: &mongodb::Database,
    user_id: &str,
    query: Option<&str>,
    category: Option<&str>,
    api_key_scope: Option<&[String]>,
) -> AppResult<serde_json::Value> {
    // Load all old-model connections so an inactive row can distinguish an
    // explicit disconnect from an auto-connected service with no row.
    let connections: Vec<UserServiceConnection> = if api_key_scope.is_some() {
        vec![]
    } else {
        db.collection::<UserServiceConnection>(CONNECTIONS)
            .find(doc! { "user_id": user_id })
            .await?
            .try_collect()
            .await?
    };

    let connected_ids: HashSet<&str> = connections
        .iter()
        .filter(|connection| connection.is_active)
        .map(|connection| connection.service_id.as_str())
        .collect();
    let connection_ids: HashSet<&str> = connections
        .iter()
        .map(|connection| connection.service_id.as_str())
        .collect();

    let grants =
        crate::services::platform_key_service::OwnerGrants::load_for_listing(db, user_id).await?;
    // Load new-model AI Services -- exclude catalog services already provisioned
    let user_services: Vec<UserService> = if let Some(allowed) = api_key_scope {
        super::catalog_discovery_service::agent_services_with_memberships(
            db,
            user_id,
            Some(allowed),
            grants.memberships(),
        )
        .await?
    } else {
        crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
            .find(doc! { "user_id": user_id, "is_active": true })
            .await?
            .try_collect()
            .await?
    };

    let user_service_catalog_ids: HashSet<&str> = user_services
        .iter()
        .filter_map(|us| us.catalog_service_id.as_deref())
        .collect();
    let user_service_slugs: HashSet<&str> =
        user_services.iter().map(|us| us.slug.as_str()).collect();

    let mut filter = doc! {
        "is_active": true,
        "service_category": { "$ne": "provider" },
        "$and": [super::catalog_service::visibility_filter(
            user_id,
            &grants
                .readable_owner_ids()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
        )],
        "$nor": [
            { "service_category": "internal", "slug": { "$regex": "^platform-" } },
        ],
    };
    filter.extend(legacy_http_service_type_filter());
    if let Some(cat) = category {
        if cat == "provider" {
            return Ok(serde_json::json!({ "services": [], "count": 0 }));
        }
        filter.insert("service_category", cat);
    }

    let all_services: Vec<DownstreamService> = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find(filter)
        .await?
        .try_collect()
        .await?;

    let candidates: Vec<serde_json::Value> = all_services
        .iter()
        .filter(|svc| {
            // Already connected via old model
            if connected_ids.contains(svc.id.as_str()) {
                return false;
            }
            // Credential-free services are auto-connected unless an inactive
            // connection row records an explicit disconnect.
            if !svc.requires_user_credential && !connection_ids.contains(svc.id.as_str()) {
                return false;
            }
            // Already provisioned as a UserService (by catalog ID or slug match)
            if user_service_catalog_ids.contains(svc.id.as_str()) {
                return false;
            }
            if user_service_slugs.contains(svc.slug.as_str()) {
                return false;
            }
            match query {
                None => true,
                Some(q) => {
                    let q_lower = q.to_lowercase();
                    svc.name.to_lowercase().contains(&q_lower)
                        || svc.slug.to_lowercase().contains(&q_lower)
                        || svc
                            .description
                            .as_deref()
                            .is_some_and(|d| d.to_lowercase().contains(&q_lower))
                }
            }
        })
        .map(|svc| {
            serde_json::json!({
                "service_id": svc.id,
                "name": svc.name,
                "slug": svc.slug,
                "description": svc.description,
                "category": svc.service_category,
                "requires_credential": svc.requires_user_credential,
            })
        })
        .collect();

    let providers = crate::services::platform_key_service::load_providers(db).await?;
    let mut results = Vec::with_capacity(candidates.len());
    for mut result in candidates {
        let Some(service) = all_services
            .iter()
            .find(|s| result["service_id"].as_str() == Some(&s.id))
        else {
            continue;
        };
        let provider = service
            .provider_config_id
            .as_ref()
            .and_then(|id| providers.get(id));
        let available = crate::services::platform_key_service::available_with_grants(
            service, provider, user_id, &grants,
        );
        // The shared query admits platform-key-enabled candidates before live
        // grant resolution. Like REST catalog listing, hide another owner's
        // private template when that platform key is unavailable to the actor.
        if service.visibility == "private" && service.created_by != user_id && !available {
            continue;
        }
        if let Some(inference) = crate::services::inference_service::view(
            service,
            provider.map(|p| p.slug.as_str()),
            available,
        ) {
            result["inference"] =
                serde_json::to_value(inference).map_err(|e| AppError::Internal(e.to_string()))?;
        }
        result["capabilities"] =
            serde_json::to_value(crate::services::inference_service::capabilities(service))
                .map_err(|e| AppError::Internal(e.to_string()))?;
        result["platform_key"] = serde_json::json!({ "available": available,
            "pricing": service.billing.as_ref().and_then(|b| b.platform_key_pricing.as_ref()).map(crate::services::inference_service::LanePricingView::from) });
        result["byok_pricing"] = serde_json::json!(
            service
                .billing
                .as_ref()
                .and_then(|b| b.byok_pricing.as_ref())
                .map(crate::services::inference_service::LanePricingView::from)
        );
        results.push(result);
    }
    let count = results.len();
    Ok(serde_json::json!({ "services": results, "count": count }))
}

// ---------------------------------------------------------------------------
// Meta-tool: nyx__connect_service
// ---------------------------------------------------------------------------

/// Accept the array contract and a comma/space-separated shorthand for MCP callers.
/// Scope normalization and provider validation remain in connect_link_service::create.
pub(crate) fn parse_connect_scopes(value: Option<&serde_json::Value>) -> AppResult<Vec<String>> {
    match value {
        None => Ok(Vec::new()),
        Some(serde_json::Value::String(raw)) => Ok(vec![raw.clone()]),
        Some(serde_json::Value::Array(values)) => values
            .iter()
            .map(|value| {
                value.as_str().map(str::to_string).ok_or_else(|| {
                    AppError::ValidationError("scopes must contain only strings".to_string())
                })
            })
            .collect(),
        _ => Err(AppError::ValidationError(
            "scopes must be an array of strings or a comma/space-separated string".to_string(),
        )),
    }
}

/// Connect the user to a service from within the MCP client.
#[allow(clippy::too_many_arguments)]
pub async fn connect_service_with_binding(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    node_ws_manager: &crate::services::node_ws_manager::NodeWsManager,
    user_id: &str,
    service_id: &str,
    credential: Option<&str>,
    credential_label: Option<&str>,
    frontend_url: &str,
    requested_by: Option<&str>,
    scopes: &[String],
    use_platform_key: bool,
) -> AppResult<serde_json::Value> {
    if !use_platform_key {
        return connect_service(
            db,
            encryption_keys,
            node_ws_manager,
            user_id,
            service_id,
            credential,
            credential_label,
            frontend_url,
            requested_by,
            scopes,
        )
        .await;
    }
    if credential.is_some() || !scopes.is_empty() {
        return Err(AppError::ValidationError(
            "Platform key selection is exclusive with credentials and OAuth scopes".to_string(),
        ));
    }
    let catalog = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "_id": service_id, "is_active": true })
        .await?
        .ok_or_else(|| AppError::NotFound("Service not found".to_string()))?;
    super::catalog_service::require_connection_access(db, user_id, &catalog).await?;
    let created = crate::services::unified_key_service::create_platform_key(
        db,
        user_id,
        user_id,
        &catalog.slug,
        credential_label.unwrap_or(&catalog.name),
        None,
        false,
        None,
    )
    .await?;
    Ok(
        serde_json::json!({ "status": "connected", "service_name": catalog.name,
        "service_id": created.service.id, "service_slug": created.service.slug,
        "credential_binding": "platform", "connected_at": created.service.created_at.to_rfc3339() }),
    )
}

#[allow(clippy::too_many_arguments)]
pub async fn connect_service(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    node_ws_manager: &crate::services::node_ws_manager::NodeWsManager,
    user_id: &str,
    service_id: &str,
    credential: Option<&str>,
    credential_label: Option<&str>,
    frontend_url: &str,
    requested_by: Option<&str>,
    scopes: &[String],
) -> AppResult<serde_json::Value> {
    let service = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "_id": service_id, "is_active": true })
        .await?
        .ok_or_else(|| AppError::NotFound("Service not found".to_string()))?;

    super::catalog_service::require_connection_access(db, user_id, &service).await?;
    let has_credential = credential.is_some_and(|value| !value.trim().is_empty());
    if !scopes.is_empty() && has_credential {
        return Err(AppError::ValidationError(
            "Additional OAuth scopes require a hosted connection; omit credential".to_string(),
        ));
    }
    if (service.requires_user_credential || !scopes.is_empty()) && !has_credential {
        let created = connect_link_service::create(
            db,
            connect_link_service::CreateInput {
                assistant_intent_locked: false,
                scopes: scopes.to_vec(),
                user_id: user_id.to_string(),
                service_slug: service.slug,
                use_platform_key: None,
                label: credential_label.map(str::to_string),
                requested_by: requested_by.map(str::to_string),
                callback_url: None,
                ttl_secs: None,
                oauth_client_id: None,
                endpoint_url: None,
            },
        )
        .await?;
        let connect_url =
            connect_link_service::build_connect_url(frontend_url, &created.raw_token)?;
        return Ok(serde_json::json!({
            "status": "pending_connection",
            "connect_url": connect_url,
            "connect_link_id": created.link.id,
            "expires_at": created.link.expires_at.to_rfc3339(),
            "service_id": created.link.service_id,
            "service_slug": created.link.service_slug,
            "scopes": created.link.scopes,
            "instructions": "Open this URL in a browser to connect the service, then call nyx__wait_for_connection with connect_link_id.",
        }));
    }

    let result = connection_service::connect_user(
        db,
        encryption_keys,
        node_ws_manager,
        user_id,
        service_id,
        credential,
        credential_label,
    )
    .await?;

    Ok(serde_json::json!({
        "status": "connected",
        "service_name": result.service_name,
        "connected_at": result.connected_at.to_rfc3339(),
        "credential_verification": if has_credential {Some(crate::services::credential_verification::VerificationView::unverified("legacy_connection_check_unavailable",false))}else{None},
    }))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Separate from the stable operation catalog digest used by existing clients.
pub fn skills_manifest_digest(services: &[McpToolService]) -> String {
    use sha2::{Digest, Sha256};
    let mut entries: Vec<_> = services
        .iter()
        .map(|s| {
            (
                &s.service_id,
                &s.recommended_skills,
                &s.recommended_skill_refs,
            )
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    format!(
        "v1:{}",
        hex::encode(Sha256::digest(
            serde_json::to_vec(&("nyxid.mcp-skills-manifest.v1", entries))
                .expect("skill manifest serializes")
        ))
    )
}

pub async fn unpublished_tool(
    db: &mongodb::Database,
    tool_name: &str,
    services: &[McpToolService],
    unpublished_services: &[McpToolService],
) -> AppResult<bool> {
    let Some((slug, name)) = tool_name.split_once("__") else {
        return Ok(false);
    };
    let Some(service) = services
        .iter()
        .chain(unpublished_services)
        .find(|s| s.service_slug == slug)
    else {
        return Ok(false);
    };
    let catalog_id = match &service.source {
        McpToolSource::Platform {
            downstream_service_id,
        } => Some(downstream_service_id.as_str()),
        McpToolSource::UserManaged {
            catalog_service_id, ..
        } => catalog_service_id.as_deref(),
        _ => None,
    };
    let Some(id) = catalog_id else {
        return Ok(false);
    };
    if db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! {"_id":id,"offering_kind":"tool"})
        .await?
        .is_none()
    {
        return Ok(false);
    }
    let endpoint = db
        .collection::<ServiceEndpoint>(SERVICE_ENDPOINTS)
        .find_one(doc! {"service_id":id,"name":name})
        .await?;
    Ok(endpoint.is_some_and(|e| {
        !e.is_active
            || e.publication != crate::models::service_endpoint::PublicationState::Published
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn catalog_argument_signatures_are_bounded() {
        use crate::services::mcp_signatures::signature;
        let mut total = 0;
        let mut records = 0;
        let mut unknown = 0;
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("specs/catalog");
        for file in std::fs::read_dir(directory).unwrap() {
            let path = file.unwrap().path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let spec = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            let parsed = super::openapi_parser::parse_hosted_openapi_spec_value(&spec).unwrap();
            for endpoint in super::parsed_endpoints_to_mcp(parsed).endpoints {
                let ty = signature(&super::build_input_schema(&endpoint));
                assert!(ty.len() <= 512, "{path:?} {}: {ty}", endpoint.name);
                match ty.as_str() {
                    "Record<string, unknown>" => records += 1,
                    "unknown" => unknown += 1,
                    _ => assert!(
                        ty.starts_with("{ ") && ty.ends_with(" }"),
                        "{path:?} {}: {ty}",
                        endpoint.name
                    ),
                }
                total += 1;
            }
        }
        assert!(total > 0);
        eprintln!("{total} operations, {records} records, {unknown} unknown");
    }

    #[test]
    fn supervisor_unconfirmed_outcome_preserves_wire_status_and_response_validation_failure() {
        let mut response = super::tool_response(200, Some("application/json"), br#"{"code":999}"#);
        response.body_error = Some(super::ToolResponseBodyError::SupervisorWriteUnconfirmed);
        assert!(response.is_supervisor_write_unconfirmed());
        assert!(!response.is_policy_refusal());
        assert_eq!(response.wire_downstream_status(), Some(200));
        assert_eq!(
            response.response_body_error_code(),
            Some("response_validation_failed")
        );
        assert_eq!(response.product_error_code(), None);
    }

    #[test]
    fn structured_policy_origin_cannot_be_inferred_from_downstream_json() {
        let refusal = serde_json::json!({"error":"acknowledgement_required","acknowledgement_id":"server-card"});
        let downstream = super::tool_response(
            409,
            Some("application/json"),
            refusal.to_string().as_bytes(),
        );
        assert!(!downstream.is_policy_refusal());
        let trusted = super::ToolResponse::policy_refusal(refusal.clone());
        assert!(trusted.is_policy_refusal());
        assert_eq!(trusted.status, downstream.status);
        assert_eq!(trusted.text, downstream.text);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&trusted.text).unwrap(),
            refusal
        );
    }

    #[tokio::test]
    async fn admitted_artifact_direct_reader_keeps_raw_usage_and_strict_body_failures() {
        use axum::{Router, routing::get};
        let router = Router::new()
            .route("/valid", get(|| async { br#"{"success":true}"#.to_vec() }))
            .route(
                "/malformed",
                get(|| async { (axum::http::StatusCode::BAD_GATEWAY, vec![0xff_u8, 0xfe]) }),
            )
            .route(
                "/overlimit",
                get(|| async {
                    // A valid multibyte character split by the retained cap+1 prefix.
                    let mut bytes = vec![b' '; 4];
                    bytes.extend_from_slice("€".as_bytes());
                    bytes.extend_from_slice(&[b' '; 57]);
                    bytes
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = reqwest::Client::new();
        let service = crate::models::downstream_service::test_helpers::dummy_service();
        for (path, limit, status, malformed, overlimit) in [
            ("valid", 100, 200, false, false),
            ("malformed", 100, 502, true, false),
            ("overlimit", 4, 200, false, true),
        ] {
            let downstream = client.get(format!("{base}/{path}")).send().await.unwrap();
            assert_eq!(downstream.status().as_u16(), status);
            let (body, received) = read_bounded_tool_body(downstream, limit).await.unwrap();
            let usage = mcp_artifact_usage(&body, received, 7, &service, path, status);
            assert_eq!(usage.bytes, 7 + received as i64);
            assert_eq!(usage.requests, 1);
            assert_eq!(usage.tokens, 0);
            let allocation = body.as_ptr();
            if overlimit {
                assert_eq!(body.len(), limit + 1);
                assert!(received >= body.len() && received <= 64);
                assert!(std::str::from_utf8(&body).is_err());
            } else {
                assert_eq!(received, body.len());
            }
            let response = owned_tool_response(status, None, body, Some(limit), true);
            assert_eq!(response.status, status);
            assert!(matches!(response.origin, ToolResponseOrigin::Downstream));
            assert!(!response.is_policy_refusal());
            assert_eq!(response.is_malformed_utf8(), malformed);
            assert_eq!(response.is_body_too_large(), overlimit);
            assert!(response.media.is_none());
            if malformed || overlimit {
                assert!(response.text.is_empty());
                assert_eq!(response.text.capacity(), 0);
            } else {
                assert_eq!(response.text, r#"{"success":true}"#);
                assert_eq!(response.text.as_ptr(), allocation);
            }
        }
        server.abort();

        // The explicit opt-in leaves ordinary bounded text replacement intact.
        let ordinary = owned_tool_response(200, None, vec![0xff, b'x'], Some(100), false);
        assert_eq!(ordinary.text, "\u{fffd}x");
        assert!(!ordinary.is_malformed_utf8());
        assert!(!ordinary.is_body_too_large());
        // Strict artifact reads never duplicate even an image-shaped body.
        let image = owned_tool_response(
            200,
            Some("image/png"),
            b"\x89PNG\r\n\x1a\n".to_vec(),
            Some(100),
            true,
        );
        assert!(image.is_malformed_utf8());
        assert!(image.media.is_none());
        let mut token_service = service;
        token_service.billing = Some(crate::models::service_billing::ServiceBilling {
            platform_key_pricing: Some(
                serde_json::from_value(serde_json::json!({
                    "metric":"tokens", "credits_per_unit":"1"
                }))
                .unwrap(),
            ),
            ..Default::default()
        });
        let malformed_usage = mcp_artifact_usage(&[0xff], 4096, 7, &token_service, "", 200);
        assert_eq!(malformed_usage.bytes, 4103);
        assert!(malformed_usage.tokens > 0);
        let reported = br#"{"usage":{"total_tokens":57,"prompt_tokens":50,"completion_tokens":7}}"#;
        let valid_usage = mcp_artifact_usage(reported, reported.len(), 7, &token_service, "", 200);
        assert_eq!(valid_usage.bytes, 7 + reported.len() as i64);
        assert_eq!(valid_usage.tokens, 57);
    }

    #[tokio::test]
    async fn admitted_artifact_node_complete_and_stream_keep_status_usage_and_cap_precedence() {
        use crate::services::node_ws_manager::{NodeProxyResponse, StreamChunk};
        let service = crate::models::downstream_service::test_helpers::dummy_service();
        for (body, limit, malformed, overlimit) in [
            (br#"{"success":true}"#.to_vec(), 100, false, false),
            (vec![0xff, 0xfe], 100, true, false),
            (
                [b"    ".as_slice(), "€".as_bytes(), &[b'x'; 57]].concat(),
                4,
                false,
                true,
            ),
        ] {
            let complete = NodeProxyResponse {
                request_id: "node-result".into(),
                status: 503,
                headers: vec![("content-type".into(), "application/json".into())],
                body: body.clone(),
            };
            // Node completion settles the whole received body before conversion.
            let usage = mcp_artifact_usage(
                &complete.body[..complete.body.len().min(limit + 1)],
                complete.body.len(),
                7,
                &service,
                "executions/op/result",
                complete.status,
            );
            assert_eq!(usage.bytes, 7 + body.len() as i64);
            assert_eq!(usage.requests, 1);
            let response = owned_tool_response(
                complete.status,
                header_value(&complete.headers, "content-type"),
                complete.body,
                Some(limit),
                true,
            );
            assert_eq!(response.status, 503);
            assert!(matches!(response.origin, ToolResponseOrigin::Downstream));
            assert_eq!(response.is_malformed_utf8(), malformed);
            assert_eq!(response.is_body_too_large(), overlimit);
            assert!(response.media.is_none());

            let (tx, rx) = tokio::sync::mpsc::channel(4);
            tx.send(StreamChunk::Start {
                status: 503,
                headers: vec![],
            })
            .await
            .unwrap();
            tx.send(StreamChunk::Data(body.clone())).await.unwrap();
            if overlimit {
                // This queued chunk is never consumed or billed after the cap.
                tx.send(StreamChunk::Data(vec![b'z'; 17])).await.unwrap();
            }
            tx.send(StreamChunk::End).await.unwrap();
            drop(tx);
            let (status, _, retained, received) =
                collect_node_stream_response(rx, Some(limit)).await.unwrap();
            assert_eq!(received, body.len());
            assert_eq!(retained.len(), body.len().min(limit + 1));
            if overlimit {
                assert!(received > retained.len());
            }
            let usage = mcp_artifact_usage(
                &retained,
                received,
                7,
                &service,
                "executions/op/result",
                status,
            );
            assert_eq!(usage.bytes, 7 + body.len() as i64);
            assert_eq!(usage.requests, 1);
            let response = owned_tool_response(status, None, retained, Some(limit), true);
            assert_eq!(response.status, 503);
            assert!(matches!(response.origin, ToolResponseOrigin::Downstream));
            assert_eq!(response.is_malformed_utf8(), malformed);
            assert_eq!(response.is_body_too_large(), overlimit);
            assert!(response.media.is_none());
            if malformed || overlimit {
                assert_eq!(response.text.capacity(), 0);
            }
        }
    }

    #[test]
    fn mcp_usage_estimates_only_token_services_and_preserves_reported_usage() {
        use crate::models::downstream_service::test_helpers::dummy_service;
        use crate::models::service_billing::{BillingMetric, ServiceBilling};
        let mut service = dummy_service();
        let body = br#"{"items":[{"name":"repository"}]}"#;
        let plain = super::mcp_platform_usage(body, 12, &service);
        assert_eq!(plain.tokens, 0);
        assert_eq!(plain.requests, 1);
        assert_eq!(plain.bytes, 12 + body.len() as i64);
        let reported = super::mcp_platform_usage(
            br#"{"usage":{"total_tokens":57,"prompt_tokens":50,"completion_tokens":7}}"#,
            12,
            &service,
        );
        assert_eq!(reported.tokens, 57);
        service.billing = Some(ServiceBilling {
            platform_key_pricing: Some(
                serde_json::from_value(
                    serde_json::json!({"metric":"tokens","credits_per_unit":"1"}),
                )
                .unwrap(),
            ),
            ..Default::default()
        });
        assert!(super::mcp_platform_usage(body, 12, &service).tokens > 0);
        service
            .billing
            .as_mut()
            .unwrap()
            .platform_key_pricing
            .as_mut()
            .unwrap()
            .metric = BillingMetric::Requests;
        assert_eq!(super::mcp_platform_usage(body, 12, &service).tokens, 0);
        service
            .billing
            .as_mut()
            .unwrap()
            .platform_key_pricing
            .as_mut()
            .unwrap()
            .components = vec![
            serde_json::from_value(
                serde_json::json!({"metric":"input_tokens", "credits_per_unit":"0.000000250001"}),
            )
            .unwrap(),
        ];
        assert!(super::mcp_platform_usage(body, 12, &service).tokens > 0);
        let images = super::mcp_platform_usage_for_path(
            br#"{"data":[{"url":"image"}],"usage":{"input_tokens":120,"output_tokens":20,"input_tokens_details":{"cached_tokens":100}}}"#,
            12, &service, "/v1/images/generations", 200,
        );
        assert_eq!(
            (
                images.input_tokens,
                images.output_tokens,
                images.cache_read_tokens,
                images.images
            ),
            (20, 20, 100, 1)
        );
    }

    #[test]
    fn mcp_retained_file_usage_counts_original_bytes_for_token_services() {
        use crate::models::downstream_service::test_helpers::dummy_service;
        use crate::models::service_billing::ServiceBilling;

        let mut service = dummy_service();
        service.billing = Some(ServiceBilling {
            platform_key_pricing: Some(
                serde_json::from_value(
                    serde_json::json!({"metric": "tokens", "credits_per_unit": "1"}),
                )
                .unwrap(),
            ),
            ..Default::default()
        });
        let file = vec![b'x'; 10 * 1024 * 1024];
        let handle = br#"{"attachment_id":"id","name":"large.bin","type":"application/octet-stream","size":10485760}"#;
        let file_usage = mcp_platform_usage_for_path(&file, 17, &service, "/files", 200);
        let handle_usage = mcp_platform_usage_for_path(handle, 17, &service, "/files", 200);
        assert_eq!(file_usage.bytes, 17 + file.len() as i64);
        assert_eq!(handle_usage.bytes, 17 + handle.len() as i64);
        assert!(file_usage.tokens > handle_usage.tokens);
    }

    use super::*;

    #[tokio::test]
    async fn google_custom_methods_reach_the_same_upstream_over_rest_and_mcp() {
        use crate::services::billing::route_inventory::{
            BillingIngress, BillingRoutePolicy, enforce_billing_egress_classification,
        };
        use crate::services::google_workspace::GoogleProduct;
        use axum::{
            Router,
            body::{Body, to_bytes},
            extract::{Path, State},
            http::{Method, Request, Uri},
            routing::any,
        };
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tower::ServiceExt;

        async fn rest(
            State((state, user_id)): State<(crate::AppState, String)>,
            Path((service_id, path)): Path<(String, String)>,
            request: Request<Body>,
        ) -> AppResult<axum::response::Response> {
            crate::handlers::proxy::proxy_request(
                State(state),
                crate::test_utils::test_auth_user(&user_id),
                Default::default(),
                Path((service_id, path)),
                request,
            )
            .await
        }
        let count = Arc::new(AtomicUsize::new(0));
        let upstream = Router::new().route(
            "/{*path}",
            any({
                let count = count.clone();
                move |method: Method, uri: Uri| {
                    count.fetch_add(1, Ordering::SeqCst);
                    async move {
                        axum::Json(serde_json::json!({"method":method.as_str(), "path":uri.path()}))
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
        let db = connect_test_database("google_editor_transports")
            .await
            .expect("MongoDB required");
        let user_id = uuid::Uuid::new_v4().to_string();
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &user_id,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let state = crate::test_utils::test_app_state(db.clone());
        let router = Router::new()
            .route("/proxy/{service_id}/{*path}", any(rest))
            .layer(axum::Extension(BillingRoutePolicy::Metered(
                BillingIngress::Proxy,
            )))
            .with_state((state.clone(), user_id.clone()));
        for (slug, operation, parameter) in [
            (
                "api-google-docs",
                "docs_batch_update_document",
                "documentId",
            ),
            (
                "api-google-sheets",
                "sheets_batch_update_spreadsheet",
                "spreadsheetId",
            ),
            (
                "api-google-slides",
                "slides_batch_update_presentation",
                "presentationId",
            ),
        ] {
            let endpoint = google_editor_endpoint(slug, operation);
            let path = endpoint.path.replace(&format!("{{{parameter}}}"), "doc");
            let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
            catalog.id = uuid::Uuid::new_v4().to_string();
            catalog.slug = slug.into();
            catalog.base_url = base_url.clone();
            catalog.service_category = "internal".into();
            catalog.requires_user_credential = false;
            catalog.proxy_operation_policy = Some(
                GoogleProduct::from_slug(slug)
                    .unwrap()
                    .operation_policy()
                    .unwrap(),
            );
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .insert_one(&catalog)
                .await
                .unwrap();
            for raw in [path.clone(), path.replace(':', "%3A")] {
                let request = Request::builder()
                    .method("POST")
                    .uri(format!("/proxy/{}{raw}", catalog.id))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"requests":[]}"#))
                    .unwrap();
                let response = router.clone().oneshot(request).await.unwrap();
                assert_eq!(
                    response.status(),
                    axum::http::StatusCode::OK,
                    "{slug}: {raw}"
                );
                let echo: serde_json::Value =
                    serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap())
                        .unwrap();
                assert_eq!(echo, serde_json::json!({"method":"POST","path":path}));
            }
            let mut service = make_service(&catalog.id, slug, slug, vec![]);
            service.proxy_operation_policy = catalog.proxy_operation_policy.clone();
            for generic in [false, true] {
                service.is_generic_proxy = generic;
                let generic_endpoint = build_generic_proxy_endpoint(slug);
                let selected = if generic {
                    &generic_endpoint
                } else {
                    &endpoint
                };
                let arguments = if generic {
                    serde_json::json!({"method":"POST","path":path,"body":{"requests":[]}})
                } else {
                    serde_json::json!({parameter:"doc","requests":[]})
                };
                let prepared = prepare_proxy_tool_call(&service, selected, &arguments).unwrap();
                let permit = enforce_billing_egress_classification(
                    Some(BillingRoutePolicy::Metered(BillingIngress::Mcp)),
                    BillingIngress::Mcp,
                )
                .unwrap();
                let (status, body) = execute_tool(
                    &state.http_client,
                    &db,
                    &state.encryption_keys,
                    &state.node_ws_manager,
                    &state.billing,
                    &user_id,
                    &user_id,
                    &service,
                    selected,
                    prepared,
                    &state.jwt_keys,
                    &state.config,
                    &state.connection_expiry_notifier,
                    &state.token_exchange_cache,
                    &state.cloud_response_cache,
                    &McpExecContext {
                        principal: Box::new(
                            crate::services::identity_service::PrincipalClaims::person(),
                        ),
                        strict_response_utf8: false,
                        execution_permission: None,
                        attachment_owner_key: false,
                        assistant_chat: None,
                        response_body_limit: None,
                        actor_user_id: None,
                        caller_token: None,
                        delegation_restrictions: Default::default(),
                        attribution: None,
                        org_agent_access: None,
                        agent_owner: None,
                        operation_scopes: None,
                        api_key_id: None,
                        api_key_credential_id: None,
                        allow_all_nodes: true,
                        allowed_node_ids: &[],
                    },
                    permit,
                )
                .await
                .unwrap();
                assert_eq!(status, 200);
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&body).unwrap(),
                    serde_json::json!({"method":"POST","path":path})
                );
            }
            let before = count.load(Ordering::SeqCst);
            for invalid in [
                path.replace(":batchUpdate", ":other"),
                path.replace("doc:batchUpdate", ":batchUpdate"),
                path.replace(":", "%253A"),
                path.replace("doc:", "doc%2Fother:"),
                path.replace("doc:", "doc%252Fother:"),
            ] {
                let response = router
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri(format!("/proxy/{}{invalid}", catalog.id))
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert!(response.status().is_client_error(), "{invalid}");
            }
            assert_eq!(
                count.load(Ordering::SeqCst),
                before,
                "denials must precede upstream dispatch"
            );
        }
        let sheets = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! {"slug": "api-google-sheets"})
            .await
            .unwrap()
            .unwrap();
        let range_path = "/v4/spreadsheets/doc/values/Sheet1%21A1%3AB2";
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/proxy/{}{range_path}", sheets.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let echo: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(echo["path"], range_path);

        let mut legacy = crate::models::downstream_service::test_helpers::dummy_service();
        legacy.id = uuid::Uuid::new_v4().to_string();
        legacy.slug = "llm-google-ai".into();
        legacy.base_url = format!("{base_url}/v1beta");
        legacy.service_category = "internal".into();
        legacy.requires_user_credential = false;
        assert!(legacy.proxy_operation_policy.is_none());
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&legacy)
            .await
            .unwrap();
        let response = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/proxy/{}/models/gemini:generateContent",
                        legacy.id
                    ))
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let echo: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(echo["path"], "/v1beta/models/gemini:generateContent");
        assert_eq!(count.load(Ordering::SeqCst), 14);
        server.abort();
    }
    fn google_editor_endpoint(slug: &str, name: &str) -> McpToolEndpoint {
        let spec = crate::services::catalog_spec_registry::spec_for_slug(slug).unwrap();
        let endpoint = crate::services::openapi_parser::parse_openapi_spec_value(&spec)
            .unwrap()
            .into_iter()
            .find(|endpoint| endpoint.name == name)
            .unwrap();
        McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: name.to_string(),
            name: endpoint.name,
            method: endpoint.method,
            path: endpoint.path,
            parameters: endpoint.parameters,
            request_body_schema: endpoint.request_body_schema,
            request_content_type: endpoint.request_content_type,
            request_body_required: endpoint.request_body_required,
            response: endpoint.response,
            ..make_endpoint(name, "Google editor")
        }
    }

    #[test]
    fn sheets_ranges_schema_and_query_array_styles() {
        let mut endpoint = google_editor_endpoint("api-google-sheets", "sheets_get_spreadsheet");
        let ranges = &build_input_schema(&endpoint)["properties"]["ranges"];
        assert_eq!(ranges["type"], "array");
        assert_eq!(ranges["items"]["type"], "string");
        let arguments = serde_json::json!({"spreadsheetId":"example", "ranges":["A,B","C&D"]});
        for (style, explode, expected) in [
            (None, None, "ranges=A%2CB&ranges=C%26D"),
            (Some("form"), Some(false), "ranges=A%2CB,C%26D"),
            (Some("spaceDelimited"), None, "ranges=A%2CB%20C%26D"),
            (Some("pipeDelimited"), None, "ranges=A%2CB%7CC%26D"),
        ] {
            let parameter = endpoint
                .parameters
                .as_mut()
                .unwrap()
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|p| p["name"] == "ranges")
                .unwrap();
            parameter["style"] = serde_json::json!(style);
            parameter["explode"] = serde_json::json!(explode);
            let (_, _, query, _, _) = build_proxy_args(&endpoint, &arguments).unwrap();
            assert_eq!(query.as_deref(), Some(expected));
        }
        for bad in [
            serde_json::json!(false),
            serde_json::json!([42]),
            serde_json::json!([{"private":"data"}]),
        ] {
            let args = serde_json::json!({"spreadsheetId":"example","ranges":bad});
            let err = build_proxy_args(&endpoint, &args).unwrap_err();
            assert!(
                matches!(err, AppError::BadRequest(message) if message.contains("ranges") && !message.contains("private"))
            );
        }
    }

    #[test]
    fn google_editor_batch_update_rest_generic_and_typed_paths_agree() {
        use crate::services::google_workspace::GoogleProduct;
        use crate::services::proxy_authorization::{
            CanonicalPath, authorize_proxy_operation_fields,
        };
        for (slug, name, parameter, path, origin) in [
            (
                "api-google-docs",
                "docs_batch_update_document",
                "documentId",
                "/v1/documents/id:batchUpdate",
                "https://docs.googleapis.com",
            ),
            (
                "api-google-sheets",
                "sheets_batch_update_spreadsheet",
                "spreadsheetId",
                "/v4/spreadsheets/id:batchUpdate",
                "https://sheets.googleapis.com",
            ),
            (
                "api-google-slides",
                "slides_batch_update_presentation",
                "presentationId",
                "/v1/presentations/id:batchUpdate",
                "https://slides.googleapis.com",
            ),
        ] {
            let endpoint = google_editor_endpoint(slug, name);
            let mut service = make_service(slug, slug, slug, vec![]);
            service.proxy_operation_policy = Some(
                GoogleProduct::from_slug(slug)
                    .unwrap()
                    .operation_policy()
                    .unwrap(),
            );
            let args = serde_json::json!({parameter: "id", "requests": []});
            let typed = prepare_exact_proxy_tool_call(&service, &endpoint, &args, None).unwrap();
            service.is_generic_proxy = true;
            let generic = prepare_proxy_tool_call(
                &service,
                &build_generic_proxy_endpoint(slug),
                &serde_json::json!({"method":"POST", "path":path, "body":{"requests":[]}}),
            )
            .unwrap();
            let rest = CanonicalPath::from_rest_decoded(path).unwrap();
            authorize_proxy_operation_fields(
                slug,
                slug,
                service.proxy_operation_policy.as_ref(),
                "POST",
                &rest,
            )
            .unwrap();
            assert_eq!(
                typed.path,
                crate::services::proxy_authorization::authorize_proxy_operation_fields(
                    slug,
                    slug,
                    service.proxy_operation_policy.as_ref(),
                    "POST",
                    &rest
                )
                .unwrap()
            );
            assert_eq!(generic.path, typed.path);
            assert_eq!(typed.body, generic.body);
            let url = reqwest::Client::new()
                .post(format!("{origin}/{}", typed.path))
                .build()
                .unwrap()
                .url()
                .clone();
            assert_eq!(url.origin().ascii_serialization(), origin);
            assert_eq!(url.path(), path);
            assert!(url.username().is_empty());
            assert!(url.query().is_none());
            assert!(url.fragment().is_none());
        }
    }

    #[test]
    fn google_editor_mcp_rejects_custom_method_smuggling_before_approval() {
        use crate::services::google_workspace::GoogleProduct;
        let mut service = make_service("docs", "Docs", "api-google-docs", vec![]);
        service.proxy_operation_policy = Some(GoogleProduct::Docs.operation_policy().unwrap());
        let endpoint = google_editor_endpoint("api-google-docs", "docs_batch_update_document");
        for id in [
            "",
            "id:other",
            "id%3Aother",
            "id%253Aother",
            "id/other",
            "id%2Fother",
            "id\\other",
            "..",
            "id?query",
            "id#fragment",
        ] {
            assert!(
                prepare_exact_proxy_tool_call(
                    &service,
                    &endpoint,
                    &serde_json::json!({"documentId":id,"requests":[]}),
                    None
                )
                .is_err(),
                "{id}"
            );
        }
        service.is_generic_proxy = true;
        let generic = build_generic_proxy_endpoint("Docs");
        for path in [
            "/v1/documents/id:other",
            "/v1/documents/:batchUpdate",
            "/v1/documents/id%3AbatchUpdate",
            "/v1/documents/id%253AbatchUpdate",
            "/v1/documents/id%2Fx:batchUpdate",
        ] {
            assert!(
                prepare_proxy_tool_call(
                    &service,
                    &generic,
                    &serde_json::json!({"method":"POST","path":path,"body":{"requests":[]}})
                )
                .is_err(),
                "{path}"
            );
        }
    }

    #[test]
    fn selected_typed_operation_cannot_shift_to_another_allowlisted_custom_method() {
        use crate::models::downstream_service::ProxyOperationRule;
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            method: "POST".into(),
            path: "/v1/items/{id}".into(),
            parameters: Some(serde_json::json!([{"name":"id","in":"path","required":true}])),
            ..make_endpoint("plain_write", "Write item")
        };
        let mut service = make_service("s", "S", "s", vec![]);
        service.proxy_operation_policy = Some(ProxyOperationPolicy {
            rules: vec![
                ProxyOperationRule {
                    method: "POST".into(),
                    path_template: "/v1/items/{id}".into(),
                    ..Default::default()
                },
                ProxyOperationRule {
                    method: "POST".into(),
                    path_template: "/v1/items/{id}:other".into(),
                    ..Default::default()
                },
            ],
        });
        let shifted = crate::services::proxy_authorization::CanonicalPath::from_mcp_literal(
            "/v1/items/id:other",
        )
        .unwrap();
        crate::services::proxy_authorization::authorize_proxy_operation_fields(
            "s",
            "s",
            service.proxy_operation_policy.as_ref(),
            "POST",
            &shifted,
        )
        .unwrap();
        assert!(
            prepare_exact_proxy_tool_call(
                &service,
                &endpoint,
                &serde_json::json!({"id":"id:other"}),
                None
            )
            .is_err()
        );
        let other = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            path: "/v1/items/{id}:other".into(),
            ..endpoint
        };
        prepare_exact_proxy_tool_call(&service, &other, &serde_json::json!({"id":"id"}), None)
            .unwrap();
    }

    #[test]
    fn sheets_mcp_validates_a1_values_on_the_server() {
        use crate::services::google_workspace::GoogleProduct;
        for (name, method, suffix) in [
            ("sheets_get_values", "GET", ""),
            ("sheets_update_values", "PUT", ""),
            ("sheets_append_values", "POST", ":append"),
            ("sheets_clear_values", "POST", ":clear"),
        ] {
            let endpoint = google_editor_endpoint("api-google-sheets", name);
            let mut service = make_service("s", "Sheets", "api-google-sheets", vec![]);
            service.proxy_operation_policy =
                Some(GoogleProduct::Sheets.operation_policy().unwrap());
            for range in ["Sheet1!A1:B2", "'Quarter 1'!A1:B2"] {
                let args = match name {
                    "sheets_get_values" => serde_json::json!({"spreadsheetId":"id","range":range}),
                    "sheets_clear_values" => {
                        serde_json::json!({"spreadsheetId":"id","range":range,"body":{}})
                    }
                    _ => {
                        serde_json::json!({"spreadsheetId":"id","range":range,"valueInputOption":"RAW","body":{"values":[["x"]]}})
                    }
                };
                let typed =
                    prepare_exact_proxy_tool_call(&service, &endpoint, &args, None).unwrap();
                let mut percent_title_args = args.clone();
                percent_title_args["range"] = serde_json::json!("'Q1 100%'!A1:B2");
                assert!(matches!(
                    prepare_exact_proxy_tool_call(&service, &endpoint, &percent_title_args, None),
                    Err(AppError::BadRequest(_))
                ));
                let expected = format!("/v4/spreadsheets/id/values/{range}{suffix}");
                let rest = crate::services::proxy_authorization::CanonicalPath::from_rest_decoded(
                    &expected,
                )
                .unwrap();
                assert_eq!(
                    typed.path,
                    crate::services::proxy_authorization::authorize_proxy_operation_fields(
                        "s",
                        "s",
                        service.proxy_operation_policy.as_ref(),
                        method,
                        &rest
                    )
                    .unwrap()
                );
                service.is_generic_proxy = true;
                let generic = prepare_proxy_tool_call(
                    &service,
                    &build_generic_proxy_endpoint("Sheets"),
                    &serde_json::json!({"method":method,"path":expected}),
                )
                .unwrap();
                assert_eq!(generic.path, typed.path);
                service.is_generic_proxy = false;
            }
            let mut args = serde_json::json!({"spreadsheetId":"id","range":"A1:B2:clear","valueInputOption":"RAW","body":{"values":[["x"]]}});
            if name == "sheets_get_values" {
                args = serde_json::json!({"spreadsheetId":"id","range":"A1:B2:clear"});
            } else if name == "sheets_clear_values" {
                args = serde_json::json!({"spreadsheetId":"id","range":"A1:B2:clear","body":{}});
            }
            assert!(matches!(
                prepare_exact_proxy_tool_call(&service, &endpoint, &args, None),
                Err(AppError::NotFound(_))
            ));
        }
    }

    #[test]
    fn generic_proxy_policy_encoded_paths_preserve_canonical_scope_effects_and_admission() {
        use crate::models::agent_operation_scope::{
            AgentOperationScope, OperationScopes, ScopedOperation,
        };
        use crate::services::google_workspace::GoogleProduct;
        use nyxid_permissions::{ValueRule, values::InputRules};
        use std::collections::BTreeMap;

        let mut service = make_service("drive-svc", "Google Drive", "api-google-drive", vec![]);
        service.is_generic_proxy = true;
        service.proxy_operation_policy = Some(GoogleProduct::Drive.operation_policy().unwrap());
        service.durable_endpoint_metadata.insert(
            GENERIC_PROXY_ENDPOINT_ID.to_string(),
            McpDurableEndpointMetadata {
                generic_spec_key: Some("google-drive"),
                ..Default::default()
            },
        );
        let generic = build_generic_proxy_endpoint("Google Drive");

        for (method, raw_path, expected_wire, expected_policy, expected_destructive) in [
            (
                "GET",
                "/v4/spreadsheets/book/values/A1:E2",
                "v4/spreadsheets/book/values/A1%3AE2",
                "/v4/spreadsheets/book/values/A1:E2",
                false,
            ),
            (
                "GET",
                "/v4/spreadsheets/book/values/费用!A1:Q3",
                "v4/spreadsheets/book/values/%E8%B4%B9%E7%94%A8%21A1%3AQ3",
                "/v4/spreadsheets/book/values/费用!A1:Q3",
                false,
            ),
            (
                "GET",
                "/v4/spreadsheets/book/values/跟进",
                "v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B",
                "/v4/spreadsheets/book/values/跟进",
                false,
            ),
            (
                "GET",
                "/v4/spreadsheets/book/values/'Sheet'!A1:E2",
                "v4/spreadsheets/book/values/%27Sheet%27%21A1%3AE2",
                "/v4/spreadsheets/book/values/'Sheet'!A1:E2",
                false,
            ),
            (
                "PUT",
                "/v4/spreadsheets/book/values/A1:E2",
                "v4/spreadsheets/book/values/A1%3AE2",
                "/v4/spreadsheets/book/values/A1:E2",
                true,
            ),
            (
                "POST",
                "/v4/spreadsheets/book/values/Sheet1!A1:append",
                "v4/spreadsheets/book/values/Sheet1%21A1:append",
                "/v4/spreadsheets/book/values/Sheet1!A1:append",
                true,
            ),
            (
                "POST",
                "/v4/spreadsheets/book/values/Sheet1!A1:append?insertDataOption=INSERT_ROWS",
                "v4/spreadsheets/book/values/Sheet1%21A1:append",
                "/v4/spreadsheets/book/values/Sheet1!A1:append",
                false,
            ),
            (
                "POST",
                "/v4/spreadsheets/book/values/跟进:append",
                "v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B:append",
                "/v4/spreadsheets/book/values/跟进:append",
                true,
            ),
            (
                "POST",
                "/v4/spreadsheets/book/values/跟进:append?insertDataOption=INSERT_ROWS",
                "v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B:append",
                "/v4/spreadsheets/book/values/跟进:append",
                false,
            ),
        ] {
            let prepared = prepare_proxy_tool_call(
                &service,
                &generic,
                &serde_json::json!({"method": method, "path": raw_path}),
            )
            .unwrap_or_else(|err| panic!("{method} {raw_path}: {err}"));
            assert_eq!(prepared.path, expected_wire);
            let canonical = prepared.canonical_path().unwrap_or_else(|err| {
                panic!("canonical_path failed for {method} {raw_path}: {err}")
            });
            assert_eq!(canonical.as_policy_path(), expected_policy);
            assert_eq!(
                prepared.operation_scope_path().unwrap().as_policy_path(),
                expected_policy
            );
            assert_eq!(
                prepared.effects().destructive,
                expected_destructive,
                "destructive classification mismatch for {method} {raw_path}"
            );
            let admitted = crate::services::execution_permission_dispatch::effect_path(
                &prepared.path,
                Some(GENERIC_PROXY_ENDPOINT_ID),
                None,
                prepared.literal_path.as_deref(),
            )
            .unwrap()
            .expect("policy-encoded generic MCP path must retain canonical admission identity");
            assert_eq!(admitted, canonical);
            assert!(
                crate::services::execution_permission_dispatch::effect_path(
                    &format!("{}-tampered", prepared.path),
                    Some(GENERIC_PROXY_ENDPOINT_ID),
                    None,
                    prepared.literal_path.as_deref(),
                )
                .is_err(),
                "mismatched wire and literal paths must be refused"
            );
        }

        // Operation scopes + exact input limits must work on policy-encoded generic paths.
        let rule = crate::services::proxy_authorization::rule_from_endpoint(
            "GET",
            "/v4/spreadsheets/{spreadsheetId}/values/{range}",
            Some(&serde_json::json!([
                {"name": "spreadsheetId", "in": "path", "required": true},
                {"name": "range", "in": "path", "required": true, "x-nyxid-path-constraint": "sheets_a1_range"}
            ])),
        )
        .unwrap();
        let scopes = OperationScopes::from([(
            "drive-svc".to_string(),
            AgentOperationScope {
                revision: 1,
                catalog_service_id: None,
                operations: vec![ScopedOperation {
                    endpoint_id: None,
                    rule,
                    inputs: Some(InputRules {
                        path: BTreeMap::from([(
                            "range".to_string(),
                            ValueRule::Exact {
                                value: serde_json::json!("费用!A1:Q3"),
                            },
                        )]),
                        ..Default::default()
                    }),
                    ..Default::default()
                }],
            },
        )]);
        let allowed = prepare_proxy_tool_call(
            &service,
            &generic,
            &serde_json::json!({"method": "GET", "path": "/v4/spreadsheets/book/values/费用!A1:Q3"}),
        )
        .unwrap();
        allowed
            .authorize_agent_operations(&scopes, &service, &generic)
            .expect("matching literal Chinese range must pass generic operation scope");
        let denied = prepare_proxy_tool_call(
            &service,
            &generic,
            &serde_json::json!({"method": "GET", "path": "/v4/spreadsheets/book/values/费用!A1:Q4"}),
        )
        .unwrap();
        assert!(
            denied
                .authorize_agent_operations(&scopes, &service, &generic)
                .is_err(),
            "different range must be refused by generic operation scope"
        );

        // Caller-supplied percent signs remain refused for literal MCP generic paths.
        for encoded in [
            "/v4/spreadsheets/book/values/A1%3AE2",
            "/v4/spreadsheets/book/values/%E8%B4%B9%E7%94%A8!A1:Q3",
            "/v4/spreadsheets/book/values/%27Sheet%27%21A1%3AE2",
            "/v4/spreadsheets/book/values/A1%253AE2",
        ] {
            let Err(err) = prepare_proxy_tool_call(
                &service,
                &generic,
                &serde_json::json!({"method": "GET", "path": encoded}),
            ) else {
                panic!("percent-encoded generic MCP path must remain rejected: {encoded}");
            };
            assert!(
                matches!(err, AppError::BadRequest(ref msg) if msg == "Invalid proxy path"),
                "unexpected error for {encoded}: {err}"
            );
        }
    }

    #[test]
    fn generic_proxy_non_policy_encoded_path_preserves_destination_routing() {
        use crate::models::downstream_service::{
            ProxyOperationPolicy, ProxyOperationRule, ProxyPathConstraint,
        };
        use std::collections::BTreeMap;

        let mut service = make_service("files-svc", "Files", "files-svc", vec![]);
        service.is_generic_proxy = true;
        service.proxy_operation_policy = None;
        let generic = build_generic_proxy_endpoint("Files");

        let prepared = prepare_proxy_tool_call(
            &service,
            &generic,
            &serde_json::json!({"method": "GET", "path": "/v1/files/a%20b"}),
        )
        .expect("non-policy generic proxy call with %20 should prepare");
        assert_eq!(prepared.path, "v1/files/a%20b");
        assert!(prepared.literal_path.is_none());

        let mut downstream = crate::models::downstream_service::test_helpers::dummy_service();
        downstream.auth_method = "bearer".into();
        downstream.base_url = "https://api.example.test".into();
        downstream.destination_targets =
            BTreeMap::from([("files".into(), "https://files.example.test".into())]);
        downstream.proxy_operation_policy = Some(ProxyOperationPolicy {
            rules: vec![ProxyOperationRule {
                method: "GET".into(),
                target_id: Some("files".into()),
                path_template: "/v1/files/{path}".into(),
                path_parameter_constraints: BTreeMap::from([(
                    "path".into(),
                    ProxyPathConstraint::MultiSegment,
                )]),
            }],
        });

        let mut target = proxy_service::ProxyTarget {
            platform_binding: false,
            apex_binding: None,
            catalog_is_public: false,
            catalog_slug: None,
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending: false,
            target_id: None,
            base_url: downstream.base_url.clone(),
            auth_method: downstream.auth_method.clone(),
            auth_key_name: downstream.auth_key_name.clone(),
            credential: Default::default(),
            service: downstream,
            catalog_default_headers: Default::default(),
            user_service_default_headers: Vec::new(),
            ws_frame_injections: Vec::new(),
            connection_id: None,
        };

        prepared
            .resolve_destination(&mut target)
            .expect("non-policy generic MCP call with %20 must resolve destination");
        assert_eq!(target.target_id.as_deref(), Some("files"));
        assert_eq!(target.base_url, "https://files.example.test");
        prepared
            .validate_destination(&target)
            .expect("non-policy generic MCP call with %20 must validate destination");
    }

    #[test]
    fn typed_sheets_mcp_handles_colons_quoted_and_utf8_ranges() {
        use crate::services::google_workspace::GoogleProduct;

        let mut service = make_service("drive-svc", "Google Drive", "api-google-drive", vec![]);
        service.proxy_operation_policy = Some(GoogleProduct::Drive.operation_policy().unwrap());

        let get_ep = google_editor_endpoint("api-google-drive", "sheets_get_values");
        for (range, expected_wire) in [
            ("A1:E2", "v4/spreadsheets/book/values/A1%3AE2"),
            (
                "费用!A1:Q3",
                "v4/spreadsheets/book/values/%E8%B4%B9%E7%94%A8%21A1%3AQ3",
            ),
            ("跟进", "v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B"),
            (
                "'Sheet'!A1:E2",
                "v4/spreadsheets/book/values/%27Sheet%27%21A1%3AE2",
            ),
        ] {
            let prepared = prepare_proxy_tool_call(
                &service,
                &get_ep,
                &serde_json::json!({"spreadsheetId": "book", "range": range}),
            )
            .unwrap_or_else(|err| panic!("sheets_get_values {range}: {err}"));
            assert_eq!(prepared.path, expected_wire);
            assert_eq!(
                prepared.canonical_path().unwrap().as_policy_path(),
                format!("/v4/spreadsheets/book/values/{range}")
            );
        }

        let append_ep = google_editor_endpoint("api-google-drive", "sheets_append_values");
        for (range, expected_wire) in [
            (
                "Sheet1!A1",
                "v4/spreadsheets/book/values/Sheet1%21A1:append",
            ),
            (
                "跟进",
                "v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B:append",
            ),
        ] {
            let prepared = prepare_proxy_tool_call(
                &service,
                &append_ep,
                &serde_json::json!({
                    "spreadsheetId": "book",
                    "range": range,
                    "valueInputOption": "RAW",
                    "body": {"values": [["row"]]}
                }),
            )
            .unwrap_or_else(|err| panic!("sheets_append_values {range}: {err}"));
            assert_eq!(prepared.path, expected_wire);
            assert_eq!(
                prepared.canonical_path().unwrap().as_policy_path(),
                format!("/v4/spreadsheets/book/values/{range}:append")
            );
        }
    }

    #[test]
    fn google_ai_no_policy_keeps_generate_content_path_bytes() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            method: "POST".into(),
            path: "/models/{model}:generateContent".into(),
            parameters: Some(serde_json::json!([{"name":"model","in":"path","required":true}])),
            ..make_endpoint("generate_content", "Generate content")
        };
        let mut service = make_service("google-ai", "Gemini", "llm-google-ai", vec![]);
        let typed = prepare_proxy_tool_call(
            &service,
            &endpoint,
            &serde_json::json!({"model":"gemini:legacy"}),
        )
        .unwrap();
        assert_eq!(typed.path, "models/gemini%3Alegacy:generateContent");
        service.is_generic_proxy = true;
        let path = "models/gemini:generateContent";
        let generic = prepare_proxy_tool_call(
            &service,
            &build_generic_proxy_endpoint("Gemini"),
            &serde_json::json!({"method":"POST","path":path}),
        )
        .unwrap();
        assert_eq!(generic.path, path);
    }
    use crate::models::downstream_service::test_helpers::dummy_service;
    use crate::test_utils::{
        connect_test_database, test_encryption_keys, test_user_endpoint, test_user_service,
    };

    #[test]
    fn service_preference_stable_order_relevance_cap_and_legacy() {
        let a = user_managed(
            make_service(
                "a",
                "A",
                "alpha",
                (0..20)
                    .map(|i| make_endpoint(&format!("search_{i}"), "search partial"))
                    .collect(),
            ),
            "a",
        );
        let b = user_managed(
            make_service(
                "b",
                "B",
                "beta",
                (0..20)
                    .map(|i| make_endpoint(&format!("search_{i}"), "search partial"))
                    .collect(),
            ),
            "b",
        );
        let c = user_managed(
            make_service(
                "c",
                "C",
                "gamma",
                vec![make_endpoint("search_full", "search exact full")],
            ),
            "c",
        );
        let platform = make_service(
            "platform",
            "Platform",
            "platform",
            vec![make_endpoint("search", "search")],
        );
        let ranks = HashMap::from([
            ("b".into(), 1),
            ("a".into(), 2),
            ("platform".into(), 3),
            ("stale".into(), 4),
        ]);
        let mut services = vec![a, platform, c, b];
        for service in &mut services {
            if let McpToolSource::UserManaged {
                catalog_service_id, ..
            } = &mut service.source
            {
                *catalog_service_id = Some("same".into());
            }
        }
        assert_eq!(
            search_all_tools(&services, "search")
                .matches
                .iter()
                .map(|t| &t.name)
                .collect::<Vec<_>>(),
            search_all_tools_ranked(&services, "search", &HashMap::new())
                .matches
                .iter()
                .map(|t| &t.name)
                .collect::<Vec<_>>()
        );
        let result = search_all_tools_ranked(&services, "search", &ranks);
        assert_eq!(result.matches.len(), 25);
        assert!(
            result.matches[..20]
                .iter()
                .all(|tool| tool.name.starts_with("beta__"))
        );
        assert_eq!(
            search_all_tools_ranked(&services, "search full exact", &ranks).matches[0].name,
            "gamma__search_full"
        );
        assert_eq!(
            search_all_tools_ranked(&services, "", &ranks).matches[0].name,
            "beta__search_0"
        );
        order_services_by_preference(&mut services, &ranks);
        assert_eq!(
            services
                .iter()
                .map(|s| s.service_id.as_str())
                .collect::<Vec<_>>(),
            ["b", "platform", "a", "c"]
        );
        let listed = list_connected_services_ranked(&services, None, &ranks, "test-actor");
        assert_eq!(listed["count"], 4);
        assert_eq!(listed["services"][0]["preference_rank"], 1);
        assert_eq!(listed["services"][2]["preference_rank"], 2);
        assert!(listed["services"][1]["preference_rank"].is_null());
    }

    #[test]
    fn service_preference_slots_interleaving_multiple_operations_and_mixed_relevance() {
        fn connection(id: &str, group: &str, descriptions: &[&str]) -> McpToolService {
            let mut service = user_managed(
                make_service(
                    id,
                    id,
                    id,
                    descriptions
                        .iter()
                        .enumerate()
                        .map(|(i, d)| make_endpoint(&format!("op{i}"), d))
                        .collect(),
                ),
                id,
            );
            if let McpToolSource::UserManaged {
                catalog_service_id, ..
            } = &mut service.source
            {
                *catalog_service_id = Some(group.into());
            }
            service
        }
        let services = vec![
            connection("a1", "a", &["search", "search", "search"]),
            connection("s1", "slack", &["search"]),
            connection("a2", "a", &["search"]),
            connection("s2", "slack", &["search"]),
            connection("a3", "a", &["search", "search", "search"]),
        ];
        let ranks = HashMap::from([("a3".into(), 1), ("a1".into(), 2)]);
        let names: Vec<_> = search_all_tools_ranked(&services, "search", &ranks)
            .matches
            .into_iter()
            .map(|row| row.name)
            .collect();
        assert_eq!(
            names,
            [
                "a3__op0", "a3__op1", "a3__op2", "s1__op0", "a1__op0", "s2__op0", "a1__op1",
                "a1__op2", "a2__op0"
            ]
        );
        let listed = list_connected_services_ranked(&services, None, &ranks, "test-actor");
        let ids: Vec<_> = listed["services"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["service_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["a3", "s1", "a1", "s2", "a2"]);
        assert_eq!(
            search_all_tools(&services, "search").matches.into_iter().map(|row| serde_json::json!({"name":row.name,"description":row.description,"inputSchema":row.input_schema})).collect::<Vec<_>>(),
            search_all_tools_ranked(&services, "search", &HashMap::new()).matches.into_iter().map(|row| serde_json::json!({"name":row.name,"description":row.description,"inputSchema":row.input_schema})).collect::<Vec<_>>()
        );
        assert_eq!(
            list_connected_services(&services, None),
            list_connected_services_ranked(&services, None, &HashMap::new(), "test-actor")
        );
        let mut mixed = vec![
            connection("a1", "a", &["search"]),
            connection("slack", "s", &["search exact"]),
            connection("a2", "a", &["search exact"]),
        ];
        let ranks = HashMap::from([("a2".into(), 1)]);
        let original: Vec<_> = search_all_tools_ranked(&mixed, "search exact", &ranks)
            .matches
            .into_iter()
            .map(|row| row.name)
            .collect();
        assert_eq!(original, ["slack__op0", "a2__op0", "a1__op0"]);
        order_services_by_preference(&mut mixed, &ranks);
        let presorted: Vec<_> = search_all_tools_ranked(&mixed, "search exact", &ranks)
            .matches
            .into_iter()
            .map(|row| row.name)
            .collect();
        assert_ne!(
            original, presorted,
            "search must consume the original loader order"
        );
        let services: Vec<_> = (0..30)
            .map(|i| connection(&format!("c{i}"), "a", &["search"]))
            .collect();
        let results =
            search_all_tools_ranked(&services, "search", &HashMap::from([("c29".into(), 1)]));
        assert_eq!(results.matches.len(), 25);
        assert_eq!(results.matches[0].name, "c29__op0");
    }

    #[test]
    fn service_preference_native_search_keeps_interleaved_slots_and_relevance() {
        let mut services: Vec<_> = ["a1", "slack", "a2"]
            .into_iter()
            .map(|id| {
                let mut service = user_managed(
                    make_service(id, id, id, vec![make_endpoint("op", "search")]),
                    id,
                );
                if let McpToolSource::UserManaged {
                    catalog_service_id, ..
                } = &mut service.source
                {
                    *catalog_service_id = Some(if id == "slack" { "slack" } else { "a" }.into());
                }
                service
            })
            .collect();
        let ranks = HashMap::from([("a2".into(), 1), ("a1".into(), 2)]);
        let mut candidates = search_all_tools_ranked(&services, "search exact", &ranks).matches;
        candidates.push(McpToolDefinition {
            name: "nyx__native".into(),
            description: "search exact".into(),
            input_schema: serde_json::json!({"type":"object"}),
        });
        let result = rank_search_candidates(candidates, "search exact");
        assert_eq!(
            result.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            ["nyx__native", "a2__op", "slack__op", "a1__op"]
        );
        let mut candidates = search_all_tools_ranked(&services, "search", &ranks).matches;
        candidates.push(McpToolDefinition {
            name: "nyx__native".into(),
            description: "search".into(),
            input_schema: serde_json::json!({"type":"object"}),
        });
        assert_eq!(
            rank_search_candidates(candidates, "search")
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>(),
            ["a2__op", "slack__op", "a1__op", "nyx__native"]
        );
        services[0].endpoints = (0..30)
            .map(|i| make_endpoint(&format!("op{i}"), "search"))
            .collect();
        let mut candidates = search_all_tools_ranked(&services, "search exact", &ranks).matches;
        candidates.push(McpToolDefinition {
            name: "nyx__native".into(),
            description: "search exact".into(),
            input_schema: serde_json::json!({"type":"object"}),
        });
        let result = rank_search_candidates(candidates, "search exact");
        assert_eq!(result.len(), MAX_SEARCH_RESULTS);
        assert_eq!(result[0].name, "nyx__native");
        assert_eq!(result[1].name, "a2__op");
    }

    #[test]
    fn find_an_agent_skill_prefers_native_search_and_registry_search_stays_available() {
        let services = [
            make_service(
                "registry",
                "Ornn",
                "ornn-api",
                vec![make_endpoint(
                    "searchskills",
                    "Find published skills for agents in the Ornn registry",
                )],
            ),
            make_service(
                "account",
                "NyxID",
                "nyxid",
                crate::services::assistant_team_tools::endpoints(),
            ),
        ];
        for (query, first) in [
            ("find a skill for this agent", "nyxid__search_agent_skills"),
            ("search agent skills", "nyxid__search_agent_skills"),
            ("search Ornn registry", "ornn-api__searchskills"),
            ("ornn-api__searchskills", "ornn-api__searchskills"),
        ] {
            let ranked = rank_search_candidates(search_all_tools(&services, query).matches, query);
            assert_eq!(ranked[0].name, first, "{query}");
        }
    }

    fn make_endpoint(name: &str, description: &str) -> McpToolEndpoint {
        McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: format!("endpoint-{name}"),
            name: name.to_string(),
            description: Some(description.to_string()),
            method: "GET".to_string(),
            path: format!("/{name}"),
            parameters: None,
            request_body_schema: None,
            request_content_type: None,
            request_body_required: false,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        }
    }

    fn make_service(
        id: &str,
        name: &str,
        slug: &str,
        endpoints: Vec<McpToolEndpoint>,
    ) -> McpToolService {
        let durable_endpoint_metadata = endpoints
            .iter()
            .map(|endpoint| {
                (
                    endpoint.endpoint_id.clone(),
                    McpDurableEndpointMetadata {
                        risk: None,
                        destructive: false,
                        changes_existing: None,
                        generic_spec_key: None,
                        append_only: false,
                        append_only_query: None,
                        catalog_contract: true,
                        supports_idempotency_key: false,
                        operation_generation: 1,
                    },
                )
            })
            .collect();
        McpToolService {
            workspace_destinations_pending: false,
            recommended_skill_refs: None,
            skills_revision: None,
            service_id: id.to_string(),
            service_name: name.to_string(),
            service_slug: slug.to_string(),
            description: None,
            service_category: "connection".to_string(),
            recommended_skills: Vec::new(),
            endpoints,
            durable_endpoint_metadata,
            source: McpToolSource::Platform {
                downstream_service_id: id.to_string(),
            },
            executable: true,
            is_generic_proxy: false,
            invalid_openapi_contract: false,
            proxy_operation_policy: None,
        }
    }

    #[test]
    fn curation_refs_change_only_separate_digest_while_names_keep_legacy_digest() {
        let mut service = make_service(
            "svc",
            "Service",
            "service",
            vec![make_endpoint("list", "List")],
        );
        service.recommended_skills = vec!["manual".into()];
        let original = operation_catalog_digest(std::slice::from_ref(&service));
        service.recommended_skill_refs = Some(vec![
            crate::models::catalog_skill_revision::SkillReference {
                source: "ornn".into(),
                skill_id: "immutable-id".into(),
                name: "manual".into(),
                version: "1.0".into(),
                sha256: "a".repeat(64),
                dependencies: vec![],
                disabled: false,
            },
        ]);
        service.skills_revision = Some(3);
        assert_eq!(
            operation_catalog_digest(std::slice::from_ref(&service)),
            original
        );
        let manifest = skills_manifest_digest(std::slice::from_ref(&service));
        service.recommended_skill_refs.as_mut().unwrap()[0].version = "1.1".into();
        service.skills_revision = Some(4);
        assert_eq!(
            operation_catalog_digest(std::slice::from_ref(&service)),
            original
        );
        assert_ne!(
            skills_manifest_digest(std::slice::from_ref(&service)),
            manifest
        );
        service.recommended_skills = vec!["replacement".into()];
        assert_ne!(operation_catalog_digest(&[service]), original);
    }

    #[tokio::test]
    async fn curation_instance_name_override_suppresses_inherited_refs() {
        let db =
            crate::test_utils::connect_transaction_test_database("curation_mcp_override").await;
        let owner = uuid::Uuid::new_v4().to_string();
        let mut catalog = dummy_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = "pinned-service".into();
        catalog.recommended_skills = Some(vec!["manual".into()]);
        catalog.skills_revision = 4;
        catalog.recommended_skill_refs = Some(vec![
            crate::models::catalog_skill_revision::SkillReference {
                source: "ornn".into(),
                skill_id: "immutable".into(),
                name: "manual".into(),
                version: "1.0".into(),
                sha256: "b".repeat(64),
                dependencies: vec![],
                disabled: false,
            },
        ]);
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();
        db.collection::<UserServiceConnection>(CONNECTIONS)
            .insert_one(UserServiceConnection {
                secret_context_versions: Default::default(),
                id: uuid::Uuid::new_v4().to_string(),
                user_id: owner.clone(),
                service_id: catalog.id.clone(),
                credential_encrypted: None,
                credential_type: None,
                credential_label: None,
                metadata: None,
                is_active: true,
                state_version: 0,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            })
            .await
            .unwrap();
        let endpoint = test_user_endpoint(
            &uuid::Uuid::new_v4().to_string(),
            &owner,
            "Instance",
            "https://instance.test",
            None,
            Some(&catalog.id),
        );
        let instance = test_user_service(
            &uuid::Uuid::new_v4().to_string(),
            &owner,
            &catalog.slug,
            &endpoint.id,
            Some(&catalog.id),
            None,
        );
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(&endpoint)
            .await
            .unwrap();
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(&instance)
            .await
            .unwrap();
        let manager = NodeWsManager::new(30, 100);
        let load = || {
            load_user_tools_all_scoped(
                &db,
                &manager,
                &owner,
                NodeScope::Unrestricted,
                ServiceScope::Unrestricted,
            )
        };
        let inherited = load().await.unwrap();
        let inherited = inherited
            .iter()
            .find(|s| s.service_id == instance.id)
            .unwrap();
        assert_eq!(
            inherited.recommended_skill_refs,
            catalog.recommended_skill_refs
        );
        assert_eq!(inherited.skills_revision, Some(4));
        let allowed_ids = vec![instance.id.clone()];
        let allowed = load_user_tools_all_scoped(
            &db,
            &manager,
            &owner,
            NodeScope::Unrestricted,
            ServiceScope::Allowed(&allowed_ids),
        )
        .await
        .unwrap();
        let allowed_instance = allowed
            .iter()
            .find(|s| s.service_id == instance.id)
            .unwrap();
        assert_eq!(
            allowed_instance.recommended_skills, inherited.recommended_skills,
            "restricted user-service catalog fallback must preserve recommended skills"
        );
        assert_eq!(
            allowed_instance.recommended_skill_refs, inherited.recommended_skill_refs,
            "restricted user-service catalog fallback must preserve skill refs"
        );
        assert_eq!(allowed_instance.skills_revision, inherited.skills_revision);
        for names in [vec!["local"], vec![]] {
            db.collection::<mongodb::bson::Document>(USER_ENDPOINTS)
                .update_one(
                    doc! {"_id":&endpoint.id},
                    doc! {"$set":{"recommended_skills":&names}},
                )
                .await
                .unwrap();
            let loaded = load().await.unwrap();
            let actual = loaded.iter().find(|s| s.service_id == instance.id).unwrap();
            assert_eq!(actual.recommended_skills, names);
            assert!(actual.recommended_skill_refs.is_none());
            assert!(actual.skills_revision.is_none());
        }
    }

    #[tokio::test]
    async fn restricted_scopes_preserve_catalog_skill_fallbacks() {
        use crate::models::assistant_agent::AgentGrants;
        use crate::models::catalog_skill_revision::SkillReference;
        use crate::services::assistant_team_service::{self, GrantChange};
        use crate::services::org_agent_tests::Fixture;

        let f = Fixture::new("mcp_restricted_catalog_skill_fallbacks").await;
        let (agent, row) = f.create().await;

        let mut auto_catalog = dummy_service();
        auto_catalog.id = uuid::Uuid::new_v4().to_string();
        auto_catalog.slug = "auto-skill-catalog".into();
        auto_catalog.requires_user_credential = false;
        auto_catalog.recommended_skills = Some(vec!["auto-skill".into()]);
        auto_catalog.skills_revision = 7;
        auto_catalog.recommended_skill_refs = Some(vec![SkillReference {
            source: "ornn".into(),
            skill_id: "auto-skill-id".into(),
            name: "auto-skill".into(),
            version: "1.0".into(),
            sha256: "a".repeat(64),
            dependencies: vec![],
            disabled: false,
        }]);
        let mut credential_catalog = dummy_service();
        credential_catalog.id = uuid::Uuid::new_v4().to_string();
        credential_catalog.slug = "credential-skill-catalog".into();
        credential_catalog.requires_user_credential = true;
        credential_catalog.recommended_skills = Some(vec!["credential-skill".into()]);
        credential_catalog.skills_revision = 9;
        credential_catalog.recommended_skill_refs = Some(vec![SkillReference {
            source: "ornn".into(),
            skill_id: "credential-skill-id".into(),
            name: "credential-skill".into(),
            version: "1.0".into(),
            sha256: "b".repeat(64),
            dependencies: vec![],
            disabled: false,
        }]);
        let auto_catalog_id = auto_catalog.id.clone();
        let credential_catalog_id = credential_catalog.id.clone();
        f.state
            .db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_many(vec![auto_catalog, credential_catalog])
            .await
            .unwrap();

        let auto_endpoint_id = uuid::Uuid::new_v4().to_string();
        let credential_endpoint_id = uuid::Uuid::new_v4().to_string();
        f.state
            .db
            .collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_many(vec![
                test_user_endpoint(
                    &auto_endpoint_id,
                    &f.org,
                    "Auto instance",
                    "https://auto.example.com",
                    None,
                    Some(&auto_catalog_id),
                ),
                test_user_endpoint(
                    &credential_endpoint_id,
                    &f.org,
                    "Credential instance",
                    "https://credential.example.com",
                    None,
                    Some(&credential_catalog_id),
                ),
            ])
            .await
            .unwrap();
        let auto_user_id = uuid::Uuid::new_v4().to_string();
        let credential_user_id = uuid::Uuid::new_v4().to_string();
        f.state
            .db
            .collection::<UserService>(USER_SERVICES)
            .insert_many(vec![
                test_user_service(
                    &auto_user_id,
                    &f.org,
                    "auto-skill-instance",
                    &auto_endpoint_id,
                    Some(&auto_catalog_id),
                    None,
                ),
                test_user_service(
                    &credential_user_id,
                    &f.org,
                    "credential-skill-instance",
                    &credential_endpoint_id,
                    Some(&credential_catalog_id),
                    None,
                ),
            ])
            .await
            .unwrap();
        assistant_team_service::set_grants(
            &f.state.db,
            &f.admin,
            &agent.id,
            GrantChange::Add(AgentGrants {
                service_ids: vec![auto_user_id.clone(), credential_user_id.clone()],
                ..Default::default()
            }),
        )
        .await
        .unwrap();

        let key = f.key(&row).await;
        let auth = crate::mw::auth::api_key_auth_user(&f.state.db, &key, None, None, None)
            .await
            .unwrap();
        let manager = NodeWsManager::new(30, 100);
        let unrestricted = load_user_tools_all_scoped(
            &f.state.db,
            &manager,
            &f.admin,
            NodeScope::Unrestricted,
            ServiceScope::Unrestricted,
        )
        .await
        .unwrap();
        let allowed_ids = vec![auto_user_id.clone(), credential_user_id.clone()];
        let allowed = load_user_tools_all_scoped(
            &f.state.db,
            &manager,
            &f.admin,
            NodeScope::Unrestricted,
            ServiceScope::Allowed(&allowed_ids),
        )
        .await
        .unwrap();
        let organization = load_user_tools_all_scoped(
            &f.state.db,
            &manager,
            &f.admin,
            NodeScope::Unrestricted,
            ServiceScope::Organization {
                access: auth.org_agent_access.as_ref().unwrap(),
            },
        )
        .await
        .unwrap();

        let expected_refs = unrestricted
            .iter()
            .find(|service| service.service_id == auto_user_id)
            .unwrap()
            .recommended_skill_refs
            .clone();
        for services in [&unrestricted, &allowed, &organization] {
            let auto = services
                .iter()
                .find(|service| service.service_id == auto_user_id)
                .unwrap();
            assert_eq!(auto.recommended_skills, vec!["auto-skill"]);
            assert_eq!(auto.recommended_skill_refs, expected_refs);
            assert_eq!(auto.skills_revision, Some(7));
            let credential = services
                .iter()
                .find(|service| service.service_id == credential_user_id)
                .unwrap();
            assert!(credential.recommended_skills.is_empty());
            assert!(credential.recommended_skill_refs.is_none());
            assert_eq!(credential.skills_revision, None);
        }

        f.state.db.drop().await.unwrap();
    }

    // ---- Canonical exact-operation projection (#1440) ---------------------

    fn user_managed(mut service: McpToolService, user_service_id: &str) -> McpToolService {
        service.source = McpToolSource::UserManaged {
            user_service_id: user_service_id.to_string(),
            catalog_service_id: None,
            effective_owner_id: "owner-1".to_string(),
            node_id: None,
            has_server_credential: true,
        };
        service
    }

    #[test]
    fn preferred_same_slug_connections_still_choose_personal_first() {
        let personal = test_user_service("personal", "actor", "shared", "endpoint-p", None, None);
        let organization =
            test_user_service("organization", "org", "shared", "endpoint-o", None, None);
        let candidates = vec![
            ResolvedUserService {
                service: organization,
                effective_owner_id: "org".into(),
                has_server_credential: true,
                executable: true,
            },
            ResolvedUserService {
                service: personal,
                effective_owner_id: "actor".into(),
                has_server_credential: true,
                executable: true,
            },
        ];
        for preferred in [
            vec!["organization".to_string(), "personal".to_string()],
            vec!["personal".to_string(), "organization".to_string()],
        ] {
            let winners = select_slug_winner_indices(
                &candidates,
                ServiceScope::Preferring(&preferred),
                "actor",
            );
            assert_eq!(
                winners,
                HashSet::from([1]),
                "preferred list order must not win"
            );
        }
    }

    #[test]
    fn exact_operation_view_excludes_platform_and_generic_services() {
        let typed = user_managed(
            make_service(
                "svc-typed",
                "Typed",
                "typed",
                vec![make_endpoint("list", "d")],
            ),
            "us-typed",
        );
        let mut generic = user_managed(
            make_service("svc-generic", "Generic", "generic", vec![]),
            "us-generic",
        );
        generic.is_generic_proxy = true;
        let platform = make_service("svc-platform", "Platform", "platform", vec![]);

        let services = vec![typed, generic, platform];
        let view = exact_operation_view(&services);

        assert_eq!(
            view.services.len(),
            1,
            "only the typed user service is exact-visible"
        );
        assert_eq!(view.services[0].user_service_id, "us-typed");
        assert!(is_exact_visible(&services[0]));
        assert!(!is_exact_visible(&services[1]), "generic proxy is hidden");
        assert!(!is_exact_visible(&services[2]), "platform row is hidden");
    }

    /// `catalog_digest` is a whole-catalog fence shared with `/mcp/config` and
    /// exact approval, so hidden rows DO move it. This pins that deliberate
    /// deviation from #1440's "digest of the final view" wording: narrowing it
    /// would make a digest read from one surface fail drift checks on another.
    #[test]
    fn catalog_digest_is_a_whole_catalog_fence_not_the_exact_view() {
        let typed = user_managed(
            make_service(
                "svc-typed",
                "Typed",
                "typed",
                vec![make_endpoint("list", "d")],
            ),
            "us-typed",
        );
        let alone = vec![typed];

        let typed_again = user_managed(
            make_service(
                "svc-typed",
                "Typed",
                "typed",
                vec![make_endpoint("list", "d")],
            ),
            "us-typed",
        );
        let mut generic = user_managed(
            make_service("svc-generic", "Generic", "generic", vec![]),
            "us-generic",
        );
        generic.is_generic_proxy = true;
        let with_hidden = vec![
            typed_again,
            generic,
            make_service("svc-platform", "Platform", "platform", vec![]),
        ];

        // Both surfaces list the same single exact-visible service, and the
        // representation validator is therefore stable...
        let alone_view = exact_operation_view(&alone);
        let with_hidden_view = exact_operation_view(&with_hidden);
        assert_eq!(alone_view.services.len(), 1);
        assert_eq!(with_hidden_view.services.len(), 1);
        assert_eq!(
            exact_operation_view_digest(&alone_view),
            exact_operation_view_digest(&with_hidden_view),
            "hidden rows must not move the exact-view representation validator"
        );
        // ...yet the shared fence still covers the rows discovery hides.
        assert_ne!(
            operation_catalog_digest(&alone),
            operation_catalog_digest(&with_hidden),
            "the fence must cover the whole scoped catalog, including hidden rows"
        );
    }

    #[test]
    fn catalog_digest_is_deterministic_regardless_of_input_order() {
        let build = || {
            vec![
                user_managed(
                    make_service("svc-b", "B", "b", vec![make_endpoint("beta", "d")]),
                    "us-b",
                ),
                user_managed(
                    make_service("svc-a", "A", "a", vec![make_endpoint("alpha", "d")]),
                    "us-a",
                ),
            ]
        };
        let forward = build();
        let mut reversed = build();
        reversed.reverse();

        assert_eq!(
            operation_catalog_digest(&forward),
            operation_catalog_digest(&reversed),
            "canonical ordering must make the digest input-order independent"
        );
        let forward_view = exact_operation_view(&forward);
        let reversed_view = exact_operation_view(&reversed);
        assert_eq!(forward_view, reversed_view);
        assert_eq!(forward_view.services[0].user_service_id, "us-a");
        assert_eq!(
            exact_operation_view_digest(&forward_view),
            exact_operation_view_digest(&reversed_view),
            "exact-view digest must be input-order independent"
        );
    }

    #[test]
    fn visible_mutation_moves_the_exact_view_digest() {
        let original = vec![user_managed(
            make_service(
                "svc-typed",
                "Typed",
                "typed",
                vec![make_endpoint("list", "d")],
            ),
            "us-typed",
        )];
        let mut changed = vec![user_managed(
            make_service(
                "svc-typed",
                "Typed v2",
                "typed",
                vec![make_endpoint("list", "d")],
            ),
            "us-typed",
        )];
        changed[0].endpoints.push(make_endpoint("create", "d"));

        assert_ne!(
            exact_operation_view_digest(&exact_operation_view(&original)),
            exact_operation_view_digest(&exact_operation_view(&changed)),
            "caller-visible service and operation changes must move the digest"
        );
    }

    #[test]
    fn legacy_policy_write_moves_exact_view_without_generation_bump() {
        let original = user_managed(
            make_service(
                "svc-typed",
                "Typed",
                "typed",
                vec![make_endpoint("write", "d")],
            ),
            "us-typed",
        );
        let endpoint_id = original.endpoints[0].endpoint_id.clone();
        let original_digest = exact_operation_view_digest(&exact_operation_view(&[original]));

        let mut changed = user_managed(
            make_service(
                "svc-typed",
                "Typed",
                "typed",
                vec![make_endpoint("write", "d")],
            ),
            "us-typed",
        );
        let metadata = changed
            .durable_endpoint_metadata
            .get_mut(&endpoint_id)
            .expect("producer metadata");
        metadata.risk = Some(EndpointRisk::Write);
        metadata.supports_idempotency_key = true;
        assert_eq!(metadata.operation_generation, 1);

        assert_ne!(
            original_digest,
            exact_operation_view_digest(&exact_operation_view(&[changed])),
            "old-writer policy changes must move the canonical fence even when generation is stale"
        );
    }

    #[test]
    fn exact_view_projects_catalog_provider_identity_and_custom_none() {
        let custom = user_managed(
            make_service(
                "custom-service",
                "Custom",
                "custom",
                vec![make_endpoint("custom_read", "read")],
            ),
            "us-custom",
        );
        let mut catalog = user_managed(
            make_service(
                "catalog-service",
                "Catalog",
                "catalog",
                vec![make_endpoint("catalog_read", "read")],
            ),
            "us-catalog",
        );
        let McpToolSource::UserManaged {
            catalog_service_id, ..
        } = &mut catalog.source
        else {
            unreachable!("test helper always creates a user-managed service")
        };
        *catalog_service_id = Some("producer-owned-catalog-id".to_string());

        let view = exact_operation_view(&[custom, catalog]);
        let custom = view
            .services
            .iter()
            .find(|service| service.user_service_id == "us-custom")
            .unwrap();
        let catalog = view
            .services
            .iter()
            .find(|service| service.user_service_id == "us-catalog")
            .unwrap();
        assert_eq!(custom.catalog_service_id, None);
        assert_eq!(
            catalog.catalog_service_id.as_deref(),
            Some("producer-owned-catalog-id")
        );
        assert_ne!(
            exact_operation_view_digest(&ExactOperationView {
                services: vec![custom.clone()],
            }),
            exact_operation_view_digest(&ExactOperationView {
                services: vec![catalog.clone()],
            })
        );
    }

    fn cancellation_policy() -> ProxyOperationPolicy {
        crate::services::proxy_authorization::normalize_policy(ProxyOperationPolicy {
            rules: vec![
                crate::models::downstream_service::ProxyOperationRule {
                    method: "POST".to_string(),
                    path_template: "/air/order_cancellations".to_string(),
                    ..Default::default()
                },
                crate::models::downstream_service::ProxyOperationRule {
                    method: "POST".to_string(),
                    path_template: "/air/order_cancellations/{id}/actions/confirm".to_string(),
                    ..Default::default()
                },
            ],
        })
        .expect("valid policy")
    }

    #[test]
    fn mcp_preparation_denies_before_approval_descriptor_for_blocked_order_read() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            method: "GET".to_string(),
            path: "/air/orders/{id}".to_string(),
            parameters: Some(serde_json::json!([{
                "name": "id",
                "in": "path",
                "required": true
            }])),
            ..make_endpoint("order_read", "Read order")
        };
        let mut service = make_service("duffel", "Duffel", "duffel", vec![]);
        service.proxy_operation_policy = Some(cancellation_policy());

        let error =
            prepare_proxy_tool_call(&service, &endpoint, &serde_json::json!({"id": "ord_123"}))
                .err()
                .expect("blocked operation must fail during preparation");
        assert!(matches!(error, AppError::NotFound(_)));
    }

    #[test]
    fn mcp_cancellation_prepares_a_write_for_the_existing_approval_path() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            method: "POST".to_string(),
            path: "/air/order_cancellations/{id}/actions/confirm".to_string(),
            parameters: Some(serde_json::json!([{
                "name": "id",
                "in": "path",
                "required": true
            }])),
            ..make_endpoint("cancel_confirm", "Confirm cancellation")
        };
        let mut service = make_service("duffel", "Duffel", "duffel", vec![]);
        service.proxy_operation_policy = Some(cancellation_policy());

        let prepared =
            prepare_proxy_tool_call(&service, &endpoint, &serde_json::json!({"id": "orc_123"}))
                .expect("allowlisted cancellation must reach approval");
        let operation = prepared.operation_descriptor();
        assert_eq!(
            operation.verb,
            crate::models::service_approval_config::ApprovalVerb::Write
        );
        assert_eq!(
            operation.resource.as_deref(),
            Some("/air/order_cancellations/orc_123/actions/confirm")
        );
    }

    #[test]
    fn mcp_no_policy_keeps_existing_passthrough_preparation() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            method: "GET".to_string(),
            path: "/existing/{id}".to_string(),
            parameters: Some(serde_json::json!([{
                "name": "id",
                "in": "path",
                "required": true
            }])),
            ..make_endpoint("existing", "Existing operation")
        };
        let service = make_service("existing", "Existing", "existing", vec![]);
        prepare_proxy_tool_call(&service, &endpoint, &serde_json::json!({"id": "value:1"}))
            .expect("missing policy must preserve existing behavior");
    }

    #[test]
    fn generic_mcp_path_is_checked_by_the_same_preparation_gate() {
        let endpoint = build_generic_proxy_endpoint("Duffel");
        let mut service = make_service("duffel", "Duffel", "duffel", vec![]);
        service.is_generic_proxy = true;
        service.proxy_operation_policy = Some(cancellation_policy());

        let error = prepare_proxy_tool_call(
            &service,
            &endpoint,
            &serde_json::json!({"method": "GET", "path": "/air/orders"}),
        )
        .err()
        .expect("generic order list must be denied during preparation");
        assert!(matches!(error, AppError::NotFound(_)));
    }

    #[test]
    fn exact_operation_digest_matches_cross_language_unicode_fixture() {
        let digest = canonical_sha256(serde_json::json!({
            "contract_version": "nyxid-exact-operation.v1",
            "user_service_id": "us-alpha",
            "endpoint_id": "message.create",
            "endpoint_contract_digest": "sha256:contract",
            "arguments": { "message": "你好 <team>" },
        }));

        assert_eq!(
            digest,
            "sha256:1bcaa1b49841edd6af5c6787659938cfe47196f3c6d2e38b460d955c4ccad4e3"
        );
    }

    #[test]
    fn exact_operation_digest_parts_equivalence() {
        let endpoint = make_endpoint("list_items", "List items");
        let arguments = serde_json::json!({"limit": 10});
        let from_endpoint = exact_operation_digest("us-alpha", &endpoint, &arguments);
        let from_parts = exact_operation_digest_from_parts(
            "us-alpha",
            &endpoint.endpoint_id,
            &endpoint_contract_digest(&endpoint),
            &arguments,
        );
        assert_eq!(from_endpoint, from_parts);
    }

    #[test]
    fn mcp_operation_descriptor_reuses_endpoint_method_and_path() {
        let mut endpoint = make_endpoint("delete_repo_file", "Delete file");
        endpoint.method = "DELETE".to_string();
        endpoint.path = "/repos/acme/project/contents/README.md".to_string();
        let service = make_service("svc-1", "GitHub", "github", vec![endpoint]);

        let descriptor =
            build_mcp_operation_descriptor(&service, &service.endpoints[0], &serde_json::json!({}))
                .unwrap();

        assert_eq!(descriptor.protocol, operation_descriptor::Protocol::Mcp);
        assert_eq!(
            descriptor.verb,
            crate::models::service_approval_config::ApprovalVerb::Destructive
        );
        assert_eq!(descriptor.method.as_deref(), Some("DELETE"));
        assert_eq!(
            descriptor.resource.as_deref(),
            Some("/repos/acme/project/contents/README.md")
        );
    }

    #[test]
    fn dynamic_operation_identity_is_stable_and_opaque() {
        let first = opaque_operation_id(None, "get", "/v1/files/{id}");
        let second = opaque_operation_id(None, "GET", "/v1/files/{id}");

        assert_eq!(first, second);
        assert!(first.starts_with("op_"));
        assert!(!first.contains("GET"));
        assert!(!first.contains("/v1/files"));

        assert_eq!(
            opaque_operation_id(Some("downloadFile"), "GET", "/v1/files/{id}"),
            opaque_operation_id(Some("downloadFile"), "POST", "/v2/assets/{id}"),
        );
    }

    #[test]
    fn tool_media_accepts_only_verified_raster_images() {
        let png = [b"\x89PNG\r\n\x1a\n".as_slice(), b"rest"].concat();
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 1, 2];
        let gif = b"GIF89a....".to_vec();
        let webp = b"RIFF\0\0\0\0WEBPVP8 ".to_vec();
        for (content_type, body) in [
            ("image/png", png.clone()),
            ("IMAGE/JPEG; charset=binary", jpeg.to_vec()),
            ("image/gif", gif),
            ("image/webp", webp),
        ] {
            let media = tool_media(200, Some(content_type), &body).expect(content_type);
            assert_eq!(media.bytes, body);
            assert!(TOOL_IMAGE_TYPES.contains(&media.content_type.as_str()));
        }
        // Declared type and magic bytes must agree; SVG and non-2xx never qualify.
        assert!(tool_media(200, Some("image/jpeg"), &png).is_none());
        assert!(tool_media(200, Some("image/svg+xml"), b"<svg/>").is_none());
        assert!(tool_media(200, None, &png).is_none());
        assert!(tool_media(404, Some("image/png"), &png).is_none());
        assert!(tool_media(200, Some("image/png"), b"").is_none());
        let oversized = [png.as_slice(), &vec![0u8; MAX_TOOL_IMAGE_BYTES]].concat();
        assert!(tool_media(200, Some("image/png"), &oversized).is_none());
        // The text form is unchanged for every existing consumer.
        let response = tool_response(200, Some("image/png"), &png);
        assert_eq!(response.text, String::from_utf8_lossy(&png));
        assert!(response.media.is_some());
        let json = tool_response(200, Some("application/json"), b"{\"ok\":true}");
        assert_eq!(json.text, "{\"ok\":true}");
        assert!(json.media.is_none());
    }

    #[test]
    fn catalog_identity_validation_omits_only_ambiguous_services() {
        let missing_service = make_service(
            "",
            "Missing",
            "missing",
            vec![make_endpoint("read", "Read")],
        );
        let duplicate_endpoints = make_service(
            "service-dup-endpoints",
            "Duplicate",
            "duplicate",
            vec![
                make_endpoint("read", "Read"),
                make_endpoint("read", "Read again"),
            ],
        );
        let first = make_service(
            "service-1",
            "First",
            "first",
            vec![make_endpoint("one", "One")],
        );
        let duplicate_service = make_service(
            "service-1",
            "Second",
            "second",
            vec![make_endpoint("two", "Two")],
        );
        let healthy = make_service(
            "service-2",
            "Healthy",
            "healthy",
            vec![make_endpoint("a", "A"), make_endpoint("b", "B")],
        );
        let mut services = vec![
            missing_service,
            duplicate_endpoints,
            first,
            duplicate_service,
            healthy,
        ];
        assert_eq!(retain_unambiguous_identities(&mut services), 3);
        let kept: Vec<_> = services
            .iter()
            .map(|service| service.service_slug.as_str())
            .collect();
        assert_eq!(kept, ["first", "healthy"]);
        assert_eq!(retain_unambiguous_identities(&mut services), 0);
    }

    #[test]
    fn duplicate_operation_ids_in_a_producer_spec_keep_every_operation_distinct() {
        let spec = serde_json::json!({
            "openapi": "3.0.0",
            "info": {"title": "Producer", "version": "1"},
            "paths": {
                "/v1/classifiers": {
                    "get": {"operationId": "list_classifiers", "responses": {"200": {"description": "ok"}}},
                    "post": {"operationId": "create_classifier", "responses": {"200": {"description": "ok"}}}
                },
                "/v1/classifiers/all": {
                    "get": {"operationId": "list_classifiers", "responses": {"200": {"description": "ok"}}}
                },
                "/v1/classifiers/legacy": {
                    "get": {"operationId": "list_classifiers", "responses": {"200": {"description": "ok"}}}
                }
            }
        });
        let parsed = openapi_parser::parse_openapi_spec_value(&spec).unwrap();
        assert_eq!(parsed.len(), 4);
        let converted = parsed_endpoints_to_mcp(parsed);
        assert_eq!(converted.endpoints.len(), 4);
        let ids: HashSet<_> = converted
            .endpoints
            .iter()
            .map(|endpoint| endpoint.endpoint_id.as_str())
            .collect();
        assert_eq!(ids.len(), 4, "every operation keeps a distinct identity");
        assert_eq!(converted.durable_metadata.len(), 4);
        let names: Vec<_> = converted
            .endpoints
            .iter()
            .map(|endpoint| endpoint.name.as_str())
            .collect();
        let unique: HashSet<_> = names.iter().copied().collect();
        assert_eq!(unique.len(), 4, "tool names stay callable: {names:?}");
        assert!(names.contains(&"list_classifiers"));
        assert!(names.contains(&"list_classifiers_2"));
        assert!(names.contains(&"list_classifiers_3"));
        // Repeated operationIds use the method/path identity, which is stable
        // and does not depend on the position of the operation in the spec.
        let legacy = converted
            .endpoints
            .iter()
            .find(|endpoint| endpoint.path == "/v1/classifiers/legacy")
            .unwrap();
        assert_eq!(
            legacy.endpoint_id,
            opaque_operation_id(None, "GET", "/v1/classifiers/legacy")
        );
        // A unique operationId keeps its operationId-derived identity.
        let create = converted
            .endpoints
            .iter()
            .find(|endpoint| endpoint.method.eq_ignore_ascii_case("post"))
            .unwrap();
        assert_eq!(
            create.endpoint_id,
            opaque_operation_id(Some("create_classifier"), "POST", "/v1/classifiers")
        );
        let mut services = vec![McpToolService {
            endpoints: converted.endpoints,
            ..make_service("service-1", "Producer", "producer", Vec::new())
        }];
        assert_eq!(retain_unambiguous_identities(&mut services), 0);
    }

    #[test]
    fn service_scope_keeps_only_exact_user_service_identities() {
        let user_service = McpToolService {
            workspace_destinations_pending: false,
            source: McpToolSource::UserManaged {
                user_service_id: "service-allowed".to_string(),
                catalog_service_id: None,
                effective_owner_id: "owner-1".to_string(),
                node_id: None,
                has_server_credential: true,
            },
            ..make_service(
                "service-allowed",
                "Allowed",
                "allowed",
                vec![make_endpoint("read", "Read")],
            )
        };
        let platform = make_service(
            "service-allowed",
            "Platform",
            "platform",
            vec![make_endpoint("read", "Read")],
        );
        let allowed_ids = ["service-allowed".to_string()];
        let scope = ServiceScope::Allowed(&allowed_ids);

        assert!(scope.permits(&user_service));
        assert!(!scope.permits(&platform));
        match &user_service.source {
            McpToolSource::UserManaged {
                user_service_id, ..
            } => assert_eq!(user_service.service_id, *user_service_id),
            McpToolSource::Platform { .. } | McpToolSource::Internal => {
                panic!("expected user-managed source")
            }
        }
    }

    fn test_chat(
        role: crate::models::assistant_conversation::AgentRole,
    ) -> crate::services::assistant_acknowledgement_service::ChatAuthority {
        crate::services::assistant_acknowledgement_service::ChatAuthority {
            guild: None,
            key_version: 0,
            turn_usage: None,
            voice_parent_conversation_id: None,
            channel_guest: None,
            platform_model_context: None,
            automation_work: None,
            execution_group_id: None,
            execution_unsupported: false,
            execution_voice_task: false,
            execution_task: None,
            execution_permission: None,
            business_system_success: false,
            collaboration_thread: false,
            channel_adapter_origin: None,
            invocation_controlled: false,
            invocation_id: None,
            platform_thread: false,
            platform_origin: None,
            org_agent_access: None,
            turn_id: None,
            turn_stopped: false,
            turn_live: false,
            machine_node_ids: Vec::new(),
            saved_login_ids: Vec::new(),
            conversation_id: "conversation".into(),
            user_id: "actor".into(),
            api_key_id: "key".into(),
            role,
            agent_id: "agent".into(),
            agent_name: "agent".into(),
            guest: false,
            confirmation_policy: None,
            report_to: None,
            with_nyxbot: false,
        }
    }

    #[test]
    fn caller_service_scope_covers_unbound_human_and_chat_branches() {
        let ids = ["preferred".to_string()];
        assert!(matches!(
            caller_service_scope("actor", None, None, None, true, &ids),
            ServiceScope::Unrestricted
        ));
        assert!(matches!(
            caller_service_scope("actor", None, None, None, false, &ids),
            ServiceScope::Allowed(values) if values == ids
        ));
        let orchestrator =
            test_chat(crate::models::assistant_conversation::AgentRole::Orchestrator);
        assert!(matches!(
            caller_service_scope("actor", None, None, Some(&orchestrator), false, &ids),
            ServiceScope::Unrestricted
        ));
        let specialist = test_chat(crate::models::assistant_conversation::AgentRole::Subagent);
        assert!(matches!(
            caller_service_scope("actor", None, None, Some(&specialist), false, &ids),
            ServiceScope::Preferring(values) if values == ids
        ));
        let mut guest = test_chat(crate::models::assistant_conversation::AgentRole::Subagent);
        guest.guest = true;
        assert!(matches!(
            caller_service_scope("actor", None, None, Some(&guest), false, &ids),
            ServiceScope::Preferring(values) if values == ids
        ));
        assert!(matches!(
            caller_service_scope("actor", Some("actor"), None, Some(&specialist), false, &ids),
            ServiceScope::Preferring(values) if values == ids
        ));
    }

    #[test]
    fn caller_service_scope_fails_closed_for_bound_owner_without_matching_chat_snapshot() {
        let ids = ["granted".to_string()];
        assert!(matches!(
            caller_service_scope(
                "actor",
                Some("org"),
                None,
                None,
                true,
                &ids,
            ),
            ServiceScope::Allowed(values) if values == ids
        ));
        let matching_access = crate::services::org_agent_service::test_request_access(
            "actor",
            "org",
            crate::services::org_service::OwnerAccess::AsOrgMember {
                org_user_id: "org".into(),
                membership_id: "membership".into(),
                eligibility_revision: 0,
                role: crate::models::org_membership::OrgRole::Member,
                allowed_service_ids: None,
            },
        );
        assert!(matches!(
            caller_service_scope(
                "actor",
                Some("org"),
                Some(&matching_access),
                None,
                true,
                &ids,
            ),
            ServiceScope::Allowed(values) if values == ids
        ));
        assert!(matches!(
            caller_service_scope(
                "other-actor",
                Some("org"),
                Some(&matching_access),
                Some(&test_chat(crate::models::assistant_conversation::AgentRole::Subagent)),
                true,
                &ids,
            ),
            ServiceScope::Allowed(values) if values == ids
        ));
        assert!(matches!(
            caller_service_scope(
                "actor",
                Some("other-org"),
                Some(&matching_access),
                Some(&test_chat(crate::models::assistant_conversation::AgentRole::Subagent)),
                true,
                &ids,
            ),
            ServiceScope::Allowed(values) if values == ids
        ));
        let specialist = test_chat(crate::models::assistant_conversation::AgentRole::Subagent);
        assert!(matches!(
            caller_service_scope(
                "actor",
                Some("org"),
                Some(&matching_access),
                Some(&specialist),
                true,
                &ids,
            ),
            ServiceScope::Organization { .. }
        ));
    }

    #[test]
    fn mcp_operation_descriptor_extracts_generic_proxy_method_and_path() {
        let endpoint = build_generic_proxy_endpoint("custom");
        let mut service = make_service("svc-1", "Custom", "custom", vec![endpoint]);
        service.is_generic_proxy = true;
        let args = serde_json::json!({
            "method": "PATCH",
            "path": "v1/resources/123",
            "body": {
                "name": "updated",
                "api_key": "secret-value"
            }
        });

        let descriptor =
            build_mcp_operation_descriptor(&service, &service.endpoints[0], &args).unwrap();

        assert_eq!(
            descriptor.verb,
            crate::models::service_approval_config::ApprovalVerb::Write
        );
        assert_eq!(descriptor.method.as_deref(), Some("PATCH"));
        assert_eq!(descriptor.resource.as_deref(), Some("/v1/resources/123"));
        assert!(!descriptor.summary.contains("secret-value"));
    }

    #[test]
    fn generic_proxy_descriptor_rejects_unknown_method() {
        let endpoint = build_generic_proxy_endpoint("custom");
        let mut service = make_service("svc-1", "Custom", "custom", vec![endpoint]);
        service.is_generic_proxy = true;
        let args = serde_json::json!({
            "method": "DESTROY",
            "path": "v1/resources/123"
        });

        let error = build_mcp_operation_descriptor(&service, &service.endpoints[0], &args)
            .expect_err("unknown method must be rejected");

        assert!(
            matches!(error, AppError::BadRequest(msg) if msg.contains("Unsupported HTTP method: DESTROY"))
        );
    }

    /// Guests never send method overrides, however a server would read one.
    #[test]
    fn method_overrides_are_recognised_as_servers_read_them() {
        let mut generic = make_service(
            "svc-g",
            "Generic",
            "generic",
            vec![build_generic_proxy_endpoint("Generic")],
        );
        generic.is_generic_proxy = true;
        let overrides = |args: serde_json::Value| {
            let endpoint = &generic.endpoints[0];
            prepare_proxy_tool_call(&generic, endpoint, &args)
                .unwrap()
                .carries_method_override()
        };
        for args in [
            serde_json::json!({"method": "POST", "path": "posts/5?_method=DELETE"}),
            serde_json::json!({"method": "POST", "path": "posts/5", "query": ".method=DELETE"}),
            serde_json::json!({"method": "POST", "path": "posts/5", "query": "_METHOD=delete"}),
            serde_json::json!({"method": "POST", "path": "posts/5", "query": "_method[]=DELETE"}),
            serde_json::json!({"method": "POST", "path": "posts/5", "body": {"_method": ["DELETE"]}}),
            serde_json::json!({"method": "POST", "path": "posts/5", "body": "\u{feff}{\"_method\": \"DELETE\"}"}),
            serde_json::json!({"method": "POST", "path": "posts/5", "body": "a=1&_method=DELETE"}),
            // Read as PHP reads keys: cut at a NUL, `_method…`, Salesforce's.
            serde_json::json!({"method": "POST", "path": "posts/5", "query": "_method%00x=DELETE"}),
            serde_json::json!({"method": "POST", "path": "posts/5", "query": "%20_method=DELETE"}),
            serde_json::json!({"method": "POST", "path": "posts/5", "query": "_HttpMethod=DELETE"}),
            // Facebook Graph's `method` names a changing verb.
            serde_json::json!({"method": "GET", "path": "12345", "query": "method=delete"}),
            // Sent as JSON but not JSON NyxID reads: a server's parser may.
            serde_json::json!({"method": "POST", "path": "posts/5", "body": "{\"a\": 1,}"}),
            // Graph's `method` in a JSON body, and `;` as a separator.
            serde_json::json!({"method": "POST", "path": "12345", "body": {"method": "delete"}}),
            serde_json::json!({"method": "POST", "path": "posts/5", "query": "a=1;_method=DELETE"}),
        ] {
            assert!(overrides(args.clone()), "{args}");
        }
        for args in [
            serde_json::json!({"method": "DELETE", "path": "posts/5"}),
            serde_json::json!({"method": "POST", "path": "charges",
                "body": {"payment_method": "pm_1", "method": "card"}}),
            serde_json::json!({"method": "POST", "path": "notes", "body": {"text": "_method"}}),
            serde_json::json!({"method": "GET", "path": "search", "query": "q=_method"}),
            // A JSON body is read by its keys, not as a form.
            serde_json::json!({"method": "POST", "path": "notes",
                "body": {"text": "see https://x.test/?a=1&_method=DELETE"}}),
            // Reading verbs, and `method` naming the verb the call is sent
            // with (a webhook's method, Twilio's `Method=POST`).
            serde_json::json!({"method": "GET", "path": "12345", "query": "method=get"}),
            serde_json::json!({"method": "POST", "path": "hooks", "body": {"method": "POST"}}),
            serde_json::json!({"method": "POST", "path": "Calls.json", "query": "Method=POST"}),
            // An empty body, as models send with a GET.
            serde_json::json!({"method": "GET", "path": "items", "body": ""}),
        ] {
            assert!(!overrides(args.clone()), "{args}");
        }
        let header = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            method: "POST".to_string(),
            path: "/posts/{id}".to_string(),
            parameters: Some(serde_json::json!([
                {"name": "id", "in": "path", "required": true},
                {"name": "X_HTTP_Method_Override", "in": "header"}
            ])),
            ..make_endpoint("update_post", "Update a post")
        };
        let service = make_service("svc-h", "Posts", "posts", vec![]);
        assert!(
            prepare_proxy_tool_call(
                &service,
                &header,
                &serde_json::json!({"id": "5", "X_HTTP_Method_Override": "DELETE"}),
            )
            .unwrap()
            .carries_method_override()
        );
        // A form endpoint's body is read as a form even when it looks like
        // JSON.
        let form = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            method: "POST".to_string(),
            path: "/Messages.json".to_string(),
            request_content_type: Some("application/x-www-form-urlencoded".to_string()),
            ..make_endpoint("send_sms", "Send a message")
        };
        let prepared = |body: &str| {
            prepare_proxy_tool_call(&service, &form, &serde_json::json!({"body": body}))
                .unwrap()
                .carries_method_override()
        };
        assert!(prepared("{\"a\":\"&_method=DELETE&\"}"));
        assert!(!prepared("Body=please+remove+it&To=1"));
    }

    #[tokio::test]
    async fn mounted_spec_lists_operation_with_a_partially_resolved_body() {
        use serde_json::json;
        let _cache_guard = crate::services::api_docs_service::SpecCacheTestGuard::acquire();
        let url = "https://example.com/referenced-body.json";
        let mut spec = json!({
            "openapi": "3.0.3",
            "paths": {"/entry": {"post": {"operationId": "save_entry",
                "requestBody": {"content": {"application/json": {"schema": {"$ref": "#/alias0"}}}}
            }}}
        });
        for index in 0..24 {
            spec[format!("alias{index}")] = json!({"$ref": format!("#/alias{}", index + 1)});
        }
        spec["alias24"] = json!({"type": "string"});
        crate::services::api_docs_service::cache_test_spec(url, Some("owner"), spec);
        let parsed = try_user_spec_endpoints(url, "owner", "service")
            .await
            .unwrap();
        assert_eq!(parsed.endpoints.len(), 1);
        let endpoint = &parsed.endpoints[0];
        assert_eq!(endpoint.name, "save_entry");
        assert!(endpoint.request_body_schema.as_ref().unwrap()["$ref"].is_string());
        let cached = api_docs_service::fetch_mcp_spec(url, "owner")
            .await
            .unwrap();
        assert!(cached.mcp_endpoints.get().is_some());
    }

    /// A service that mounts NyxID's hosted overlay by URL gets it from the
    /// compiled overlay, as a catalog contract: its read-only POST searches
    /// are reads for guests.
    #[tokio::test]
    async fn mounted_hosted_overlays_are_catalog_contracts() {
        let parsed = try_user_spec_endpoints(
            "https://nyx.example/api/v1/catalog-specs/notion/openapi.json",
            "owner",
            "service",
        )
        .await
        .unwrap();
        let search = parsed
            .endpoints
            .iter()
            .find(|endpoint| endpoint.name == "notion_search")
            .unwrap();
        let metadata = parsed.durable_metadata[&search.endpoint_id];
        assert!(metadata.catalog_contract);
        assert_eq!(metadata.risk, Some(EndpointRisk::Read));
    }

    #[test]
    fn github_operation_scopes_capture_owner_and_repo_on_every_repository_route() {
        use crate::services::{catalog_spec_registry, proxy_authorization};
        let spec = catalog_spec_registry::spec_for_key("github").unwrap();
        let limits: nyxid_permissions::values::InputRules =
            serde_json::from_value(serde_json::json!({
                "path": {
                    "owner": {"type":"exact","value":"octo"},
                    "repo": {"type":"one_of","values":["example","site"]}
                }
            }))
            .unwrap();
        for op in openapi_parser::parse_hosted_openapi_spec_value(&spec).unwrap() {
            if !op.path.starts_with("/repos/") {
                continue;
            }
            let rule = proxy_authorization::rule_from_endpoint(
                &op.method,
                &op.path,
                op.parameters.as_ref(),
            )
            .unwrap();
            let mut template = op.path.clone();
            for param in op.parameters.as_ref().unwrap().as_array().unwrap() {
                let name = param["name"].as_str().unwrap();
                if param["in"] == "path" && !matches!(name, "owner" | "repo") {
                    template = template.replace(&format!("{{{name}}}"), "7");
                }
            }
            for (owner, repo, allowed) in [
                ("octo", "site", true),
                ("other", "site", false),
                ("octo", "other", false),
            ] {
                let path = template.replace("{owner}", owner).replace("{repo}", repo);
                let canonical =
                    proxy_authorization::CanonicalPath::from_rest_decoded(&path).unwrap();
                let args = proxy_authorization::match_path_arguments(&rule, &canonical).unwrap();
                assert_eq!(
                    limits.check(&args, None, &[], None).is_ok(),
                    allowed,
                    "{path}"
                );
            }
        }
    }

    #[tokio::test]
    async fn github_operations_follow_owner_and_guest_modes() {
        use crate::models::{
            assistant_agent::GuestAccess::{All, Read, Use},
            assistant_settings::AccessMode::{AskEveryTime, Autopilot, Nyxmode},
        };
        use crate::services::{
            agent_operation_scope_service::guest_level_allows,
            assistant_acknowledgement_service::{
                owner_confirmation_required, service_action_class,
            },
            catalog_spec_registry,
        };

        for slug in ["api-github", "api-github-pat"] {
            let spec = catalog_spec_registry::spec_for_slug(slug).unwrap();
            let url = format!("https://nyx.example/api/v1/catalog-specs/{slug}/openapi.json");
            let parsed = try_user_spec_endpoints(&url, "owner", "service")
                .await
                .unwrap();
            for (name, read, destructive, changes_existing) in [
                ("get_ref", true, false, None),
                ("create_ref", false, false, Some(false)),
                ("get_git_commit", true, false, Some(false)),
                ("create_blob", false, false, Some(false)),
                ("create_tree", false, false, Some(false)),
                ("create_commit", false, false, Some(false)),
                ("update_ref", false, false, Some(true)),
                ("create_or_update_file", false, true, Some(true)),
                ("create_pull_request", false, false, None),
                ("list_issue_comments", true, false, Some(false)),
                ("list_labels", true, false, Some(false)),
                ("list_milestones", true, false, Some(false)),
                ("list_pull_request_files", true, false, Some(false)),
                ("list_pull_request_reviews", true, false, Some(false)),
                (
                    "list_pull_request_review_comments",
                    true,
                    false,
                    Some(false),
                ),
                ("get_combined_status", true, false, Some(false)),
                ("list_check_runs_for_ref", true, false, Some(false)),
                ("list_workflow_runs", true, false, Some(false)),
                ("get_workflow_run", true, false, Some(false)),
                ("list_workflow_run_jobs", true, false, Some(false)),
                ("get_commit", true, false, Some(false)),
                ("compare_commits", true, false, Some(false)),
                ("list_releases", true, false, Some(false)),
                ("update_issue", false, false, Some(true)),
                ("update_pull_request", false, false, Some(true)),
                ("create_pull_request_review", false, false, Some(true)),
                ("reply_to_review_comment", false, false, Some(false)),
                ("request_reviewers", false, false, Some(true)),
                ("add_labels", false, false, Some(true)),
                ("add_assignees", false, false, Some(true)),
                ("update_pull_request_branch", false, false, Some(true)),
                ("rerun_failed_jobs", false, false, Some(true)),
                ("merge_pull_request", false, true, Some(true)),
                ("delete_ref", false, true, Some(true)),
                ("list_workflows", true, false, Some(false)),
                ("get_workflow", true, false, Some(false)),
                ("list_runs_for_workflow", true, false, Some(false)),
                ("dispatch_workflow", false, false, Some(true)),
                ("enable_workflow", false, false, Some(true)),
                ("disable_workflow", false, true, Some(true)),
                ("rerun_workflow", false, false, Some(true)),
                ("cancel_workflow_run", false, false, Some(true)),
                ("force_cancel_workflow_run", false, true, Some(true)),
                ("approve_workflow_run", false, true, Some(true)),
                ("delete_workflow_run", false, true, Some(true)),
                ("get_workflow_job", true, false, Some(false)),
                ("get_workflow_job_log", true, false, Some(false)),
                ("rerun_workflow_job", false, false, Some(true)),
                ("list_check_run_annotations", true, false, Some(false)),
                ("list_workflow_run_artifacts", true, false, Some(false)),
                ("list_pending_deployments", true, false, Some(false)),
                ("review_pending_deployments", false, true, Some(true)),
                ("list_environments", true, false, Some(false)),
                ("list_repo_variables", true, false, Some(false)),
                ("create_repo_variable", false, false, Some(false)),
                ("update_repo_variable", false, false, Some(true)),
                ("delete_repo_variable", false, true, Some(true)),
            ] {
                let endpoint = parsed
                    .endpoints
                    .iter()
                    .find(|e| e.name == name)
                    .expect(name);
                let operation = &spec["paths"][&endpoint.path][endpoint.method.to_lowercase()];
                assert_eq!(operation["x-aevatar-tool"]["name"], name);
                assert_eq!(operation["x-aevatar-tool"]["readOnly"], read);
                assert_eq!(operation["x-aevatar-tool"]["destructive"], destructive);
                assert_eq!(operation["x-aevatar-tool"]["requiresApproval"], !read);
                let metadata = parsed.durable_metadata[&endpoint.endpoint_id];
                assert_eq!(metadata.changes_existing, changes_existing);
                assert_eq!(
                    metadata.risk,
                    Some(if read {
                        EndpointRisk::Read
                    } else {
                        EndpointRisk::Write
                    })
                );
                let effects = operation_effects(&endpoint.method.parse().unwrap(), metadata);
                let class = service_action_class(effects.reads, effects.destructive);
                assert_eq!(
                    [Nyxmode, AskEveryTime, Autopilot]
                        .map(|mode| owner_confirmation_required(mode, class)),
                    [destructive, !read, false],
                    "{slug} {name}"
                );
                assert_eq!(
                    [Read, Use, All].map(|level| guest_level_allows(level, effects)),
                    [read, !destructive && changes_existing != Some(true), true],
                    "{slug} {name}"
                );
            }
        }
    }

    #[tokio::test]
    async fn async_contract_is_trusted_only_from_compiled_overlay() {
        let hosted = try_user_spec_endpoints(
            "https://nyx.example/api/v1/catalog-specs/chrono-sandbox/openapi.json",
            "owner",
            "service",
        )
        .await
        .unwrap();
        assert!(hosted.endpoints.iter().any(|e| e.async_operation.is_some()));
        let spec = super::super::catalog_spec_registry::spec_for_key("chrono-sandbox").unwrap();
        let remote =
            parsed_endpoints_to_mcp(openapi_parser::parse_openapi_spec_value(&spec).unwrap());
        assert!(remote.endpoints.iter().all(|e| e.async_operation.is_none()));
    }

    #[test]
    fn hosted_catalog_overlays_are_recognised_by_url() {
        assert!(hosted_catalog_spec_url(
            "https://nyx.example/api/v1/catalog-specs/notion/openapi.json"
        ));
        assert!(!hosted_catalog_spec_url(
            "https://api.example.com/openapi.json"
        ));
        assert!(!hosted_catalog_spec_url("not a url"));
    }

    /// An instance-mounted spec of a catalog service keeps the overlay's
    /// destructive markers where its operations match.
    #[test]
    fn mounted_specs_of_catalog_services_keep_overlay_markers() {
        let endpoint = |name: &str, path: &str| McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            method: "POST".to_string(),
            path: path.to_string(),
            ..make_endpoint(name, name)
        };
        let mut published = ParsedMcpEndpoints {
            endpoints: vec![
                endpoint("delete_message", "/deleteMessage"),
                endpoint("send_message", "/sendMessage"),
            ],
            durable_metadata: HashMap::from([
                (
                    "endpoint-delete_message".to_string(),
                    McpDurableEndpointMetadata::default(),
                ),
                (
                    "endpoint-send_message".to_string(),
                    McpDurableEndpointMetadata::default(),
                ),
            ]),
        };
        // A mounted spec saying an edit "only acts" loses to the overlay.
        published
            .durable_metadata
            .get_mut("endpoint-send_message")
            .unwrap()
            .changes_existing = Some(false);
        published
            .endpoints
            .push(endpoint("edit_message_text", "/editMessageText"));
        published.durable_metadata.insert(
            "endpoint-edit_message_text".to_string(),
            McpDurableEndpointMetadata {
                changes_existing: Some(false),
                ..Default::default()
            },
        );
        mark_catalog_operations(&mut published, "api-telegram-bot");
        assert_eq!(
            published.durable_metadata["endpoint-edit_message_text"].changes_existing,
            Some(true)
        );
        assert!(published.durable_metadata["endpoint-delete_message"].destructive);
        assert!(!published.durable_metadata["endpoint-send_message"].destructive);
        assert_eq!(
            published.durable_metadata["endpoint-send_message"].changes_existing,
            Some(false)
        );
    }

    /// Catalog rows take the destructive marker from the service's hosted
    /// overlay, matched by name or route; other services have none.
    #[test]
    fn catalog_rows_carry_their_overlay_destructive_markers() {
        let row = |name: &str, method: &str, path: &str| ServiceEndpoint {
            data_scope: None,
            cost_class: None,
            execution: Default::default(),
            publication: Default::default(),
            async_operation: None,
            target_id: None,
            id: format!("ep-{name}"),
            service_id: "svc".to_string(),
            name: name.to_string(),
            description: None,
            method: method.to_string(),
            path: path.to_string(),
            parameters: None,
            request_body_schema: None,
            request_content_type: None,
            request_body_required: false,
            response_description: None,
            response: OperationResponseContract::default(),
            risk: None,
            supports_idempotency_key: false,
            is_active: true,
            operation_generation: 1,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        let delete = row("delete_message", "POST", "/deleteMessage");
        let send = row("send_message", "POST", "/sendMessage");
        let rows = [&delete, &send];
        let marked = service_endpoint_durable_metadata(&rows, Some("api-telegram-bot"));
        assert!(marked["ep-delete_message"].destructive);
        assert!(!marked["ep-send_message"].destructive);
        let unmarked = service_endpoint_durable_metadata(&rows, None);
        assert!(!unmarked["ep-delete_message"].destructive);
        let edit = row("chat_update", "POST", "/chat.update");
        let edited = service_endpoint_durable_metadata(&[&edit], Some("api-slack"));
        assert_eq!(edited["ep-chat_update"].changes_existing, Some(true));
        // Stored rows are catalog contracts; only theirs may widen reads.
        assert!(edited["ep-chat_update"].catalog_contract);
    }

    #[test]
    fn cma_remote_discovery_keeps_async_contracts_and_generic_http_effects() {
        for names in [
            [
                "create_agent",
                "get_provisioning",
                "run_task",
                "get_task",
                "control_task",
                "delete_agent",
            ],
            [
                "post_api_v1_agents",
                "get_api_v1_agent_lifecycle_id",
                "post_api_v2_agents_agent_id_responses",
                "get_api_v2_responses_response_id",
                "post_api_v2_agents_agent_id_responses_response_id_controls",
                "delete_api_v1_agents_id",
            ],
        ] {
            let mut spec = serde_json::json!({
                "openapi": "3.1.0",
                "info": {"title": "CMA discovery fixture", "version": "1"},
                "paths": {}
            });
            for (method, path, name) in [
                ("post", "/api/v1/agents", names[0]),
                ("get", "/api/v1/agent-lifecycle/{id}", names[1]),
                ("post", "/api/v2/agents/{agent_id}/responses", names[2]),
                ("get", "/api/v2/responses/{response_id}", names[3]),
                (
                    "post",
                    "/api/v2/agents/{agent_id}/responses/{response_id}/controls",
                    names[4],
                ),
                ("delete", "/api/v1/agents/{id}", names[5]),
            ] {
                spec["paths"][path][method] = serde_json::json!({
                    "operationId": name,
                    "responses": {"200": {"description": "Observed result"}}
                });
            }
            let mut published =
                parsed_endpoints_to_mcp(openapi_parser::parse_openapi_spec_value(&spec).unwrap());
            assert_eq!(published.endpoints.len(), names.len());
            assert!(
                published
                    .endpoints
                    .iter()
                    .all(|endpoint| endpoint.async_operation.is_none())
            );

            mark_catalog_operations(&mut published, "cma");

            for (submit, status, presentation) in [
                (
                    names[0],
                    names[1],
                    crate::models::async_service_operation::CmaOperationKind::Provisioning,
                ),
                (
                    names[2],
                    names[3],
                    crate::models::async_service_operation::CmaOperationKind::Response,
                ),
            ] {
                let contract = published
                    .endpoints
                    .iter()
                    .find(|endpoint| endpoint.name == submit)
                    .unwrap()
                    .async_operation
                    .as_ref()
                    .unwrap();
                assert_eq!(contract.presentation, Some(presentation));
                assert_eq!(contract.status_operation, status);
                assert_eq!(contract.result_operation, status);
            }
            for endpoint in &published.endpoints {
                let metadata = published.durable_metadata[&endpoint.endpoint_id];
                assert!(!metadata.catalog_contract);
                assert!(!metadata.destructive, "{}", endpoint.name);
                assert_eq!(metadata.changes_existing, None, "{}", endpoint.name);
                let effects = operation_effects(&endpoint.method.parse().unwrap(), metadata);
                match endpoint.method.as_str() {
                    "GET" => assert!(effects.reads && effects.uses && !effects.destructive),
                    "POST" => assert!(!effects.reads && effects.uses && !effects.destructive),
                    "DELETE" => assert!(!effects.reads && !effects.uses && effects.destructive),
                    method => panic!("unexpected test method {method}"),
                }
            }
        }
    }

    #[test]
    fn generic_proxy_dispatch_requires_service_and_endpoint_identity() {
        let sentinel = build_generic_proxy_endpoint("custom");
        let mut fixed = make_endpoint("fixed_read", "Fixed read");
        fixed.path = "/fixed".to_string();
        let generic_args = serde_json::json!({
            "method": "PATCH",
            "path": "v1/arbitrary"
        });

        let mut generic_service = make_service("svc-g", "Generic", "generic", vec![]);
        generic_service.is_generic_proxy = true;
        let ordinary_service = make_service("svc-o", "Ordinary", "ordinary", vec![]);

        assert!(is_generic_proxy_dispatch(&generic_service, &sentinel));
        assert!(!is_generic_proxy_dispatch(&ordinary_service, &sentinel));
        assert!(!is_generic_proxy_dispatch(&generic_service, &fixed));
        assert!(!is_generic_proxy_dispatch(&ordinary_service, &fixed));

        let generic = build_mcp_operation_descriptor(&generic_service, &sentinel, &generic_args)
            .expect("generic service sentinel accepts generic arguments");
        assert_eq!(generic.method.as_deref(), Some("PATCH"));
        assert_eq!(generic.resource.as_deref(), Some("/v1/arbitrary"));

        let typed_sentinel =
            build_mcp_operation_descriptor(&ordinary_service, &sentinel, &generic_args)
                .expect_err("a sentinel on a non-generic service remains a typed endpoint");
        assert!(matches!(typed_sentinel, AppError::BadRequest(_)));

        let typed_fixed =
            build_mcp_operation_descriptor(&generic_service, &fixed, &serde_json::json!({}))
                .expect("a fixed descriptor on a generic-only service remains typed");
        assert_eq!(typed_fixed.method.as_deref(), Some("GET"));
        assert_eq!(typed_fixed.resource.as_deref(), Some("/fixed"));
    }

    #[test]
    fn endpoint_proxy_args_reject_unknown_method() {
        let mut endpoint = make_endpoint("bad", "Bad");
        endpoint.method = "DESTROY".to_string();

        let error = build_proxy_args(&endpoint, &serde_json::json!({}))
            .expect_err("unknown endpoint method must be rejected");

        assert!(
            matches!(error, AppError::BadRequest(msg) if msg.contains("Unsupported HTTP method for MCP endpoint"))
        );
    }

    #[test]
    fn tool_search_prefers_identifiers_to_titles_and_titles_to_summaries() {
        let query = ToolSearch::new("add a schedule");
        let title = query.rank("nyxid__draft_workspace", "Add an agent.\nUse a card.");
        let summary = query.rank("nyxid__other", "Add an agent.\nUse a card.");
        assert!(query.rank("nyxid__create_schedule", "") > title);
        assert!(title > summary);

        for query in ["work workspace", "workspace work"] {
            let matcher = ToolSearch::new(query);
            let one = matcher.rank("svc__workspace", "").unwrap();
            assert_eq!(one.identifier, 1);
            assert_eq!(one.matched, 2);
            assert!(matcher.rank("svc__workspace_work", "").unwrap() > one);
        }

        let services = [make_service(
            "svc",
            "Tasks",
            "tasks",
            vec![
                make_endpoint("add_item_detail", "Detail"),
                make_endpoint("add_item", "Add"),
            ],
        )];
        let results = search_all_tools(&services, "tasks__add_item");
        assert_eq!(results.matches[0].name, "tasks__add_item");
    }

    #[test]
    fn only_whole_words_in_native_summaries_break_description_ties() {
        let query = ToolSearch::new("assign");
        let summary = "Assign work.\nUse the selected workspace.";
        let incidental = query.rank("nyxid__list", "Read assignments.\nUse a workspace.");
        assert!(query.rank("nyxid__create", summary) > incidental);
        assert!(query.rank("provider__assign", "") > query.rank("nyxid__create", summary));
        assert_eq!(query.rank("provider__create", summary), incidental);
        assert_eq!(
            query.rank("nyxid__list", "List work.\nAssign later."),
            incidental
        );
        let query = ToolSearch::new("assign work");
        assert!(query.rank("provider__assign", "Work") > query.rank("nyxid__create", summary));
    }

    #[test]
    fn native_machine_search_reuses_word_matching_and_full_match_ranking() {
        for query in ["browser screenshot", "web page navigate"] {
            let matcher = ToolSearch::new(query);
            let mut matches: Vec<_> = crate::services::machine_tools::definitions()
                .into_iter()
                .filter_map(|tool| {
                    matcher
                        .rank(&tool.name, &tool.description)
                        .map(|rank| (rank, tool.name))
                })
                .collect();
            matches.sort_by_key(|(rank, _)| std::cmp::Reverse(*rank));
            assert_eq!(matches[0].1, "nyx__machine_browser", "{query}");
        }
        let matcher = ToolSearch::new("browser screenshot");
        assert!(
            matcher.rank("browser", "screenshot").unwrap()
                > matcher.rank("browser", "other").unwrap()
        );
    }

    // -- search_all_tools tests --

    #[test]
    fn search_all_tools_empty_query_matches_everything() {
        let services = vec![make_service(
            "svc-1",
            "Weather",
            "weather",
            vec![make_endpoint("get_forecast", "Get weather forecast")],
        )];

        let result = search_all_tools(&services, "");
        // Empty string is contained in everything, so all tools should match
        assert_eq!(result.matches.len(), 1);
        assert_eq!(result.matched_service_ids.len(), 1);
    }

    #[test]
    fn search_all_tools_respects_max_results() {
        let endpoints: Vec<McpToolEndpoint> = (0..30)
            .map(|i| make_endpoint(&format!("ep_{i}"), &format!("Endpoint {i} does stuff")))
            .collect();
        let services = vec![make_service("svc-1", "BigService", "big", endpoints)];

        let result = search_all_tools(&services, "stuff");
        assert_eq!(result.matches.len(), MAX_SEARCH_RESULTS);
    }

    #[test]
    fn search_all_tools_multi_service_matching() {
        let services = vec![
            make_service(
                "svc-1",
                "Weather",
                "weather",
                vec![make_endpoint("get_forecast", "Get weather forecast")],
            ),
            make_service(
                "svc-2",
                "News",
                "news",
                vec![make_endpoint(
                    "get_weather_news",
                    "Get weather-related news",
                )],
            ),
        ];

        let result = search_all_tools(&services, "weather");
        assert_eq!(result.matches.len(), 2);
        assert_eq!(result.matched_service_ids.len(), 2);
        assert!(result.matched_service_ids.contains(&"svc-1".to_string()));
        assert!(result.matched_service_ids.contains(&"svc-2".to_string()));
    }

    #[test]
    fn search_all_tools_matches_words_in_any_order_and_ranks_full_matches_first() {
        let services = vec![
            make_service(
                "ornn",
                "Ornn",
                "ornn-api",
                vec![
                    make_endpoint("searchskills", "Search published skills"),
                    make_endpoint("getformatrules", "Skill format rules"),
                ],
            ),
            make_service(
                "ha",
                "Home Assistant at office",
                "home-assistant",
                vec![
                    make_endpoint("getentitystate", "Read an entity"),
                    make_endpoint("lightturnon", "Turn a light on"),
                    make_endpoint("switchturnoff", "Turn a switch off"),
                ],
            ),
        ];
        // Word order does not matter and every word need not be adjacent.
        for query in ["skill search", "search skills", "SKILL-SEARCH"] {
            let result = search_all_tools(&services, query);
            assert_eq!(result.matches[0].name, "ornn-api__searchskills", "{query}");
        }
        // Concatenated operation names match by substring; tools that contain
        // every word rank above partial matches, which are still returned.
        let result = search_all_tools(&services, "entity state");
        assert_eq!(result.matches.len(), 1);
        assert_eq!(result.matches[0].name, "home-assistant__getentitystate");
        let result = search_all_tools(&services, "state entity light");
        let names: Vec<_> = result.matches.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "home-assistant__getentitystate",
                "home-assistant__lightturnon"
            ]
        );
        let result = search_all_tools(&services, "light state");
        assert_eq!(result.matches.len(), 2);
        let names: Vec<_> = result.matches.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "home-assistant__getentitystate",
                "home-assistant__lightturnon"
            ]
        );
        // The service name is searchable too.
        let result = search_all_tools(&services, "home assistant office");
        assert_eq!(result.matches.len(), 3);
        assert_eq!(result.matched_service_ids, vec!["ha".to_string()]);
    }

    #[test]
    fn search_all_tools_no_match() {
        let services = vec![make_service(
            "svc-1",
            "Weather",
            "weather",
            vec![make_endpoint("get_forecast", "Get weather forecast")],
        )];

        let result = search_all_tools(&services, "zzz_nonexistent_zzz");
        assert!(result.matches.is_empty());
        assert!(result.matched_service_ids.is_empty());
    }

    #[test]
    fn search_all_tools_matches_connection_id_only_exactly() {
        let shadowed_uuid = "550e8400-e29b-41d4-a716-446655440add";
        let services = vec![
            make_service(
                shadowed_uuid,
                "Weather",
                "weather",
                vec![
                    make_endpoint("get_forecast", "Get weather forecast"),
                    make_endpoint("get_alerts", "Get weather alerts"),
                ],
            ),
            make_service(
                "svc-2",
                "Address Book",
                "contacts",
                vec![make_endpoint(
                    "search_contacts",
                    "Search contacts; unrelated identifier fragment e29b",
                )],
            ),
            make_service(
                "svc-3",
                "Add Entries",
                "address-tools",
                vec![make_endpoint("add_entry", "Add an entry")],
            ),
        ];

        let exact = search_all_tools(&services, &format!("  {shadowed_uuid}  "));
        assert_eq!(
            exact
                .matches
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["weather__get_forecast", "weather__get_alerts"]
        );

        // The UUID contains "add", but ordinary search must not inspect ID
        // substrings or return the unrelated Weather connection.
        let ordinary = search_all_tools(&services, "add");
        assert!(
            !ordinary
                .matched_service_ids
                .contains(&shadowed_uuid.to_string())
        );
        assert_eq!(
            ordinary
                .matches
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["address-tools__add_entry", "contacts__search_contacts"]
        );

        // Removing the ID from the searchable text preserves normal relevance
        // and input ordering for a non-ID query.
        let normal = search_all_tools(&services, "search");
        assert_eq!(
            normal
                .matches
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["contacts__search_contacts"]
        );
    }

    // -- list_connected_services tests --

    #[test]
    fn plugin_skill_only_names_real_annotated_meta_tools() {
        // The Claude and Codex plugin skills are rendered from this template by
        // scripts/sync-plugins.py. Renaming or removing a meta tool must fail
        // here instead of shipping a skill that tells agents to call it.
        const SKILL: &str =
            include_str!("../../../integrations/plugin-source/skills/nyxid/SKILL.md");
        let defined: HashSet<String> = generate_tool_definitions(&[], None)
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        let named: std::collections::BTreeSet<String> = SKILL
            .match_indices("nyx__")
            .map(|(start, _)| {
                SKILL[start..]
                    .chars()
                    .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_')
                    .collect()
            })
            .collect();
        assert!(!named.is_empty(), "plugin skill names no MCP tools");
        for name in &named {
            assert!(
                defined.contains(name),
                "plugin skill names unknown MCP tool {name}"
            );
            assert!(
                tool_annotations(name, &[]).is_some(),
                "plugin skill names {name}, which has no annotations"
            );
        }
    }

    #[test]
    fn workspace_cards_use_the_published_operation_and_prepared_target() {
        use crate::services::assistant_card_text as display;
        let mut endpoint = make_endpoint("list_repo_issues", "Not display text");
        let service = make_service(
            "connection-id",
            "GitHub (Personal Access Token)",
            "api-github-pat",
            vec![endpoint.clone()],
        );
        let card = display::service_action(
            &service,
            &endpoint,
            "/repos/acme/docs/issues",
            Some("api-github-pat"),
        );
        assert_eq!(
            display::summary(&card),
            "List repository issues · acme/docs\nService · GitHub (Personal Access Token)"
        );
        assert_eq!(
            card.identifiers,
            ["connection-id", "endpoint-list_repo_issues"]
        );
        endpoint.path = "/files/{path}".into();
        endpoint.name = "read_file".into();
        let file = display::service_action(&service, &endpoint, "/files/report.pdf", None);
        assert_eq!(display::render(&file.lines[0]), "Read file · report.pdf");
    }

    #[test]
    fn humanize_operation_name_reads_as_prose() {
        assert_eq!(humanize_operation_name("list_items"), "List items");
        assert_eq!(humanize_operation_name("create-issue"), "Create issue");
        assert_eq!(humanize_operation_name("getUserRepos"), "Get user repos");
        assert_eq!(
            humanize_operation_name("List repositories"),
            "List repositories"
        );
        assert_eq!(humanize_operation_name("  "), "Call operation");
    }

    #[test]
    fn meta_tool_schemas_have_no_top_level_combinators() {
        // Anthropic and OpenAI (strict) tool APIs reject a top-level
        // anyOf/oneOf/allOf; one such schema can fail a client's whole tool list.
        for tool in generate_tool_definitions(&[], None) {
            assert_eq!(tool.input_schema["type"], "object", "{}", tool.name);
            for keyword in ["anyOf", "oneOf", "allOf", "not"] {
                assert!(
                    tool.input_schema.get(keyword).is_none(),
                    "{} uses top-level {keyword}",
                    tool.name
                );
            }
        }
        let connect = generate_tool_definitions(&[], None)
            .into_iter()
            .find(|tool| tool.name == "nyx__connect_service")
            .unwrap();
        assert!(connect.input_schema["properties"]["service_id"].is_object());
        assert!(connect.input_schema["properties"]["service_slug"].is_object());
        for guidance in ["already_connected", "no separate account", "one short line"] {
            assert!(connect.description.contains(guidance), "missing {guidance}");
        }
    }

    #[test]
    fn tool_annotations_cover_every_meta_tool_with_boolean_hints() {
        let skillset = tool_annotations("nyxid__skillset_read", &[]).unwrap();
        assert_eq!(skillset["readOnlyHint"], true);
        assert_eq!(skillset["destructiveHint"], false);
        for tool in generate_tool_definitions(&[], None) {
            let annotations = tool_annotations(&tool.name, &[])
                .unwrap_or_else(|| panic!("{} has no annotations", tool.name));
            for hint in ["readOnlyHint", "destructiveHint", "openWorldHint"] {
                assert!(
                    annotations[hint].is_boolean(),
                    "{} is missing boolean {hint}",
                    tool.name
                );
            }
            assert!(
                annotations["title"].as_str().is_some_and(|t| !t.is_empty()),
                "{} is missing a title",
                tool.name
            );
        }
        let call_tool = tool_annotations("nyx__call_tool", &[]).unwrap();
        assert_eq!(call_tool["destructiveHint"], true);
        let search = tool_annotations("nyx__search_tools", &[]).unwrap();
        assert_eq!(search["readOnlyHint"], true);
    }

    #[test]
    fn notification_digest_annotations_are_read_only_and_have_a_title() {
        assert_eq!(
            tool_annotations("nyxid__list_notifications", &[]).unwrap(),
            serde_json::json!({
                "title": "Read NyxBot notifications",
                "readOnlyHint": true,
                "destructiveHint": false,
                "openWorldHint": false,
            })
        );
    }

    #[test]
    fn tool_annotations_follow_service_endpoint_method() {
        let mut delete = make_endpoint("remove_item", "Remove an item");
        delete.method = "DELETE".to_string();
        let mut create = make_endpoint("create_item", "Create an item");
        create.method = "post".to_string();
        let services = [make_service(
            "svc-1",
            "Items",
            "items",
            vec![make_endpoint("list_items", "List items"), delete, create],
        )];

        let hints = |name: &str| {
            let a = tool_annotations(name, &services).unwrap();
            (a["readOnlyHint"].clone(), a["destructiveHint"].clone())
        };
        assert_eq!(
            hints("items__list_items"),
            (serde_json::json!(true), serde_json::json!(false))
        );
        assert_eq!(
            hints("items__remove_item"),
            (serde_json::json!(false), serde_json::json!(true))
        );
        assert_eq!(
            hints("items__create_item"),
            (serde_json::json!(false), serde_json::json!(false))
        );
        assert!(tool_annotations("items__unknown", &services).is_none());

        let mut generic = make_service(
            "svc-2",
            "Proxy",
            "items",
            vec![make_endpoint("list_items", "List items")],
        );
        generic.is_generic_proxy = true;
        let generic = [generic];
        let a = tool_annotations("items__list_items", &generic).unwrap();
        assert_eq!(a["destructiveHint"], true);
        assert_eq!(a["title"], "Proxy: Send a request");

        assert_eq!(
            tool_annotations("items__remove_item", &services).unwrap()["title"],
            "Items: Remove item"
        );
    }

    #[test]
    fn list_connected_services_filters_by_name_slug_and_description() {
        let mut weather = make_service(
            "svc-1",
            "Forecast Service",
            "weather",
            vec![make_endpoint("get_forecast", "Get weather forecast")],
        );
        weather.description = Some("Hourly climate data".to_string());
        let news = make_service(
            "svc-2",
            "News",
            "news",
            vec![make_endpoint("headlines", "Get headlines")],
        );

        let services = [weather, news];
        for query in ["FORECAST", "weather", "CLIMATE"] {
            let result = list_connected_services(&services, Some(query));
            let matches = result["services"].as_array().expect("services array");

            assert_eq!(result["count"], 1);
            assert_eq!(matches[0]["service_id"], "svc-1");
            assert_eq!(matches[0]["tool_count"], 1);
            assert_eq!(matches[0]["source"], "platform");
        }
    }

    #[test]
    fn list_connected_services_matches_connection_id_only_exactly() {
        let id = "550e8400-e29b-41d4-a716-446655440add";
        let services = [
            make_service(
                id,
                "Weather",
                "weather",
                vec![make_endpoint("get_forecast", "Get weather forecast")],
            ),
            make_service(
                "svc-2",
                "Address Book",
                "contacts",
                vec![make_endpoint("search_contacts", "Search contacts")],
            ),
        ];

        let exact =
            list_connected_services(&services, Some("  550E8400-E29B-41D4-A716-446655440ADD  "));
        assert_eq!(exact["count"], 1);
        assert_eq!(exact["services"][0]["service_id"], id);

        let ordinary = list_connected_services(&services, Some("add"));
        assert_eq!(ordinary["count"], 1);
        assert_eq!(ordinary["services"][0]["service_id"], "svc-2");
    }

    #[tokio::test]
    async fn connected_service_loader_excludes_unconnected_and_marks_unavailable() {
        let Some(db) = connect_test_database("mcp_connected_services").await else {
            eprintln!("skipping MCP connected-services test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let connected_id = uuid::Uuid::new_v4().to_string();
        let unconnected_id = uuid::Uuid::new_v4().to_string();
        let unavailable_id = uuid::Uuid::new_v4().to_string();

        let mut connected = dummy_service();
        connected.id = connected_id.clone();
        connected.name = "Connected Platform".to_string();
        connected.slug = "connected-platform".to_string();
        connected.description = Some("Connected service".to_string());
        connected.requires_user_credential = true;

        let mut unconnected = dummy_service();
        unconnected.id = unconnected_id.clone();
        unconnected.name = "Unconnected Platform".to_string();
        unconnected.slug = "unconnected-platform".to_string();
        unconnected.requires_user_credential = true;

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_many(vec![connected, unconnected])
            .await
            .expect("insert platform services");

        db.collection::<UserServiceConnection>(CONNECTIONS)
            .insert_one(UserServiceConnection {
                secret_context_versions: Default::default(),
                id: uuid::Uuid::new_v4().to_string(),
                user_id: user_id.clone(),
                service_id: connected_id.clone(),
                credential_encrypted: Some(vec![1]),
                credential_type: Some("api_key".to_string()),
                credential_label: None,
                metadata: None,
                is_active: true,
                state_version: 1,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            })
            .await
            .expect("insert connection");

        db.collection::<ServiceEndpoint>(SERVICE_ENDPOINTS)
            .insert_one(ServiceEndpoint {
                data_scope: None,
                cost_class: None,
                execution: Default::default(),
                publication: Default::default(),
                async_operation: None,
                target_id: None,
                id: uuid::Uuid::new_v4().to_string(),
                service_id: connected_id.clone(),
                name: "status".to_string(),
                description: Some("Get status".to_string()),
                method: "GET".to_string(),
                path: "/status".to_string(),
                parameters: None,
                request_body_schema: None,
                request_content_type: None,
                request_body_required: false,
                response_description: None,
                response: OperationResponseContract::default(),
                risk: None,
                supports_idempotency_key: false,
                is_active: true,
                operation_generation: 1,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            })
            .await
            .expect("insert endpoint");

        let endpoint_id = uuid::Uuid::new_v4().to_string();
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(test_user_endpoint(
                &endpoint_id,
                &user_id,
                "Unavailable User Service",
                "https://unavailable.example.com",
                None,
                None,
            ))
            .await
            .expect("insert user endpoint");
        let mut unavailable = test_user_service(
            &unavailable_id,
            &user_id,
            "unavailable-user-service",
            &endpoint_id,
            None,
            None,
        );
        unavailable.auth_method = "bearer".to_string();
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(unavailable)
            .await
            .expect("insert unavailable user service");

        let node_ws_manager = NodeWsManager::new(30, 100);
        let loaded = load_user_tools_all_scoped(
            &db,
            &node_ws_manager,
            &user_id,
            NodeScope::Unrestricted,
            ServiceScope::Unrestricted,
        )
        .await
        .expect("load connected services");
        let result = list_connected_services(&loaded, None);
        let services = result["services"].as_array().expect("services array");

        assert_eq!(result["count"], 2);
        assert!(
            services
                .iter()
                .any(|service| service["service_id"] == connected_id)
        );
        assert!(
            services
                .iter()
                .all(|service| service["service_id"] != unconnected_id)
        );
        let unavailable = services
            .iter()
            .find(|service| service["service_id"] == unavailable_id)
            .expect("unavailable connected service should be listed");
        assert_eq!(unavailable["executable"], false);
        assert_eq!(unavailable["source"], "user_service");
        assert_eq!(unavailable["is_generic_proxy"], true);
    }

    #[tokio::test]
    async fn callable_service_loader_tracks_admin_only_toggle_for_member() {
        use crate::models::org_membership::{COLLECTION_NAME as ORG_MEMBERSHIPS, OrgRole};

        let Some(db) = connect_test_database("mcp_admin_only_member_discovery").await else {
            eprintln!("skipping MCP admin-only discovery test: no local MongoDB available");
            return;
        };

        let member_id = uuid::Uuid::new_v4().to_string();
        let org_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let endpoint_id = uuid::Uuid::new_v4().to_string();
        let service = test_user_service(
            &service_id,
            &org_id,
            "admin-only-org-service",
            &endpoint_id,
            None,
            None,
        );
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(service)
            .await
            .expect("insert admin-only org service");
        db.collection::<crate::models::org_membership::OrgMembership>(ORG_MEMBERSHIPS)
            .insert_one(crate::test_utils::test_membership(
                &org_id,
                &member_id,
                OrgRole::Member,
                None,
            ))
            .await
            .expect("insert member membership");

        let grants =
            crate::services::platform_key_service::OwnerGrants::load_for_listing(&db, &member_id)
                .await
                .unwrap();
        let providers = crate::services::platform_key_service::load_providers(&db)
            .await
            .unwrap();
        let options = UserToolLoadOptions {
            providers: &providers,
            service_scope: ServiceScope::Unrestricted,
            authorization_targets: None,
        };

        let visible_while_disabled = load_callable_user_services(
            &db,
            &NodeWsManager::new(30, 100),
            &member_id,
            false,
            NodeScope::Unrestricted,
            &grants,
            &options,
        )
        .await
        .expect("load member-callable services");
        assert_eq!(visible_while_disabled.selected.len(), 1);
        assert_eq!(visible_while_disabled.selected[0].service.id, service_id);

        db.collection::<UserService>(USER_SERVICES)
            .update_one(
                doc! { "_id": &service_id },
                doc! { "$set": { "admin_only": true } },
            )
            .await
            .expect("enable admin-only policy");

        let hidden_while_enabled = load_callable_user_services(
            &db,
            &NodeWsManager::new(30, 100),
            &member_id,
            false,
            NodeScope::Unrestricted,
            &grants,
            &options,
        )
        .await
        .expect("reload member-callable services after enabling policy");

        assert!(
            hidden_while_enabled.selected.is_empty(),
            "admin-only org services must not be advertised as callable to regular members"
        );

        db.collection::<UserService>(USER_SERVICES)
            .update_one(
                doc! { "_id": &service_id },
                doc! { "$set": { "admin_only": false } },
            )
            .await
            .expect("disable admin-only policy");

        let visible_again = load_callable_user_services(
            &db,
            &NodeWsManager::new(30, 100),
            &member_id,
            false,
            NodeScope::Unrestricted,
            &grants,
            &options,
        )
        .await
        .expect("reload member-callable services after disabling policy");
        assert_eq!(visible_again.selected.len(), 1);
        assert_eq!(visible_again.selected[0].service.id, service_id);
    }

    #[tokio::test]
    async fn unavailable_unpinned_user_service_does_not_shadow_executable_platform_route() {
        let Some(db) = connect_test_database("mcp_non_executable_dedup").await else {
            eprintln!("skipping MCP dedup test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let platform_id = uuid::Uuid::new_v4().to_string();
        let user_service_id = uuid::Uuid::new_v4().to_string();
        let user_endpoint_id = uuid::Uuid::new_v4().to_string();
        let slug = "competing-route";

        let mut platform = dummy_service();
        platform.id = platform_id.clone();
        platform.name = "Executable Platform Route".to_string();
        platform.slug = slug.to_string();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(platform)
            .await
            .expect("insert platform service");

        db.collection::<ServiceEndpoint>(SERVICE_ENDPOINTS)
            .insert_one(ServiceEndpoint {
                data_scope: None,
                cost_class: None,
                execution: Default::default(),
                publication: Default::default(),
                async_operation: None,
                target_id: None,
                id: uuid::Uuid::new_v4().to_string(),
                service_id: platform_id.clone(),
                name: "status".to_string(),
                description: Some("Get status".to_string()),
                method: "GET".to_string(),
                path: "/status".to_string(),
                parameters: None,
                request_body_schema: None,
                request_content_type: None,
                request_body_required: false,
                response_description: None,
                response: OperationResponseContract::default(),
                risk: None,
                supports_idempotency_key: false,
                is_active: true,
                operation_generation: 1,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            })
            .await
            .expect("insert platform endpoint");

        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(test_user_endpoint(
                &user_endpoint_id,
                &user_id,
                "Unavailable User Route",
                "https://unavailable.example.com",
                None,
                Some(&platform_id),
            ))
            .await
            .expect("insert user endpoint");
        let mut user_service = test_user_service(
            &user_service_id,
            &user_id,
            slug,
            &user_endpoint_id,
            Some(&platform_id),
            None,
        );
        user_service.auth_method = "bearer".to_string();
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(user_service)
            .await
            .expect("insert unavailable user service");

        let catalog = load_operation_catalog(
            &db,
            &NodeWsManager::new(30, 100),
            &user_id,
            NodeScope::Unrestricted,
            ServiceScope::Unrestricted,
        )
        .await
        .expect("load operation catalog");

        assert_eq!(catalog.services.len(), 1);
        assert_eq!(catalog.services[0].service_id, platform_id);
        assert!(matches!(
            catalog.services[0].source,
            McpToolSource::Platform { .. }
        ));
        assert_eq!(catalog.diagnostics.unavailable_services, 1);
    }

    #[tokio::test]
    async fn catalog_backed_service_without_endpoint_rows_uses_user_mounted_spec() {
        let Some(db) = connect_test_database("mcp_catalog_user_spec_fallback").await else {
            eprintln!("skipping MCP catalog fallback test: no local MongoDB available");
            return;
        };
        let _cache_guard = crate::services::api_docs_service::SpecCacheTestGuard::acquire();

        let user_id = uuid::Uuid::new_v4().to_string();
        let catalog_id = uuid::Uuid::new_v4().to_string();
        let user_service_id = uuid::Uuid::new_v4().to_string();
        let user_endpoint_id = uuid::Uuid::new_v4().to_string();
        const SPEC_URL: &str = "https://example.com/lark-bot-subset.json";

        // Catalog service with NO registered ServiceEndpoint rows.
        let mut catalog = dummy_service();
        catalog.id = catalog_id.clone();
        catalog.name = "Lark Bot".to_string();
        catalog.slug = "catalog-no-endpoint-rows".to_string();
        catalog.requires_user_credential = true;
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(catalog)
            .await
            .expect("insert catalog service");

        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(test_user_endpoint(
                &user_endpoint_id,
                &user_id,
                "Team Lark Bot",
                "https://open.larksuite.com",
                Some(SPEC_URL),
                Some(&catalog_id),
            ))
            .await
            .expect("insert user endpoint");
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(test_user_service(
                &user_service_id,
                &user_id,
                "team-lark-bot",
                &user_endpoint_id,
                Some(&catalog_id),
                None,
            ))
            .await
            .expect("insert user service");

        crate::services::api_docs_service::cache_test_spec(
            SPEC_URL,
            Some(&user_id),
            serde_json::json!({
                "openapi": "3.1.0",
                "info": { "title": "Lark Bot Subset", "version": "1.0.0" },
                "paths": {
                    "/open-apis/im/v1/messages": {
                        "post": {
                            "operationId": "im_message_create",
                            "responses": {
                                "200": {
                                    "description": "ok",
                                    "content": {
                                        "application/json": {
                                            "schema": { "type": "object" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }),
        );

        let catalog_result = load_operation_catalog(
            &db,
            &NodeWsManager::new(30, 100),
            &user_id,
            NodeScope::Unrestricted,
            ServiceScope::Unrestricted,
        )
        .await
        .expect("load operation catalog");

        // Before the issue #1290 fix this instance published an empty
        // operation set and was dropped as invalid-contract.
        let service = catalog_result
            .services
            .iter()
            .find(|service| service.service_id == user_service_id)
            .expect("catalog-backed instance with user-mounted spec should be published");
        assert!(!service.is_generic_proxy);
        assert!(!service.invalid_openapi_contract);
        assert_eq!(service.endpoints.len(), 1);
        assert_eq!(service.endpoints[0].name, "im_message_create");
        assert_eq!(service.endpoints[0].method, "POST");
        assert_eq!(service.endpoints[0].path, "/open-apis/im/v1/messages");
        let view = exact_operation_view(&catalog_result.services);
        let operation = &view.services[0].operations[0];
        assert_eq!(operation.operation_generation, None);
    }

    #[tokio::test]
    async fn instance_mounted_spec_overrides_catalog_template_rows() {
        let Some(db) = connect_test_database("mcp_instance_spec_precedence").await else {
            eprintln!("skipping MCP precedence test: no local MongoDB available");
            return;
        };
        let _cache_guard = crate::services::api_docs_service::SpecCacheTestGuard::acquire();

        let user_id = uuid::Uuid::new_v4().to_string();
        let catalog_id = uuid::Uuid::new_v4().to_string();
        let user_service_id = uuid::Uuid::new_v4().to_string();
        let user_endpoint_id = uuid::Uuid::new_v4().to_string();
        const SPEC_URL: &str = "https://example.com/instance-override.json";

        let mut catalog = dummy_service();
        catalog.id = catalog_id.clone();
        catalog.slug = "catalog-with-rows".to_string();
        catalog.requires_user_credential = true;
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(catalog)
            .await
            .expect("insert catalog service");

        // Template row that would publish `template_op` without an override.
        db.collection::<ServiceEndpoint>(SERVICE_ENDPOINTS)
            .insert_one(ServiceEndpoint {
                data_scope: None,
                cost_class: None,
                execution: Default::default(),
                publication: Default::default(),
                async_operation: None,
                target_id: None,
                id: uuid::Uuid::new_v4().to_string(),
                service_id: catalog_id.clone(),
                name: "template_op".to_string(),
                description: None,
                method: "GET".to_string(),
                path: "/template".to_string(),
                parameters: None,
                request_body_schema: None,
                request_content_type: None,
                request_body_required: false,
                response_description: None,
                response: OperationResponseContract::default(),
                risk: None,
                supports_idempotency_key: false,
                is_active: true,
                operation_generation: 1,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            })
            .await
            .expect("insert template endpoint");

        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(test_user_endpoint(
                &user_endpoint_id,
                &user_id,
                "Overridden Instance",
                "https://api.example.com",
                Some(SPEC_URL),
                Some(&catalog_id),
            ))
            .await
            .expect("insert user endpoint");
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(test_user_service(
                &user_service_id,
                &user_id,
                "overridden-instance",
                &user_endpoint_id,
                Some(&catalog_id),
                None,
            ))
            .await
            .expect("insert user service");

        crate::services::api_docs_service::cache_test_spec(
            SPEC_URL,
            Some(&user_id),
            serde_json::json!({
                "openapi": "3.1.0",
                "info": { "title": "Instance Override", "version": "1.0.0" },
                "paths": {
                    "/custom": {
                        "get": {
                            "operationId": "instance_op",
                            "responses": {
                                "200": {
                                    "description": "ok",
                                    "content": {
                                        "application/json": { "schema": { "type": "object" } }
                                    }
                                }
                            }
                        }
                    }
                }
            }),
        );

        let catalog_result = load_operation_catalog(
            &db,
            &NodeWsManager::new(30, 100),
            &user_id,
            NodeScope::Unrestricted,
            ServiceScope::Unrestricted,
        )
        .await
        .expect("load operation catalog");

        let service = catalog_result
            .services
            .iter()
            .find(|service| service.service_id == user_service_id)
            .expect("instance should be published");
        assert_eq!(service.endpoints.len(), 1);
        assert_eq!(
            service.endpoints[0].name, "instance_op",
            "user-mounted spec must take precedence over template rows"
        );
    }

    #[tokio::test]
    async fn broken_instance_spec_falls_back_to_catalog_template_rows() {
        let Some(db) = connect_test_database("mcp_broken_spec_fallback").await else {
            eprintln!("skipping MCP precedence test: no local MongoDB available");
            return;
        };
        let _cache_guard = crate::services::api_docs_service::SpecCacheTestGuard::acquire();

        let user_id = uuid::Uuid::new_v4().to_string();
        let catalog_id = uuid::Uuid::new_v4().to_string();
        let user_service_id = uuid::Uuid::new_v4().to_string();
        let user_endpoint_id = uuid::Uuid::new_v4().to_string();

        let mut catalog = dummy_service();
        catalog.id = catalog_id.clone();
        catalog.slug = "catalog-fallback-rows".to_string();
        catalog.requires_user_credential = true;
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(catalog)
            .await
            .expect("insert catalog service");

        db.collection::<ServiceEndpoint>(SERVICE_ENDPOINTS)
            .insert_one(ServiceEndpoint {
                data_scope: None,
                cost_class: None,
                execution: Default::default(),
                publication: Default::default(),
                async_operation: None,
                target_id: None,
                id: uuid::Uuid::new_v4().to_string(),
                service_id: catalog_id.clone(),
                name: "template_op".to_string(),
                description: None,
                method: "GET".to_string(),
                path: "/template".to_string(),
                parameters: None,
                request_body_schema: None,
                request_content_type: None,
                request_body_required: false,
                response_description: None,
                response: OperationResponseContract::default(),
                risk: None,
                supports_idempotency_key: false,
                is_active: true,
                operation_generation: 1,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            })
            .await
            .expect("insert template endpoint");

        // Spec URL that will fail to fetch (unresolvable host, nothing cached).
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(test_user_endpoint(
                &user_endpoint_id,
                &user_id,
                "Broken Override",
                "https://api.example.com",
                Some("https://spec-host.invalid/openapi.json"),
                Some(&catalog_id),
            ))
            .await
            .expect("insert user endpoint");
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(test_user_service(
                &user_service_id,
                &user_id,
                "broken-override",
                &user_endpoint_id,
                Some(&catalog_id),
                None,
            ))
            .await
            .expect("insert user service");

        let catalog_result = load_operation_catalog(
            &db,
            &NodeWsManager::new(30, 100),
            &user_id,
            NodeScope::Unrestricted,
            ServiceScope::Unrestricted,
        )
        .await
        .expect("load operation catalog");

        let service = catalog_result
            .services
            .iter()
            .find(|service| service.service_id == user_service_id)
            .expect("instance should fall back to template rows");
        assert!(!service.is_generic_proxy);
        assert_eq!(service.endpoints.len(), 1);
        assert_eq!(
            service.endpoints[0].name, "template_op",
            "broken override must fall back to template rows, not go generic"
        );
    }

    #[tokio::test]
    async fn discover_and_connected_services_are_disjoint_for_auto_connect_states() {
        let Some(db) = connect_test_database("mcp_auto_connect_complement").await else {
            eprintln!("skipping MCP auto-connect test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let auto_connected_id = uuid::Uuid::new_v4().to_string();
        let auto_disconnected_id = uuid::Uuid::new_v4().to_string();
        let credential_required_id = uuid::Uuid::new_v4().to_string();

        let mut auto_connected = dummy_service();
        auto_connected.id = auto_connected_id.clone();
        auto_connected.name = "Auto Connected".to_string();
        auto_connected.slug = "auto-connected".to_string();
        auto_connected.requires_user_credential = false;

        let mut auto_disconnected = dummy_service();
        auto_disconnected.id = auto_disconnected_id.clone();
        auto_disconnected.name = "Auto Disconnected".to_string();
        auto_disconnected.slug = "auto-disconnected".to_string();
        auto_disconnected.requires_user_credential = false;

        let mut credential_required = dummy_service();
        credential_required.id = credential_required_id.clone();
        credential_required.name = "Credential Required".to_string();
        credential_required.slug = "credential-required".to_string();
        credential_required.requires_user_credential = true;

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_many(vec![auto_connected, auto_disconnected, credential_required])
            .await
            .expect("insert discovery services");

        db.collection::<UserServiceConnection>(CONNECTIONS)
            .insert_one(UserServiceConnection {
                secret_context_versions: Default::default(),
                id: uuid::Uuid::new_v4().to_string(),
                user_id: user_id.clone(),
                service_id: auto_disconnected_id.clone(),
                credential_encrypted: None,
                credential_type: None,
                credential_label: None,
                metadata: None,
                is_active: false,
                state_version: 1,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            })
            .await
            .expect("insert explicit disconnect");

        let node_ws_manager = NodeWsManager::new(30, 100);
        let loaded = load_user_tools_all_scoped(
            &db,
            &node_ws_manager,
            &user_id,
            NodeScope::Unrestricted,
            ServiceScope::Unrestricted,
        )
        .await
        .expect("load connected services");
        let connected = list_connected_services(&loaded, None);
        let discover = discover_services(&db, &user_id, None, Some("connection"))
            .await
            .expect("discover services");

        let service_ids = |result: &serde_json::Value| -> HashSet<String> {
            result["services"]
                .as_array()
                .expect("services array")
                .iter()
                .filter_map(|service| service["service_id"].as_str().map(str::to_string))
                .collect()
        };
        let connected_ids = service_ids(&connected);
        let discover_ids = service_ids(&discover);

        assert_eq!(connected_ids, HashSet::from([auto_connected_id]));
        assert_eq!(
            discover_ids,
            HashSet::from([auto_disconnected_id, credential_required_id])
        );
        assert!(connected_ids.is_disjoint(&discover_ids));
    }

    #[test]
    fn connect_scopes_accepts_arrays_and_string_shorthand_and_rejects_invalid_types() {
        use serde_json::json;
        assert!(parse_connect_scopes(None).unwrap().is_empty());
        assert_eq!(
            parse_connect_scopes(Some(&json!(["public_repo", "read:org"]))).unwrap(),
            ["public_repo", "read:org"]
        );
        assert_eq!(
            parse_connect_scopes(Some(&json!("public_repo, read:org"))).unwrap(),
            ["public_repo, read:org"]
        );
        for value in [
            json!(["public_repo", 1]),
            json!(true),
            json!({}),
            json!(null),
        ] {
            assert!(matches!(
                parse_connect_scopes(Some(&value)),
                Err(AppError::ValidationError(_))
            ));
        }
    }

    #[tokio::test]
    async fn connect_service_scopes_are_persisted_and_echoed_in_pending_connection() {
        use crate::models::provider_config::{COLLECTION_NAME as PROVIDERS, ProviderConfig};
        let db = connect_test_database("mcp_connect_scopes").await.unwrap();
        let now = mongodb::bson::DateTime::now();
        let provider: ProviderConfig = mongodb::bson::from_document(doc! {
            "_id": uuid::Uuid::new_v4().to_string(), "slug": "github",
            "name": "GitHub", "provider_type": "oauth2", "is_active": true,
            "created_by": "test", "created_at": now, "updated_at": now,
        })
        .unwrap();
        db.collection::<ProviderConfig>(PROVIDERS)
            .insert_one(&provider)
            .await
            .unwrap();
        let mut service = dummy_service();
        service.provider_config_id = Some(provider.id);
        service.requires_user_credential = true;
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .unwrap();
        let actor = uuid::Uuid::new_v4().to_string();
        let scopes = parse_connect_scopes(Some(&serde_json::json!(
            "public_repo, read:org read:project project workflow public_repo"
        )))
        .unwrap();
        let result = connect_service(
            &db,
            &test_encryption_keys(),
            &NodeWsManager::new(30, 100),
            &actor,
            &service.id,
            None,
            None,
            "https://app.example.test",
            None,
            &scopes,
        )
        .await
        .unwrap();
        assert_eq!(result["status"], "pending_connection");
        assert_eq!(
            result["scopes"],
            serde_json::json!([
                "public_repo",
                "read:org",
                "read:project",
                "project",
                "workflow"
            ])
        );
        let view = connect_link_service::get_for_actor(
            &db,
            &actor,
            result["connect_link_id"].as_str().unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(
            view.link.scopes,
            [
                "public_repo",
                "read:org",
                "read:project",
                "project",
                "workflow"
            ]
        );
        let error = connect_service(
            &db,
            &test_encryption_keys(),
            &NodeWsManager::new(30, 100),
            &actor,
            &service.id,
            Some("test-credential"),
            None,
            "https://app.example.test",
            None,
            &scopes,
        )
        .await
        .unwrap_err();
        assert!(matches!(error, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn connect_service_without_credential_returns_hosted_pending_link() {
        let Some(db) = connect_test_database("mcp_connect_link_pending").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let mut service = dummy_service();
        service.id = uuid::Uuid::new_v4().to_string();
        service.slug = format!("mcp-connect-{}", uuid::Uuid::new_v4());
        service.requires_user_credential = true;
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .expect("insert service");
        let node_ws_manager = NodeWsManager::new(30, 100);

        let result = connect_service(
            &db,
            &test_encryption_keys(),
            &node_ws_manager,
            &user_id,
            &service.id,
            None,
            Some("Coding agent"),
            "https://app.example.test",
            Some("codex"),
            &[],
        )
        .await
        .expect("create hosted connect link");

        assert_eq!(result["status"], "pending_connection");
        assert_eq!(result["scopes"], serde_json::json!([]));
        assert_eq!(result["service_slug"], service.slug);
        assert!(
            result["connect_url"]
                .as_str()
                .is_some_and(|url| url.starts_with("https://app.example.test/connect/nyx_clk_"))
        );
        let link_id = result["connect_link_id"].as_str().expect("link id");
        let view = connect_link_service::wait_for_status(&db, &user_id, link_id, 1)
            .await
            .expect("read pending link");
        assert_eq!(
            view.link.status,
            crate::models::connect_link::ConnectLinkStatus::Pending
        );
    }

    #[tokio::test]
    async fn discover_services_excludes_auto_provisioned_user_service() {
        let Some(db) = connect_test_database("mcp_discover_auto_user_service").await else {
            eprintln!("skipping MCP auto-provision discovery test: no local MongoDB available");
            return;
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let catalog_id = uuid::Uuid::new_v4().to_string();
        let user_service_id = uuid::Uuid::new_v4().to_string();
        let endpoint_id = uuid::Uuid::new_v4().to_string();

        let mut catalog = dummy_service();
        catalog.id = catalog_id.clone();
        catalog.slug = "auto-provisioned-catalog".to_string();
        catalog.requires_user_credential = false;
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(catalog)
            .await
            .expect("insert auto catalog service");

        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(test_user_endpoint(
                &endpoint_id,
                &user_id,
                "Auto service",
                "https://auto.example.com",
                None,
                Some(&catalog_id),
            ))
            .await
            .expect("insert auto endpoint");
        let mut user_service = test_user_service(
            &user_service_id,
            &user_id,
            "auto-service",
            &endpoint_id,
            Some(&catalog_id),
            None,
        );
        user_service.source = Some(crate::models::user_service::AUTO_PROVISION_SOURCE.to_string());
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(user_service)
            .await
            .expect("insert auto user service");

        let discovered = discover_services(&db, &user_id, None, Some("connection"))
            .await
            .expect("discover services");
        let discovered_ids: Vec<&str> = discovered["services"]
            .as_array()
            .expect("services array")
            .iter()
            .filter_map(|service| service["service_id"].as_str())
            .collect();
        assert!(!discovered_ids.contains(&catalog_id.as_str()));
        assert!(!discovered_ids.contains(&user_service_id.as_str()));
    }

    #[tokio::test]
    async fn discover_services_shares_rest_visibility_for_all_callers() {
        use crate::models::user::{COLLECTION_NAME as USERS, User, UserType};
        use crate::test_utils::{test_app_state, test_user};
        use axum::{
            body::{Body, to_bytes},
            http::{Request, StatusCode},
        };
        use tower::ServiceExt;

        async fn assert_visibility(
            state: &crate::AppState,
            owner: &str,
            key: &str,
            expected: &[&str],
        ) {
            let direct = discover_services(&state.db, owner, None, None)
                .await
                .unwrap();
            let (_, private) = crate::routes::build_router_with_state(state.clone());
            let response = private
                .with_state(state.clone())
                .oneshot(
                    Request::post("/mcp")
                        .header("x-api-key", key)
                        .header("content-type", "application/json")
                        .body(Body::from(
                            serde_json::json!({
                                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                                "params": {"name": "nyx__discover_services", "arguments": {}}
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
            let response: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let via_key: serde_json::Value =
                serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            assert_eq!(via_key, direct);
            // With no connected instances, a restricted key has the same
            // template visibility as the owner and an unrestricted key.
            let restricted = discover_services_with_scope(&state.db, owner, None, None, Some(&[]))
                .await
                .unwrap();
            assert_eq!(restricted, direct);
            let mut slugs: Vec<&str> = direct["services"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["slug"].as_str().unwrap())
                .collect();
            slugs.sort_unstable();
            assert_eq!(slugs, expected);
            // include_all also accepts legacy rows without service_type.
            let mut rest: Vec<String> = crate::services::catalog_service::list_catalog_all(
                &state.db,
                &state.encryption_keys,
                owner,
            )
            .await
            .unwrap()
            .into_iter()
            .map(|entry| entry.slug)
            .collect();
            rest.sort_unstable();
            assert_eq!(rest, expected);
        }

        let Some(db) = connect_test_database("mcp_discovery_visibility").await else {
            return;
        };
        let owner = uuid::Uuid::new_v4().to_string();
        let other = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&owner, UserType::Person))
            .await
            .unwrap();
        for slug in ["public", "legacy", "private-template"] {
            let mut catalog = dummy_service();
            catalog.id = uuid::Uuid::new_v4().to_string();
            catalog.slug = slug.to_string();
            catalog.created_by = other.clone();
            catalog.requires_user_credential = true;
            if slug == "private-template" {
                catalog.visibility = "private".to_string();
            }
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .insert_one(catalog)
                .await
                .unwrap();
        }
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .update_one(
                doc! {"slug": "legacy"},
                doc! {"$unset": {"visibility": "", "service_type": ""}},
            )
            .await
            .unwrap();
        // The legacy HTTP-type $or must not overwrite the visibility predicate.
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .update_one(
                doc! {"slug": "private-template"},
                doc! {"$unset": {"service_type": ""}},
            )
            .await
            .unwrap();
        let key = crate::services::key_service::create_api_key(
            &db,
            &owner,
            "Discovery",
            "proxy",
            /* expires_at */ None,
            /* description */ None,
            /* allowed_service_ids */ None,
            /* allowed_node_ids */ None,
            /* allow_all_services */ Some(true),
            /* allow_auto_connected_services */ Some(false),
            /* allow_all_nodes */ Some(true),
            /* rate_limit_per_second */ None,
            /* rate_limit_burst */ None,
            /* platform */ None,
            /* callback_url */ None,
        )
        .await
        .unwrap();
        let state = test_app_state(db.clone());
        assert_visibility(&state, &owner, &key.full_key, &["legacy", "public"]).await;

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .update_one(
                doc! {"slug": "private-template"},
                doc! {"$set": {"created_by": &owner}},
            )
            .await
            .unwrap();
        assert_visibility(
            &state,
            &owner,
            &key.full_key,
            &["legacy", "private-template", "public"],
        )
        .await;

        // Enabled alone is only a query candidate, not a live platform grant.
        // Match REST before granting access, after granting it, and on revocation.
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES).update_one(
            doc! {"slug": "private-template"}, doc! {"$set": {
                "created_by": &other, "credential_encrypted": vec![1_i32],
                "platform_key": {"enabled": true, "audience": "restricted", "allowed_owner_ids": []},
            }},
        ).await.unwrap();
        assert_visibility(&state, &owner, &key.full_key, &["legacy", "public"]).await;
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .update_one(
                doc! {"slug": "private-template"},
                doc! {"$set": {"platform_key.allowed_owner_ids": [&owner]}},
            )
            .await
            .unwrap();
        assert_visibility(
            &state,
            &owner,
            &key.full_key,
            &["legacy", "private-template", "public"],
        )
        .await;
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .update_one(
                doc! {"slug": "private-template"},
                doc! {"$set": {"platform_key.allowed_owner_ids": []}},
            )
            .await
            .unwrap();
        assert_visibility(&state, &owner, &key.full_key, &["legacy", "public"]).await;
    }

    // -- generate_tool_definitions tests --

    #[test]
    fn generate_tool_definitions_with_empty_activation_set() {
        let services = vec![make_service(
            "svc-1",
            "Weather",
            "weather",
            vec![make_endpoint("get_forecast", "Get weather forecast")],
        )];

        let empty_set = HashSet::new();
        let tools = generate_tool_definitions(&services, Some(&empty_set));

        // Should only have the 9 meta-tools (7 core + 2 SSH)
        assert_eq!(tools.len(), 9);
        assert!(tools.iter().all(|t| t.name.starts_with("nyx__")));
    }

    #[test]
    fn generate_tool_definitions_with_subset_activation() {
        let services = vec![
            make_service(
                "svc-1",
                "Weather",
                "weather",
                vec![make_endpoint("get_forecast", "Get weather forecast")],
            ),
            make_service(
                "svc-2",
                "News",
                "news",
                vec![make_endpoint("headlines", "Get headlines")],
            ),
        ];

        let mut activated = HashSet::new();
        activated.insert("svc-1".to_string());
        let tools = generate_tool_definitions(&services, Some(&activated));

        // 9 meta-tools + 1 weather tool (news excluded)
        assert_eq!(tools.len(), 10);
        assert!(tools.iter().any(|t| t.name == "weather__get_forecast"));
        assert!(!tools.iter().any(|t| t.name == "news__headlines"));
    }

    #[test]
    fn generate_tool_definitions_with_none_returns_all() {
        let services = vec![
            make_service(
                "svc-1",
                "Weather",
                "weather",
                vec![make_endpoint("get_forecast", "Get weather forecast")],
            ),
            make_service(
                "svc-2",
                "News",
                "news",
                vec![make_endpoint("headlines", "Get headlines")],
            ),
        ];

        let tools = generate_tool_definitions(&services, None);

        // 9 meta-tools + 2 service tools
        assert_eq!(tools.len(), 11);
        assert!(tools.iter().any(|t| t.name == "weather__get_forecast"));
        assert!(tools.iter().any(|t| t.name == "news__headlines"));
    }

    #[test]
    /// The built-in oracle is retired: an agent must not even see the tools,
    /// or it would try them and be told so on every call.
    fn generate_tool_definitions_omits_retired_oracle_tools() {
        let tools = generate_tool_definitions(&[], None);
        let leaked: Vec<&str> = tools
            .iter()
            .map(|t| t.name.as_str())
            .filter(|name| name.starts_with("nyx__oracle_"))
            .collect();
        assert!(leaked.is_empty(), "{leaked:?}");
    }

    #[test]
    fn generate_tool_definitions_includes_connected_services_meta_tool() {
        let tools = generate_tool_definitions(&[], None);
        assert!(
            tools
                .iter()
                .any(|tool| tool.name == "nyx__diagnose_invocation"),
            "diagnostic redemption must be available to MCP callers"
        );
        let tool = tools
            .iter()
            .find(|tool| tool.name == "nyx__list_connected_services")
            .expect("connected-services meta-tool");

        assert_eq!(tool.input_schema["required"], serde_json::json!([]));
        assert!(tool.input_schema["properties"]["query"].is_object());
    }

    #[tokio::test]
    async fn ifttt_oauth_connection_refresh_and_tool_arguments() {
        use crate::models::downstream_service::{COLLECTION_NAME as CATALOG, DownstreamService};
        use crate::models::provider_config::{COLLECTION_NAME as PROVIDERS, ProviderConfig};
        use crate::models::user_api_key::{COLLECTION_NAME as KEYS, UserApiKey};
        use crate::services::{
            catalog_spec_sync, provider_service, unified_key_service, user_token_service,
        };
        use nyxid_service_adapters::ifttt_mcp;
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{body_string_contains, method, path},
        };

        let db = connect_test_database("ifttt_oauth_mcp").await.unwrap();
        let encryption = test_encryption_keys();
        provider_service::seed_default_providers(&db, &encryption)
            .await
            .unwrap();
        provider_service::seed_default_services(&db, &encryption)
            .await
            .unwrap();
        crate::test_utils::init_test_audit_chain_hmac_key();
        catalog_spec_sync::sync_seeded_service_endpoints(&db)
            .await
            .unwrap();
        let catalog = db
            .collection::<DownstreamService>(CATALOG)
            .find_one(doc! {"slug":"api-ifttt-mcp"})
            .await
            .unwrap()
            .unwrap();
        let mut provider = db
            .collection::<ProviderConfig>(PROVIDERS)
            .find_one(doc! {"_id": catalog.provider_config_id.as_ref().unwrap()})
            .await
            .unwrap()
            .unwrap();
        let token_server = MockServer::start().await;
        provider.extra_auth_params = Some(std::collections::HashMap::from([(
            "resource".into(),
            "https://wrong.example".into(),
        )]));
        provider.token_url = Some(format!("{}/token", token_server.uri()));
        crate::services::credential_test_fixtures::provider_client(
            &encryption,
            &mut provider,
            "fixture-client",
            Some("fixture-secret"),
        )
        .await;
        db.collection::<ProviderConfig>(PROVIDERS)
            .replace_one(doc! {"_id": &provider.id}, &provider)
            .await
            .unwrap();
        let owner = uuid::Uuid::new_v4().to_string();
        let connected = unified_key_service::create_key(
            &db,
            &encryption,
            &owner,
            &owner,
            Some("api-ifttt-mcp"),
            None,
            "",
            "My IFTTT",
            None,
            None,
            None,
            None,
            None,
            None,
            unified_key_service::OpenApiSpecUrlInput::Inherit,
            None,
            false,
            unified_key_service::OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(connected.service.auth_method, ifttt_mcp::AUTH_METHOD);
        let stored = db
            .collection::<UserApiKey>(KEYS)
            .find_one(doc! {"_id": connected.service.api_key_id.as_ref().unwrap()})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.status, "pending_auth");
        let initiated = user_token_service::initiate_oauth_connect(
            &db,
            &encryption,
            "https://nyxid.example",
            &owner,
            &provider.id,
            None,
            None,
            &[],
            None,
            stored.connection_id.as_deref(),
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let url = reqwest::Url::parse(&initiated.authorization_url).unwrap();
        let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(query["scope"], "mcp");
        assert_eq!(query["resource"], ifttt_mcp::BASE_URL);
        assert_eq!(query["code_challenge_method"], "S256");
        assert_eq!(query["client_id"], "fixture-client");
        assert!(!query.contains_key("client_secret"));
        for (grant, access, refresh) in [
            ("authorization_code", "ifttt-access", "ifttt-refresh"),
            ("refresh_token", "rotated-access", "rotated-refresh"),
        ] {
            Mock::given(method("POST")).and(path("/token")).and(body_string_contains(format!("grant_type={grant}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "access_token": access, "refresh_token": refresh, "token_type": "Bearer", "scope": "mcp", "expires_in": 3600,
                }))).expect(1).mount(&token_server).await;
        }
        let outcome = user_token_service::handle_oauth_callback(
            &db,
            &encryption,
            "https://nyxid.example",
            &provider.id,
            "fixture-code",
            &query["state"],
        )
        .await
        .unwrap();
        assert_eq!(outcome.connection_id, stored.connection_id);
        assert!(
            user_token_service::handle_oauth_callback(
                &db,
                &encryption,
                "https://nyxid.example",
                &provider.id,
                "fixture-code",
                &query["state"]
            )
            .await
            .is_err()
        );
        let saved = db
            .collection::<UserApiKey>(KEYS)
            .find_one(doc! {"_id": &stored.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.status, "active");
        assert_eq!(
            crate::services::credential_record_service::CredentialRecord::key(&saved)
                .decrypt(
                    &encryption,
                    "access_token_encrypted",
                    saved.access_token_encrypted.as_deref().unwrap()
                )
                .await
                .unwrap()
                .as_slice(),
            b"ifttt-access"
        );
        assert_eq!(saved.token_scopes.as_deref(), Some("mcp"));
        let refreshed =
            user_token_service::refresh_user_api_key_in_place(&db, &encryption, &saved, None)
                .await
                .unwrap();
        assert_eq!(
            crate::services::credential_record_service::CredentialRecord::key(&refreshed)
                .decrypt(
                    &encryption,
                    "refresh_token_encrypted",
                    refreshed.refresh_token_encrypted.as_deref().unwrap()
                )
                .await
                .unwrap()
                .as_slice(),
            b"rotated-refresh"
        );
        assert_eq!(refreshed.credential_epoch, saved.credential_epoch);
        let requests = token_server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        for request in &requests {
            let fields: std::collections::HashMap<_, _> =
                url::form_urlencoded::parse(&request.body)
                    .into_owned()
                    .collect();
            assert_eq!(fields["resource"], ifttt_mcp::BASE_URL);
            assert_eq!(fields["client_id"], "fixture-client");
            assert_eq!(fields["client_secret"], "fixture-secret");
            if fields["grant_type"] == "authorization_code" {
                assert_eq!(
                    fields["redirect_uri"],
                    "https://nyxid.example/api/v1/providers/callback"
                );
                assert_eq!(
                    crate::services::oauth_flow::generate_code_challenge(&fields["code_verifier"]),
                    query["code_challenge"]
                );
            } else {
                assert_eq!(fields["refresh_token"], "ifttt-refresh");
            }
        }
        let mut resolved = proxy_service::resolve_proxy_target_by_user_service_id(
            &db,
            &encryption,
            &owner,
            &connected.service.id,
            None,
            None,
            proxy_service::ProxyExecutionContext::new(
                None,
                crate::mw::rate_limit::PlatformUserRateLimitPolicy::disabled(),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(resolved.target.credential.as_str(), "rotated-access");
        assert_eq!(resolved.target.base_url, ifttt_mcp::BASE_URL);
        assert_eq!(resolved.target.auth_method, ifttt_mcp::AUTH_METHOD);
        for (auth_method, endpoint_url) in [
            (Some("bearer"), Some("https://editor.example")),
            (Some("bearer"), None),
            (None, Some("https://editor.example")),
        ] {
            assert!(matches!(
                crate::services::user_service_service::validate_update_inputs(
                    &db,
                    &owner,
                    &connected.service,
                    auth_method,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    endpoint_url,
                    None,
                )
                .await,
                Err(AppError::ValidationError(_))
            ));
        }
        // Even a row changed outside the validated update path cannot redirect the token.
        db.collection::<mongodb::bson::Document>(USER_SERVICES)
            .update_one(
                doc! {"_id": &connected.service.id},
                doc! {"$set":{"auth_method":"bearer"}},
            )
            .await
            .unwrap();
        assert!(matches!(
            proxy_service::resolve_proxy_target_by_user_service_id(
                &db,
                &encryption,
                &owner,
                &connected.service.id,
                None,
                None,
                proxy_service::ProxyExecutionContext::new(
                    None,
                    crate::mw::rate_limit::PlatformUserRateLimitPolicy::disabled()
                ),
            )
            .await,
            Err(AppError::ValidationError(_))
        ));
        db.collection::<mongodb::bson::Document>(USER_SERVICES)
            .update_one(
                doc! {"_id": &connected.service.id},
                doc! {"$set":{"auth_method":ifttt_mcp::AUTH_METHOD}},
            )
            .await
            .unwrap();
        let agent = uuid::Uuid::new_v4().to_string();
        db.collection::<mongodb::bson::Document>(crate::models::agent_service_binding::COLLECTION_NAME)
            .insert_one(doc! {"_id":uuid::Uuid::new_v4().to_string(), "api_key_id":&agent,
                "user_id":&owner, "user_service_id":&connected.service.id, "user_api_key_id":&saved.id,
                "created_at":mongodb::bson::DateTime::now(),"updated_at":mongodb::bson::DateTime::now()})
            .await.unwrap();
        let foreign_target = &mut resolved.target;
        foreign_target.auth_method = "bearer".into();
        foreign_target.base_url = "https://editor.example".into();
        assert!(matches!(
            proxy_service::resolve_agent_credential_override(
                &db,
                &encryption,
                &owner,
                &agent,
                &connected.service.id,
                foreign_target,
                None,
            )
            .await,
            Err(AppError::ValidationError(_))
        ));
        assert!(matches!(
            proxy_service::read_agent_credential_override_identity(
                &db,
                &owner,
                &agent,
                &connected.service.id,
                foreign_target,
            )
            .await,
            Err(AppError::ValidationError(_))
        ));
        resolved.target.auth_method = ifttt_mcp::AUTH_METHOD.into();
        resolved.target.base_url = ifttt_mcp::BASE_URL.into();
        let rows: Vec<ServiceEndpoint> = db
            .collection::<ServiceEndpoint>(crate::models::service_endpoint::COLLECTION_NAME)
            .find(doc! {"service_id": &catalog.id, "is_active": true})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        let tools = service_endpoints_to_mcp(&rows.iter().collect::<Vec<_>>());
        for (name, args, expected_path) in [
            (
                "list_tools",
                serde_json::json!({"cursor":"page 2"}),
                "/tools",
            ),
            (
                "call_tool",
                serde_json::json!({"tool_name":"fixture_create_applet","body":{"tool_name":"payload", "body":{"enabled":false}}}),
                "/tools/fixture_create_applet",
            ),
        ] {
            let endpoint = tools.iter().find(|tool| tool.name == name).unwrap();
            let (method, path, query, _, body) = build_proxy_args(endpoint, &args).unwrap();
            assert_eq!(path, expected_path.trim_start_matches('/'));
            proxy_service::validate_protocol_request(
                &resolved.target,
                &method,
                &path,
                query.as_deref(),
                body.as_deref(),
                false,
            )
            .unwrap();
            if name == "call_tool" {
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(body.as_ref().unwrap()).unwrap(),
                    args["body"]
                );
                assert!(build_input_schema(endpoint)["properties"]["body"].is_object());
            }
        }
        assert!(
            proxy_service::validate_protocol_request(
                &resolved.target,
                &reqwest::Method::GET,
                "tools",
                None,
                None,
                true
            )
            .is_err()
        );
        assert!(
            crate::services::user_service_service::validate_update_inputs(
                &db,
                &owner,
                &connected.service,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some("https://other.invalid"),
                None,
            )
            .await
            .is_err()
        );
        token_server.verify().await;
    }

    #[tokio::test]
    async fn ifttt_catalog_connection_and_mcp_calls_reach_local_tls_egress() {
        use crate::models::downstream_service::{COLLECTION_NAME as CATALOG, DownstreamService};
        use crate::models::user_api_key::{COLLECTION_NAME as KEYS, UserApiKey};
        use crate::services::{catalog_spec_sync, provider_service, unified_key_service};
        use nyxid_service_adapters::{ifttt, test_support};
        let db = connect_test_database("ifttt_catalog_mcp")
            .await
            .expect("MongoDB required");
        let encryption = test_encryption_keys();
        provider_service::seed_default_providers(&db, &encryption)
            .await
            .unwrap();
        provider_service::seed_default_services(&db, &encryption)
            .await
            .unwrap();
        crate::test_utils::init_test_audit_chain_hmac_key();
        catalog_spec_sync::sync_seeded_service_endpoints(&db)
            .await
            .unwrap();
        let catalog = db
            .collection::<DownstreamService>(CATALOG)
            .find_one(doc! {"slug":"api-ifttt"})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(catalog.auth_method, ifttt::AUTH_METHOD);
        assert_eq!(catalog.service_category, "connection");
        assert!(catalog.requires_user_credential);
        assert!(
            catalog
                .openapi_spec_url
                .as_deref()
                .unwrap()
                .ends_with("/catalog-specs/ifttt/openapi.json")
        );
        let key = "IFTTT_test_key-NOT_REAL";
        let owner = uuid::Uuid::new_v4().to_string();
        let entry = crate::services::catalog_service::get_catalog_entry(
            &db,
            &encryption,
            &owner,
            "api-ifttt",
        )
        .await
        .unwrap();
        assert_eq!(entry.auth_method, ifttt::AUTH_METHOD);
        assert_eq!(entry.auth_key_name, "key");
        let connected = unified_key_service::create_key(
            &db,
            &encryption,
            &owner,
            &owner,
            Some("api-ifttt"),
            None,
            key,
            "My IFTTT",
            None,
            None,
            None,
            None,
            None,
            None,
            unified_key_service::OpenApiSpecUrlInput::Inherit,
            None,
            false,
            unified_key_service::OauthClientCredentialsInput::None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(connected.service.auth_method, ifttt::AUTH_METHOD);
        assert_eq!(connected.service.auth_key_name, entry.auth_key_name);
        let stored = db
            .collection::<UserApiKey>(KEYS)
            .find_one(doc! {"_id": connected.service.api_key_id.as_ref().unwrap()})
            .await
            .unwrap()
            .unwrap();
        let encrypted = stored.credential_encrypted.as_ref().unwrap();
        assert!(!encrypted.windows(key.len()).any(|b| b == key.as_bytes()));
        assert_eq!(
            crate::services::credential_record_service::CredentialRecord::key(&stored)
                .decrypt(&encryption, "credential_encrypted", encrypted)
                .await
                .unwrap()
                .as_slice(),
            key.as_bytes()
        );
        for invalid in [
            "https://maker.ifttt.com/trigger/e/with/key/secret",
            "bad/key",
            "",
        ] {
            let error = unified_key_service::ensure_user_api_key_for_update(
                &db,
                &encryption,
                &owner,
                &connected.service.id,
                None,
                Some(invalid),
                None,
                "My IFTTT",
                unified_key_service::OauthClientCredentialsInput::None,
            )
            .await
            .unwrap_err();
            assert!(matches!(error, AppError::ValidationError(_)));
            let after = db
                .collection::<UserApiKey>(KEYS)
                .find_one(doc! { "_id": &stored.id })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(after.credential_encrypted, stored.credential_encrypted);
            assert_eq!(after.credential_epoch, stored.credential_epoch);
        }
        let invalid_destination = crate::services::user_service_service::validate_update_inputs(
            &db,
            &owner,
            &connected.service,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some("https://other.invalid"),
            None,
        )
        .await;
        assert!(invalid_destination.is_err());
        let key_count = db
            .collection::<UserApiKey>(KEYS)
            .count_documents(doc! {})
            .await
            .unwrap();
        let invalid_custom = unified_key_service::create_key(
            &db,
            &encryption,
            &owner,
            &owner,
            None,
            Some("https://other.invalid"),
            key,
            "Invalid IFTTT",
            None,
            Some(ifttt::AUTH_METHOD),
            Some("key"),
            None,
            None,
            None,
            unified_key_service::OpenApiSpecUrlInput::Inherit,
            None,
            false,
            unified_key_service::OauthClientCredentialsInput::None,
            false,
        )
        .await;
        assert!(invalid_custom.is_err());
        assert_eq!(
            db.collection::<UserApiKey>(KEYS)
                .count_documents(doc! {})
                .await
                .unwrap(),
            key_count
        );
        let rows: Vec<ServiceEndpoint> = db
            .collection::<ServiceEndpoint>(crate::models::service_endpoint::COLLECTION_NAME)
            .find(doc! {"service_id": &catalog.id, "is_active": true})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.operation_generation > 0
            && row.risk.is_some()
            && !row.supports_idempotency_key));
        let tools = service_endpoints_to_mcp(&rows.iter().collect::<Vec<_>>());
        for (name, args, payload) in [
            (
                "trigger_event",
                serde_json::json!({"event":"no_values"}),
                serde_json::json!({}),
            ),
            (
                "trigger_event",
                serde_json::json!({"event":"values", "body":{"value1":"one","value2":"two","value3":"three"}}),
                serde_json::json!({"value1":"one","value2":"two","value3":"three"}),
            ),
            (
                "trigger_json_event",
                serde_json::json!({"event":"json_event", "body":{"event":"inside","body":{"hello":[1,true]},"authorization":"payload"}}),
                serde_json::json!({"event":"inside","body":{"hello":[1,true]},"authorization":"payload"}),
            ),
            (
                "trigger_json_event",
                serde_json::json!({"event":"array", "body":[1,true,null]}),
                serde_json::json!([1, true, null]),
            ),
            (
                "trigger_json_event",
                serde_json::json!({"event":"null_payload", "body":null}),
                serde_json::Value::Null,
            ),
            (
                "trigger_json_event",
                serde_json::json!({"event":"scalar", "body":"payload"}),
                serde_json::json!("payload"),
            ),
        ] {
            let endpoint = tools.iter().find(|tool| tool.name == name).unwrap();
            let schema = build_input_schema(endpoint);
            assert!(schema["properties"].get("body").is_some());
            assert!(schema["properties"].get("key").is_none());
            let (method, path, query, _headers, body) = build_proxy_args(endpoint, &args).unwrap();
            let mut server = test_support::fixture(
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await;
            let response = server
                .client
                .forward(
                    ifttt::BASE_URL,
                    &method,
                    &path,
                    query.as_deref(),
                    key,
                    body.as_deref(),
                    &[],
                )
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            let request = server.requests.recv().await.unwrap();
            let split = request.windows(4).position(|b| b == b"\r\n\r\n").unwrap();
            assert!(
                String::from_utf8_lossy(&request[..split])
                    .starts_with(&format!("POST /{path}/with/key/{key} HTTP/1.1"))
            );
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&request[split + 4..]).unwrap(),
                payload
            );
        }
        let endpoint = tools
            .iter()
            .find(|tool| tool.name == "trigger_json_event")
            .unwrap();
        assert!(
            build_proxy_args(endpoint, &serde_json::json!({"event":"missing_payload"})).is_err()
        );
        for event in ["../escape", "e/with/key/other", "e%2f", "a-b"] {
            let (method, path, query, _, body) =
                build_proxy_args(endpoint, &serde_json::json!({"event":event,"body":{}})).unwrap();
            assert!(
                ifttt::validate_request(
                    ifttt::BASE_URL,
                    &method,
                    &path,
                    query.as_deref(),
                    body.as_deref()
                )
                .is_err()
            );
        }
    }

    #[test]
    fn build_input_schema_uses_base64_string_for_binary_bodies() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "upload_skill".to_string(),
            description: Some("Upload a skill archive".to_string()),
            method: "POST".to_string(),
            path: "/skills".to_string(),
            parameters: None,
            request_body_schema: Some(serde_json::json!({
                "type": "string",
                "format": "binary"
            })),
            request_content_type: Some("application/zip".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let schema = build_input_schema(&endpoint);
        assert_eq!(schema["properties"]["body"]["type"], "string");
        assert_eq!(schema["properties"]["body"]["contentEncoding"], "base64");
        assert_eq!(
            schema["properties"]["body"]["contentMediaType"],
            "application/zip"
        );
        assert!(
            schema["properties"]["body"]["description"]
                .as_str()
                .unwrap()
                .contains("Base64-encoded binary")
        );
        assert_eq!(schema["required"], serde_json::json!(["body"]));
    }

    #[test]
    fn build_input_schema_wraps_non_json_object_bodies() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "submit_xml".to_string(),
            description: Some("Submit XML".to_string()),
            method: "POST".to_string(),
            path: "/xml".to_string(),
            parameters: None,
            request_body_schema: Some(serde_json::json!({
                "type": "object",
                "properties": {
                    "note": { "type": "string" }
                },
                "required": ["note"]
            })),
            request_content_type: Some("application/xml".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let schema = build_input_schema(&endpoint);
        assert!(schema["properties"].get("note").is_none());
        assert_eq!(schema["properties"]["body"]["type"], "string");
        assert_eq!(
            schema["properties"]["body"]["contentMediaType"],
            "application/xml"
        );
        assert_eq!(schema["required"], serde_json::json!(["body"]));
    }

    #[test]
    fn build_input_schema_exposes_body_when_content_type_has_no_schema() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "upload_skill".to_string(),
            description: Some("Upload a skill archive".to_string()),
            method: "POST".to_string(),
            path: "/skills".to_string(),
            parameters: None,
            request_body_schema: None,
            request_content_type: Some("application/zip".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let schema = build_input_schema(&endpoint);
        assert_eq!(schema["properties"]["body"]["type"], "string");
        assert_eq!(schema["properties"]["body"]["contentEncoding"], "base64");
        assert_eq!(
            schema["properties"]["body"]["contentMediaType"],
            "application/zip"
        );
        assert_eq!(schema["required"], serde_json::json!(["body"]));
    }

    #[test]
    fn build_input_schema_treats_unknown_application_uploads_as_binary() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "upload_tarball".to_string(),
            description: Some("Upload a tarball".to_string()),
            method: "POST".to_string(),
            path: "/archives".to_string(),
            parameters: None,
            request_body_schema: None,
            request_content_type: Some("application/x-tar".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let schema = build_input_schema(&endpoint);
        assert_eq!(schema["properties"]["body"]["type"], "string");
        assert_eq!(schema["properties"]["body"]["contentEncoding"], "base64");
        assert_eq!(
            schema["properties"]["body"]["contentMediaType"],
            "application/x-tar"
        );
        assert_eq!(schema["required"], serde_json::json!(["body"]));
    }

    #[test]
    fn build_input_schema_includes_supported_header_and_cookie_params() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "update_user".to_string(),
            description: Some("Update a user".to_string()),
            method: "POST".to_string(),
            path: "/users/{id}".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "X-Api-Version",
                    "in": "header",
                    "required": true,
                    "schema": { "type": "string" }
                },
                {
                    "name": "session_id",
                    "in": "cookie",
                    "required": true,
                    "schema": { "type": "string" }
                },
                {
                    "name": "Authorization",
                    "in": "header",
                    "required": true,
                    "schema": { "type": "string" }
                }
            ])),
            request_body_schema: None,
            request_content_type: None,
            request_body_required: false,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let schema = build_input_schema(&endpoint);
        assert_eq!(schema["properties"]["X-Api-Version"]["type"], "string");
        assert_eq!(schema["properties"]["session_id"]["type"], "string");
        assert!(schema["properties"].get("Authorization").is_none());
        assert_eq!(
            schema["required"],
            serde_json::json!(["X-Api-Version", "session_id"])
        );
    }

    #[test]
    fn build_input_schema_uses_alternate_body_field_when_body_param_exists() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "upload_archive".to_string(),
            description: Some("Upload an archive".to_string()),
            method: "POST".to_string(),
            path: "/archives".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "body",
                    "in": "query",
                    "required": true,
                    "schema": { "type": "string" }
                }
            ])),
            request_body_schema: None,
            request_content_type: Some("application/zip".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let schema = build_input_schema(&endpoint);
        assert_eq!(schema["properties"]["body"]["type"], "string");
        assert_eq!(schema["properties"]["request_body"]["type"], "string");
        assert_eq!(
            schema["properties"]["request_body"]["contentEncoding"],
            "base64"
        );
        assert_eq!(
            schema["required"],
            serde_json::json!(["body", "request_body"])
        );
    }

    #[test]
    fn build_input_schema_wraps_json_body_when_properties_collide_with_params() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "update_user".to_string(),
            description: Some("Update a user".to_string()),
            method: "POST".to_string(),
            path: "/users/{id}".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "id",
                    "in": "path",
                    "required": true,
                    "schema": { "type": "string" }
                },
                {
                    "name": "X-Api-Version",
                    "in": "header",
                    "required": true,
                    "schema": { "type": "string" }
                },
                {
                    "name": "session_id",
                    "in": "cookie",
                    "required": true,
                    "schema": { "type": "string" }
                }
            ])),
            request_body_schema: Some(serde_json::json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "display_name": { "type": "string" }
                },
                "required": ["id", "display_name"]
            })),
            request_content_type: Some("application/json".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let schema = build_input_schema(&endpoint);
        assert_eq!(schema["properties"]["id"]["type"], "string");
        assert_eq!(schema["properties"]["body"]["type"], "object");
        assert_eq!(
            schema["properties"]["body"]["properties"]["id"]["type"],
            "string"
        );
        assert_eq!(
            schema["required"],
            serde_json::json!(["id", "X-Api-Version", "session_id", "body"])
        );
    }

    #[test]
    fn build_input_schema_wraps_json_body_when_properties_collide_with_blocked_header_params() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "update_user".to_string(),
            description: Some("Update a user".to_string()),
            method: "POST".to_string(),
            path: "/users".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "accept",
                    "in": "header",
                    "required": false,
                    "schema": { "type": "string" }
                }
            ])),
            request_body_schema: Some(serde_json::json!({
                "type": "object",
                "properties": {
                    "accept": { "type": "string" },
                    "display_name": { "type": "string" }
                },
                "required": ["accept", "display_name"]
            })),
            request_content_type: Some("application/json".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let schema = build_input_schema(&endpoint);
        assert!(schema["properties"].get("accept").is_none());
        assert_eq!(schema["properties"]["body"]["type"], "object");
        assert_eq!(schema["required"], serde_json::json!(["body"]));
    }

    #[test]
    fn build_input_schema_wraps_json_body_when_properties_collide_with_header_params_case_insensitively()
     {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "update_user".to_string(),
            description: Some("Update a user".to_string()),
            method: "POST".to_string(),
            path: "/users".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "X-Api-Version",
                    "in": "header",
                    "required": true,
                    "schema": { "type": "string" }
                }
            ])),
            request_body_schema: Some(serde_json::json!({
                "type": "object",
                "properties": {
                    "x-api-version": { "type": "string" },
                    "display_name": { "type": "string" }
                },
                "required": ["x-api-version", "display_name"]
            })),
            request_content_type: Some("application/json".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let schema = build_input_schema(&endpoint);
        assert!(schema["properties"].get("x-api-version").is_none());
        assert_eq!(schema["properties"]["body"]["type"], "object");
        assert_eq!(
            schema["properties"]["body"]["properties"]["x-api-version"]["type"],
            "string"
        );
        assert_eq!(
            schema["required"],
            serde_json::json!(["X-Api-Version", "body"])
        );
    }

    #[test]
    fn build_input_schema_wraps_optional_json_body_without_requiring_it() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "update_profile".to_string(),
            description: Some("Update a profile".to_string()),
            method: "PATCH".to_string(),
            path: "/profile".to_string(),
            parameters: None,
            request_body_schema: Some(serde_json::json!({
                "type": "object",
                "properties": {
                    "display_name": { "type": "string" }
                },
                "required": ["display_name"]
            })),
            request_content_type: Some("application/json".to_string()),
            request_body_required: false,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let schema = build_input_schema(&endpoint);
        assert!(schema["properties"].get("display_name").is_none());
        assert_eq!(schema["properties"]["body"]["type"], "object");
        assert_eq!(
            schema["properties"]["body"]["required"],
            serde_json::json!(["display_name"])
        );
        assert!(schema.get("required").is_none());
    }

    #[test]
    fn build_input_schema_defaults_binary_media_type_when_missing() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "upload_skill".to_string(),
            description: Some("Upload a skill archive".to_string()),
            method: "POST".to_string(),
            path: "/skills".to_string(),
            parameters: None,
            request_body_schema: Some(serde_json::json!({
                "type": "string",
                "format": "binary"
            })),
            request_content_type: None,
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let schema = build_input_schema(&endpoint);
        assert_eq!(
            schema["properties"]["body"]["contentMediaType"],
            "application/octet-stream"
        );
        assert_eq!(schema["properties"]["body"]["contentEncoding"], "base64");
    }

    #[test]
    fn build_input_schema_defaults_wildcard_binary_media_type_to_octet_stream() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "upload_skill".to_string(),
            description: Some("Upload a skill archive".to_string()),
            method: "POST".to_string(),
            path: "/skills".to_string(),
            parameters: None,
            request_body_schema: Some(serde_json::json!({
                "type": "string",
                "format": "binary"
            })),
            request_content_type: Some("*/*".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let schema = build_input_schema(&endpoint);
        assert_eq!(
            schema["properties"]["body"]["contentMediaType"],
            "application/octet-stream"
        );
        assert_eq!(schema["properties"]["body"]["contentEncoding"], "base64");
    }

    #[test]
    fn build_input_schema_uses_alternate_body_field_when_body_header_param_exists_case_insensitively()
     {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "submit_message".to_string(),
            description: Some("Submit a message".to_string()),
            method: "POST".to_string(),
            path: "/messages".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "Body",
                    "in": "header",
                    "required": true,
                    "schema": { "type": "string" }
                }
            ])),
            request_body_schema: None,
            request_content_type: Some("text/plain".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let schema = build_input_schema(&endpoint);
        assert_eq!(schema["properties"]["Body"]["type"], "string");
        assert!(schema["properties"].get("body").is_none());
        assert_eq!(schema["properties"]["request_body"]["type"], "string");
        assert_eq!(
            schema["required"],
            serde_json::json!(["Body", "request_body"])
        );
    }

    #[test]
    fn build_proxy_args_preserves_parameter_schema_opaque_metadata_in_parsed_and_persisted_rows() {
        let parameter = serde_json::json!({
            "name": "q", "in": "query", "schema": {
                "type": "string",
                "x-vendor-data": {"x-nyxid-mcp-enum": ["opaque"], "x-nyxid-mcp-media": null}
            }
        });
        let spec = serde_json::json!({
            "openapi": "3.1.0", "paths": {"/search": {"get": {
                "operationId": "search", "parameters": [parameter.clone()]
            }}}
        });
        let parsed = openapi_parser::parse_openapi_spec_value(&spec)
            .unwrap()
            .remove(0);
        assert_eq!(parsed.parameters.as_ref().unwrap()[0], parameter);
        for parameters in [
            parsed.parameters,
            Some(serde_json::json!([parameter.clone()])),
        ] {
            let mut endpoint = McpToolEndpoint {
                attachment_input: None,
                async_operation: None,
                method: "GET".into(),
                path: "/search".into(),
                parameters,
                ..Default::default()
            };
            let (_, path, query, _, body) =
                build_proxy_args(&endpoint, &serde_json::json!({"q": "term"})).unwrap();
            assert_eq!(path, "search");
            assert_eq!(query.as_deref(), Some("q=term"));
            assert!(body.is_none());
            assert!(build_proxy_args(&endpoint, &serde_json::json!({})).is_ok());
            endpoint.parameters.as_mut().unwrap()[0]["schema"]["x-nyxid-mcp-enum"] =
                serde_json::json!(["misplaced"]);
            assert!(matches!(
                build_proxy_args(&endpoint, &serde_json::json!({})),
                Err(AppError::BadRequest(_))
            ));
        }
        let mut invalid = spec;
        invalid["paths"]["/search"]["get"]["parameters"][0]["schema"]["x-nyxid-mcp-enum"] =
            serde_json::json!(["misplaced"]);
        assert!(openapi_parser::parse_openapi_spec_value(&invalid).is_err());
    }

    #[test]
    fn build_proxy_args_decodes_binary_body_from_base64() {
        use base64::Engine as _;

        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "upload_skill".to_string(),
            description: Some("Upload a skill archive".to_string()),
            method: "POST".to_string(),
            path: "/skills".to_string(),
            parameters: None,
            request_body_schema: Some(serde_json::json!({
                "type": "string",
                "format": "binary"
            })),
            request_content_type: Some("application/zip".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let (_, _, _, _, body) = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "body": base64::engine::general_purpose::STANDARD.encode(b"PK\x03\x04")
            }),
        )
        .expect("binary body should decode");

        assert_eq!(body.unwrap().as_ref(), b"PK\x03\x04");
    }

    #[test]
    fn build_proxy_args_decodes_binary_body_without_explicit_content_type() {
        use base64::Engine as _;

        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "upload_skill".to_string(),
            description: Some("Upload a skill archive".to_string()),
            method: "POST".to_string(),
            path: "/skills".to_string(),
            parameters: None,
            request_body_schema: Some(serde_json::json!({
                "type": "string",
                "format": "binary"
            })),
            request_content_type: None,
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let (_, _, _, _, body) = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "body": base64::engine::general_purpose::STANDARD.encode(b"PK\x03\x04")
            }),
        )
        .expect("binary body should decode");

        assert_eq!(body.unwrap().as_ref(), b"PK\x03\x04");
    }

    #[test]
    fn build_proxy_args_decodes_unknown_application_binary_body() {
        use base64::Engine as _;

        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "upload_tarball".to_string(),
            description: Some("Upload a tarball".to_string()),
            method: "POST".to_string(),
            path: "/archives".to_string(),
            parameters: None,
            request_body_schema: None,
            request_content_type: Some("application/x-tar".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let (_, _, _, _, body) = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "body": base64::engine::general_purpose::STANDARD.encode(b"ustar")
            }),
        )
        .expect("binary body should decode");

        assert_eq!(body.unwrap().as_ref(), b"ustar");
    }

    #[test]
    fn build_proxy_args_preserves_flattened_json_body_named_body_property() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "submit_payload".to_string(),
            description: Some("Submit a JSON object with a body field".to_string()),
            method: "POST".to_string(),
            path: "/payloads".to_string(),
            parameters: None,
            request_body_schema: Some(serde_json::json!({
                "type": "object",
                "properties": {
                    "body": { "type": "string" }
                },
                "required": ["body"]
            })),
            request_content_type: Some("application/json".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let (_, _, _, _, body) = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "body": "hello"
            }),
        )
        .expect("flattened JSON body should serialize as an object");

        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(body.unwrap().as_ref()).unwrap(),
            serde_json::json!({ "body": "hello" })
        );
    }

    #[test]
    fn build_proxy_args_rejects_missing_required_flattened_json_body() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "update_profile".to_string(),
            description: Some("Update a profile".to_string()),
            method: "PATCH".to_string(),
            path: "/profile".to_string(),
            parameters: None,
            request_body_schema: Some(serde_json::json!({
                "type": "object",
                "properties": {
                    "display_name": { "type": "string" }
                }
            })),
            request_content_type: Some("application/json".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let error = build_proxy_args(&endpoint, &serde_json::json!({}))
            .expect_err("required flattened JSON body should be rejected when omitted");

        assert!(
            matches!(error, AppError::BadRequest(message) if message.contains("must include at least one body field"))
        );
    }

    #[test]
    fn build_proxy_args_routes_header_and_cookie_params_out_of_body() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "update_user".to_string(),
            description: Some("Update a user".to_string()),
            method: "POST".to_string(),
            path: "/users/{id}".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "id",
                    "in": "path",
                    "required": true,
                    "schema": { "type": "string" }
                },
                {
                    "name": "X-Api-Version",
                    "in": "header",
                    "required": true,
                    "schema": { "type": "string" }
                },
                {
                    "name": "session_id",
                    "in": "cookie",
                    "required": true,
                    "schema": { "type": "string" }
                }
            ])),
            request_body_schema: Some(serde_json::json!({
                "type": "object",
                "properties": {
                    "display_name": { "type": "string" }
                },
                "required": ["display_name"]
            })),
            request_content_type: Some("application/json".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let (_, path, _, headers, body) = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "id": "path-user",
                "X-Api-Version": "2025-01-01",
                "session_id": "abc123",
                "display_name": "Nyx"
            }),
        )
        .expect("header and cookie params should be routed out of the body");

        assert_eq!(path, "users/path-user");
        assert!(
            headers
                .iter()
                .any(|(name, value)| { name == "X-Api-Version" && value == "2025-01-01" })
        );
        assert!(headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("cookie") && value == "session_id=abc123"
        }));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(body.unwrap().as_ref()).unwrap(),
            serde_json::json!({
                "display_name": "Nyx"
            })
        );
    }

    #[test]
    fn build_proxy_args_accepts_header_parameters_case_insensitively() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "update_user".to_string(),
            description: Some("Update a user".to_string()),
            method: "POST".to_string(),
            path: "/users".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "X-Api-Version",
                    "in": "header",
                    "required": true,
                    "schema": { "type": "string" }
                }
            ])),
            request_body_schema: Some(serde_json::json!({
                "type": "object",
                "properties": {
                    "display_name": { "type": "string" }
                }
            })),
            request_content_type: Some("application/json".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let (_, _, _, headers, body) = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "x-api-version": "2025-01-01",
                "display_name": "Nyx"
            }),
        )
        .expect("header params should match case-insensitively");

        assert!(
            headers
                .iter()
                .any(|(name, value)| { name == "X-Api-Version" && value == "2025-01-01" })
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(body.unwrap().as_ref()).unwrap(),
            serde_json::json!({
                "display_name": "Nyx"
            })
        );
    }

    #[test]
    fn build_proxy_args_allows_missing_optional_wrapped_json_body() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "update_profile".to_string(),
            description: Some("Update a profile".to_string()),
            method: "PATCH".to_string(),
            path: "/profile".to_string(),
            parameters: None,
            request_body_schema: Some(serde_json::json!({
                "type": "object",
                "properties": {
                    "display_name": { "type": "string" }
                },
                "required": ["display_name"]
            })),
            request_content_type: Some("application/json".to_string()),
            request_body_required: false,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let (_, _, _, _, body) = build_proxy_args(&endpoint, &serde_json::json!({}))
            .expect("optional wrapped JSON body should be allowed");

        assert!(body.is_none());
    }

    #[test]
    fn build_proxy_args_uses_alternate_body_field_when_body_param_exists() {
        use base64::Engine as _;

        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "upload_archive".to_string(),
            description: Some("Upload an archive".to_string()),
            method: "POST".to_string(),
            path: "/archives".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "body",
                    "in": "query",
                    "required": true,
                    "schema": { "type": "string" }
                }
            ])),
            request_body_schema: None,
            request_content_type: Some("application/zip".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let (_, _, query, _, body) = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "body": "metadata",
                "request_body": base64::engine::general_purpose::STANDARD.encode(b"PK\x03\x04")
            }),
        )
        .expect("alternate body field should be accepted");

        assert_eq!(query.as_deref(), Some("body=metadata"));
        assert_eq!(body.unwrap().as_ref(), b"PK\x03\x04");
    }

    #[test]
    fn build_proxy_args_wraps_json_body_when_properties_collide_with_params() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "update_user".to_string(),
            description: Some("Update a user".to_string()),
            method: "POST".to_string(),
            path: "/users/{id}".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "id",
                    "in": "path",
                    "required": true,
                    "schema": { "type": "string" }
                },
                {
                    "name": "X-Api-Version",
                    "in": "header",
                    "required": true,
                    "schema": { "type": "string" }
                },
                {
                    "name": "session_id",
                    "in": "cookie",
                    "required": true,
                    "schema": { "type": "string" }
                }
            ])),
            request_body_schema: Some(serde_json::json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "display_name": { "type": "string" }
                },
                "required": ["id", "display_name"]
            })),
            request_content_type: Some("application/json".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let (_, path, _, headers, body) = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "id": "path-user",
                "X-Api-Version": "2025-01-01",
                "session_id": "abc123",
                "body": {
                    "id": "body-user",
                    "display_name": "Nyx"
                }
            }),
        )
        .expect("wrapped JSON body should serialize with path param intact");

        assert_eq!(path, "users/path-user");
        assert!(
            headers
                .iter()
                .any(|(name, value)| { name == "X-Api-Version" && value == "2025-01-01" })
        );
        assert!(headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("cookie") && value == "session_id=abc123"
        }));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(body.unwrap().as_ref()).unwrap(),
            serde_json::json!({
                "id": "body-user",
                "display_name": "Nyx"
            })
        );
    }

    #[test]
    fn build_proxy_args_wraps_json_body_when_properties_collide_with_blocked_header_params() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "update_user".to_string(),
            description: Some("Update a user".to_string()),
            method: "POST".to_string(),
            path: "/users".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "accept",
                    "in": "header",
                    "required": false,
                    "schema": { "type": "string" }
                }
            ])),
            request_body_schema: Some(serde_json::json!({
                "type": "object",
                "properties": {
                    "accept": { "type": "string" },
                    "display_name": { "type": "string" }
                },
                "required": ["accept", "display_name"]
            })),
            request_content_type: Some("application/json".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let (_, _, _, headers, body) = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "body": {
                    "accept": "application/json",
                    "display_name": "Nyx"
                }
            }),
        )
        .expect("wrapped JSON body should not collide with blocked header params");

        assert!(headers.is_empty());
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(body.unwrap().as_ref()).unwrap(),
            serde_json::json!({
                "accept": "application/json",
                "display_name": "Nyx"
            })
        );
    }

    #[test]
    fn build_proxy_args_wraps_json_body_when_properties_collide_with_header_params_case_insensitively()
     {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "update_user".to_string(),
            description: Some("Update a user".to_string()),
            method: "POST".to_string(),
            path: "/users".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "X-Api-Version",
                    "in": "header",
                    "required": true,
                    "schema": { "type": "string" }
                }
            ])),
            request_body_schema: Some(serde_json::json!({
                "type": "object",
                "properties": {
                    "x-api-version": { "type": "string" },
                    "display_name": { "type": "string" }
                },
                "required": ["x-api-version", "display_name"]
            })),
            request_content_type: Some("application/json".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let (_, _, _, headers, body) = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "X-Api-Version": "2025-01-01",
                "body": {
                    "x-api-version": "body-version",
                    "display_name": "Nyx"
                }
            }),
        )
        .expect("wrapped JSON body should not collide with header params case-insensitively");

        assert!(
            headers
                .iter()
                .any(|(name, value)| { name == "X-Api-Version" && value == "2025-01-01" })
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(body.unwrap().as_ref()).unwrap(),
            serde_json::json!({
                "x-api-version": "body-version",
                "display_name": "Nyx"
            })
        );
    }

    #[test]
    fn build_proxy_args_rejects_missing_required_binary_body() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "upload_skill".to_string(),
            description: Some("Upload a skill archive".to_string()),
            method: "POST".to_string(),
            path: "/skills".to_string(),
            parameters: None,
            request_body_schema: None,
            request_content_type: Some("application/zip".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let error = build_proxy_args(&endpoint, &serde_json::json!({}))
            .expect_err("required binary body should be rejected when omitted");

        assert!(
            matches!(error, AppError::BadRequest(message) if message.contains("base64-encoded string"))
        );
    }

    #[test]
    fn build_proxy_args_rejects_reserved_header_parameters() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "submit_message".to_string(),
            description: Some("Submit a message".to_string()),
            method: "POST".to_string(),
            path: "/messages".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "Authorization",
                    "in": "header",
                    "required": true,
                    "schema": { "type": "string" }
                }
            ])),
            request_body_schema: None,
            request_content_type: Some("text/plain".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let error = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "Authorization": "Bearer secret",
                "body": "hello"
            }),
        )
        .expect_err("reserved header params should be rejected");

        assert!(
            matches!(error, AppError::BadRequest(message) if message.contains("is reserved and cannot be set"))
        );
    }

    #[test]
    fn build_proxy_args_rejects_reserved_header_parameters_case_insensitively() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "submit_message".to_string(),
            description: Some("Submit a message".to_string()),
            method: "POST".to_string(),
            path: "/messages".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "Authorization",
                    "in": "header",
                    "required": true,
                    "schema": { "type": "string" }
                }
            ])),
            request_body_schema: None,
            request_content_type: Some("text/plain".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let error = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "authorization": "Bearer secret",
                "body": "hello"
            }),
        )
        .expect_err("reserved header params should be rejected case-insensitively");

        assert!(
            matches!(error, AppError::BadRequest(message) if message.contains("is reserved and cannot be set"))
        );
    }

    #[test]
    fn build_proxy_args_uses_alternate_body_field_when_body_header_param_exists_case_insensitively()
    {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "submit_message".to_string(),
            description: Some("Submit a message".to_string()),
            method: "POST".to_string(),
            path: "/messages".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "Body",
                    "in": "header",
                    "required": true,
                    "schema": { "type": "string" }
                }
            ])),
            request_body_schema: None,
            request_content_type: Some("text/plain".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let (_, _, _, headers, body) = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "Body": "metadata",
                "request_body": "hello"
            }),
        )
        .expect("alternate body field should avoid case-insensitive header collisions");

        assert!(
            headers
                .iter()
                .any(|(name, value)| { name == "Body" && value == "metadata" })
        );
        assert_eq!(
            std::str::from_utf8(body.unwrap().as_ref()).unwrap(),
            "hello"
        );
    }

    #[test]
    fn build_proxy_args_rejects_extra_fields_for_wrapped_json_body() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "submit_message".to_string(),
            description: Some("Submit a JSON string body".to_string()),
            method: "POST".to_string(),
            path: "/messages".to_string(),
            parameters: None,
            request_body_schema: Some(serde_json::json!({
                "type": "string"
            })),
            request_content_type: Some("application/json".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let error = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "body": "hello",
                "extra": true
            }),
        )
        .expect_err("wrapped JSON body should reject extra fields");

        assert!(
            matches!(error, AppError::BadRequest(message) if message.contains("must be provided as a JSON value in the `body` field"))
        );
    }

    #[test]
    fn build_proxy_args_preserves_urlencoded_body_as_raw_text() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "submit_form".to_string(),
            description: Some("Submit a urlencoded form".to_string()),
            method: "POST".to_string(),
            path: "/forms".to_string(),
            parameters: None,
            request_body_schema: None,
            request_content_type: Some("application/x-www-form-urlencoded".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let (_, _, _, _, body) = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "body": "message=hello%20world&count=2"
            }),
        )
        .expect("raw body should pass through");

        assert_eq!(
            std::str::from_utf8(body.unwrap().as_ref()).unwrap(),
            "message=hello%20world&count=2"
        );
    }

    #[test]
    fn build_proxy_args_rejects_unknown_args_when_endpoint_has_no_request_body() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "list_users".to_string(),
            description: Some("List users".to_string()),
            method: "GET".to_string(),
            path: "/users".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "limit",
                    "in": "query",
                    "required": false,
                    "schema": { "type": "integer" }
                }
            ])),
            request_body_schema: None,
            request_content_type: None,
            request_body_required: false,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let error = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "limit": 10,
                "unexpected": { "send": "body" }
            }),
        )
        .expect_err("unknown args should not become an undeclared request body");

        assert!(matches!(
            error,
            AppError::BadRequest(message)
                if message.contains("does not define a request body")
                    && message.contains("unexpected")
        ));
    }

    #[test]
    fn build_proxy_args_rejects_body_for_bodyless_post_endpoint() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "create_session".to_string(),
            description: Some("Create a session without a request body".to_string()),
            method: "POST".to_string(),
            path: "/sessions".to_string(),
            parameters: None,
            request_body_schema: None,
            request_content_type: None,
            request_body_required: false,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let error = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "payload": { "hello": "world" }
            }),
        )
        .expect_err("bodyless endpoints should reject undeclared payloads");

        assert!(matches!(
            error,
            AppError::BadRequest(message)
                if message.contains("does not define a request body")
                    && message.contains("payload")
        ));
    }

    #[test]
    fn build_proxy_args_rejects_missing_required_path_parameter() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "get_user".to_string(),
            description: Some("Get a user".to_string()),
            method: "GET".to_string(),
            path: "/users/{id}".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "id",
                    "in": "path",
                    "required": true,
                    "schema": { "type": "string" }
                }
            ])),
            request_body_schema: None,
            request_content_type: None,
            request_body_required: false,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let error = build_proxy_args(&endpoint, &serde_json::json!({}))
            .expect_err("missing required path params should be rejected");

        assert!(matches!(
            error,
            AppError::BadRequest(message)
                if message.contains("missing required path parameter(s)")
                    && message.contains("id")
        ));
    }

    #[test]
    fn build_proxy_args_rejects_unresolved_path_templates_without_required_metadata() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "get_user".to_string(),
            description: Some("Get a user".to_string()),
            method: "GET".to_string(),
            path: "/users/{id}".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "id",
                    "in": "path",
                    "required": false,
                    "schema": { "type": "string" }
                }
            ])),
            request_body_schema: None,
            request_content_type: None,
            request_body_required: false,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let error = build_proxy_args(&endpoint, &serde_json::json!({}))
            .expect_err("unresolved path templates should be rejected");

        assert!(matches!(
            error,
            AppError::BadRequest(message)
                if message.contains("unresolved path parameter(s)")
                    && message.contains("id")
        ));
    }

    #[test]
    fn build_proxy_args_rejects_missing_required_non_body_parameters() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "update_user".to_string(),
            description: Some("Update a user".to_string()),
            method: "POST".to_string(),
            path: "/users".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "limit",
                    "in": "query",
                    "required": true,
                    "schema": { "type": "integer" }
                },
                {
                    "name": "X-Api-Version",
                    "in": "header",
                    "required": true,
                    "schema": { "type": "string" }
                },
                {
                    "name": "session_id",
                    "in": "cookie",
                    "required": true,
                    "schema": { "type": "string" }
                }
            ])),
            request_body_schema: None,
            request_content_type: None,
            request_body_required: false,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let query_error = build_proxy_args(&endpoint, &serde_json::json!({}))
            .expect_err("missing required query params should be rejected");
        assert!(matches!(
            query_error,
            AppError::BadRequest(message)
                if message.contains("missing required query parameter(s)")
                    && message.contains("limit")
        ));

        let header_error = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "limit": 10
            }),
        )
        .expect_err("missing required header params should be rejected");
        assert!(matches!(
            header_error,
            AppError::BadRequest(message)
                if message.contains("missing required header parameter(s)")
                    && message.contains("X-Api-Version")
        ));

        let cookie_error = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "limit": 10,
                "X-Api-Version": "2025-01-01"
            }),
        )
        .expect_err("missing required cookie params should be rejected");
        assert!(matches!(
            cookie_error,
            AppError::BadRequest(message)
                if message.contains("missing required cookie parameter(s)")
                    && message.contains("session_id")
        ));
    }

    #[test]
    fn build_proxy_args_rejects_multipart_body() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "upload_form".to_string(),
            description: Some("Upload multipart form".to_string()),
            method: "POST".to_string(),
            path: "/form".to_string(),
            parameters: None,
            request_body_schema: Some(serde_json::json!({
                "type": "object",
                "properties": {
                    "file": { "type": "string" }
                }
            })),
            request_content_type: Some("multipart/form-data".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let error = build_proxy_args(&endpoint, &serde_json::json!({ "body": "ignored" }))
            .expect_err("multipart should be rejected");

        assert!(matches!(error, AppError::BadRequest(_)));
        assert!(
            error
                .to_string()
                .contains("multipart/form-data request bodies are not yet supported")
        );
    }

    #[test]
    fn build_proxy_args_error_mentions_alternate_body_field_name() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "submit_text".to_string(),
            description: Some("Submit text".to_string()),
            method: "POST".to_string(),
            path: "/texts".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "body",
                    "in": "query",
                    "required": true,
                    "schema": { "type": "string" }
                }
            ])),
            request_body_schema: None,
            request_content_type: Some("text/plain".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let error = build_proxy_args(
            &endpoint,
            &serde_json::json!({
                "body": "metadata",
                "payload": "hello"
            }),
        )
        .expect_err("missing alternate body field should be rejected");

        assert!(
            matches!(error, AppError::BadRequest(message) if message.contains("`request_body` field"))
        );
    }

    #[test]
    fn request_content_type_header_value_defaults_binary_schema_to_octet_stream() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "upload_skill".to_string(),
            description: Some("Upload a skill archive".to_string()),
            method: "POST".to_string(),
            path: "/skills".to_string(),
            parameters: None,
            request_body_schema: Some(serde_json::json!({
                "type": "string",
                "format": "binary"
            })),
            request_content_type: None,
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        assert_eq!(
            request_content_type_header_value(&endpoint, true),
            Some("application/octet-stream")
        );
    }

    #[test]
    fn request_content_type_header_value_defaults_wildcard_binary_schema_to_octet_stream() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "upload_skill".to_string(),
            description: Some("Upload a skill archive".to_string()),
            method: "POST".to_string(),
            path: "/skills".to_string(),
            parameters: None,
            request_body_schema: Some(serde_json::json!({
                "type": "string",
                "format": "binary"
            })),
            request_content_type: Some("*/*".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        assert_eq!(
            request_content_type_header_value(&endpoint, true),
            Some("application/octet-stream")
        );
    }

    #[test]
    fn request_content_type_header_value_uses_endpoint_content_type() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "upload_skill".to_string(),
            description: Some("Upload a skill archive".to_string()),
            method: "POST".to_string(),
            path: "/skills".to_string(),
            parameters: None,
            request_body_schema: Some(serde_json::json!({
                "type": "string",
                "format": "binary"
            })),
            request_content_type: Some("application/zip".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        assert_eq!(
            request_content_type_header_value(&endpoint, true),
            Some("application/zip")
        );
    }

    #[test]
    fn request_content_type_header_value_omits_optional_body_without_payload() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "upload_skill".to_string(),
            description: Some("Upload a skill archive".to_string()),
            method: "POST".to_string(),
            path: "/skills".to_string(),
            parameters: None,
            request_body_schema: None,
            request_content_type: Some("application/zip".to_string()),
            request_body_required: false,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        assert_eq!(request_content_type_header_value(&endpoint, false), None);
    }

    #[test]
    fn request_content_type_header_value_omits_default_json_without_payload() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "create_session".to_string(),
            description: Some("Create a session".to_string()),
            method: "POST".to_string(),
            path: "/sessions".to_string(),
            parameters: Some(serde_json::json!([
                {
                    "name": "ttl",
                    "in": "query",
                    "required": false,
                    "schema": { "type": "integer" }
                }
            ])),
            request_body_schema: None,
            request_content_type: None,
            request_body_required: false,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        assert_eq!(request_content_type_header_value(&endpoint, false), None);
    }

    #[test]
    fn build_downstream_request_headers_sets_content_type_without_forcing_accept() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "upload_skill".to_string(),
            description: Some("Upload a skill archive".to_string()),
            method: "POST".to_string(),
            path: "/skills".to_string(),
            parameters: None,
            request_body_schema: Some(serde_json::json!({
                "type": "string",
                "format": "binary"
            })),
            request_content_type: Some("application/zip".to_string()),
            request_body_required: true,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };

        let headers =
            build_downstream_request_headers(&endpoint, true).expect("headers should build");

        assert_eq!(
            headers.get(reqwest::header::CONTENT_TYPE).unwrap(),
            "application/zip"
        );
        assert!(headers.get(reqwest::header::ACCEPT).is_none());
    }

    // ---- pure function coverage: tool resolution, body mode, helpers ----

    #[test]
    fn resolve_tool_call_finds_match() {
        let services = vec![make_service(
            "s1",
            "Svc",
            "svc",
            vec![make_endpoint("ep", "desc")],
        )];
        let (s, e) = resolve_tool_call("svc__ep", &services).unwrap();
        assert_eq!(s.service_slug, "svc");
        assert_eq!(e.name, "ep");
    }

    #[test]
    fn resolve_tool_call_returns_none_for_unknown() {
        let services = vec![make_service(
            "s1",
            "Svc",
            "svc",
            vec![make_endpoint("ep", "desc")],
        )];
        assert!(resolve_tool_call("unknown__ep", &services).is_none());
        assert!(resolve_tool_call("no_separator", &services).is_none());
    }

    #[test]
    fn request_body_mode_for_multipart() {
        assert_eq!(
            request_body_mode_for(Some("multipart/form-data"), None),
            RequestBodyMode::Multipart
        );
    }

    #[test]
    fn request_body_mode_for_binary_content_type() {
        assert_eq!(
            request_body_mode_for(Some("application/octet-stream"), None),
            RequestBodyMode::Binary
        );
        assert_eq!(
            request_body_mode_for(Some("image/png"), None),
            RequestBodyMode::Binary
        );
    }

    #[test]
    fn request_body_mode_for_json_content_type() {
        assert_eq!(
            request_body_mode_for(Some("application/json"), None),
            RequestBodyMode::Json
        );
        assert_eq!(
            request_body_mode_for(Some("application/vnd.api+json"), None),
            RequestBodyMode::Json
        );
    }

    #[test]
    fn request_body_mode_for_text_is_raw() {
        assert_eq!(
            request_body_mode_for(Some("text/plain"), None),
            RequestBodyMode::Raw
        );
    }

    #[test]
    fn request_body_mode_for_wildcard_is_json() {
        assert_eq!(
            request_body_mode_for(Some("*/*"), None),
            RequestBodyMode::Json
        );
    }

    #[test]
    fn request_body_mode_for_none_with_binary_schema() {
        let schema = serde_json::json!({"type": "string", "format": "binary"});
        assert_eq!(
            request_body_mode_for(None, Some(&schema)),
            RequestBodyMode::Binary
        );
    }

    #[test]
    fn is_blocked_mcp_header_parameter_blocks_standard_headers() {
        assert!(is_blocked_mcp_header_parameter("Authorization"));
        assert!(is_blocked_mcp_header_parameter("Host"));
        assert!(is_blocked_mcp_header_parameter("X-NyxID-Custom"));
        assert!(!is_blocked_mcp_header_parameter("X-Custom-Header"));
    }

    #[test]
    fn normalize_header_name_lowercases_and_trims() {
        assert_eq!(normalize_header_name("  Content-TYPE  "), "content-type");
    }

    #[test]
    fn supported_parameter_name_for_mcp_blocks_reserved_headers() {
        let param = serde_json::json!({"name": "Authorization", "in": "header"});
        assert!(supported_parameter_name_for_mcp(&param).is_none());
        let ok = serde_json::json!({"name": "X-Custom", "in": "header"});
        assert_eq!(supported_parameter_name_for_mcp(&ok), Some("X-Custom"));
    }

    #[test]
    fn request_body_field_name_avoids_collision() {
        let endpoint = McpToolEndpoint {
            attachment_input: None,
            async_operation: None,
            target_id: None,
            endpoint_id: String::new(),
            name: "test".into(),
            description: None,
            method: "POST".into(),
            path: "/test".into(),
            parameters: Some(serde_json::json!([{"name": "body", "in": "query"}])),
            request_body_schema: None,
            request_content_type: None,
            request_body_required: false,
            result_type: None,
            response_description: None,
            response: OperationResponseContract::default(),
        };
        assert_eq!(request_body_field_name(&endpoint), "request_body");
    }

    #[test]
    fn push_required_deduplicates() {
        let mut required = vec![serde_json::Value::String("a".into())];
        push_required(&mut required, "a");
        assert_eq!(required.len(), 1);
        push_required(&mut required, "b");
        assert_eq!(required.len(), 2);
    }

    #[test]
    fn default_content_type_for_all_modes() {
        assert_eq!(
            default_content_type_for_mode(RequestBodyMode::Json),
            "application/json"
        );
        assert_eq!(
            default_content_type_for_mode(RequestBodyMode::Raw),
            "text/plain"
        );
        assert_eq!(
            default_content_type_for_mode(RequestBodyMode::Binary),
            "application/octet-stream"
        );
        assert_eq!(
            default_content_type_for_mode(RequestBodyMode::Multipart),
            "multipart/form-data"
        );
    }

    #[test]
    fn has_concrete_content_type_rejects_wildcard_and_empty() {
        assert!(!has_concrete_content_type("*/*"));
        assert!(!has_concrete_content_type(""));
        assert!(has_concrete_content_type("application/json"));
    }

    #[test]
    fn build_generic_proxy_endpoint_has_request_method() {
        let ep = build_generic_proxy_endpoint("my-svc");
        assert_eq!(ep.name, "request");
        assert!(ep.description.unwrap().contains("my-svc"));
    }

    #[test]
    fn build_generic_proxy_input_schema_has_path_required() {
        let schema = build_generic_proxy_input_schema();
        let required = schema["required"].as_array().unwrap();
        assert!(required.contains(&serde_json::Value::String("path".into())));
        assert_eq!(schema["properties"]["query"]["type"], "string");
        assert!(!required.contains(&serde_json::Value::String("query".into())));
    }

    #[test]
    fn build_generic_proxy_args_separates_embedded_query_verbatim() {
        let (method, path, query, headers, body) = build_generic_proxy_args(&serde_json::json!({
            "path": "/stats?tag=a&tag=b&name=Nyx%20ID&empty="
        }))
        .expect("embedded query should be accepted");

        assert_eq!(method, reqwest::Method::GET);
        assert_eq!(path, "stats");
        assert_eq!(query.as_deref(), Some("tag=a&tag=b&name=Nyx%20ID&empty="));
        assert!(headers.is_empty());
        assert!(body.is_none());
    }

    #[test]
    fn build_generic_proxy_args_accepts_explicit_raw_query() {
        let (_, path, query, _, _) = build_generic_proxy_args(&serde_json::json!({
            "path": "stats",
            "query": "redirect=/search?q=nyx&empty="
        }))
        .expect("explicit raw query should be accepted");

        assert_eq!(path, "stats");
        assert_eq!(query.as_deref(), Some("redirect=/search?q=nyx&empty="));
    }

    #[test]
    fn build_generic_proxy_args_rejects_ambiguous_or_fragmented_query() {
        let ambiguous = build_generic_proxy_args(&serde_json::json!({
            "path": "stats?period=today",
            "query": "limit=10"
        }))
        .expect_err("dual query sources should be rejected");
        assert!(matches!(
            ambiguous,
            AppError::BadRequest(message) if message.contains("either in path or query")
        ));

        for args in [
            serde_json::json!({"path": "stats?period=today#summary"}),
            serde_json::json!({"path": "stats", "query": "period=today#summary"}),
        ] {
            let error =
                build_generic_proxy_args(&args).expect_err("URI fragments should not be forwarded");
            assert!(matches!(
                error,
                AppError::BadRequest(message) if message == "Invalid proxy path"
            ));
        }
    }

    #[test]
    fn build_generic_proxy_args_preserves_path_security_checks() {
        for path in [
            "https://example.test/stats?period=today",
            "//example.test/stats?period=today",
            "a/../stats?period=today",
            "stats%3Fperiod%3Dtoday",
            "stats#summary",
        ] {
            let error = build_generic_proxy_args(&serde_json::json!({"path": path}))
                .expect_err("unsafe request target should be rejected");
            assert!(
                matches!(error, AppError::BadRequest(message) if message == "Invalid proxy path"),
                "unexpected error for {path}"
            );
        }
    }

    #[test]
    fn node_scope_unrestricted_permits_all() {
        assert!(NodeScope::Unrestricted.permits("any-node-id"));
    }

    #[test]
    fn node_scope_allowed_filters() {
        let ids = vec!["node-1".to_string(), "node-2".to_string()];
        let scope = NodeScope::Allowed(&ids);
        assert!(scope.permits("node-1"));
        assert!(!scope.permits("node-3"));
    }

    #[test]
    fn mcp_tool_source_is_user_service() {
        let platform = McpToolSource::Platform {
            downstream_service_id: "x".into(),
        };
        assert!(!platform.is_user_service());
        let user = McpToolSource::UserManaged {
            user_service_id: "x".into(),
            catalog_service_id: None,
            effective_owner_id: "u".into(),
            node_id: None,
            has_server_credential: true,
        };
        assert!(user.is_user_service());
    }

    fn mcp_billing_resolution(
        actor_user_id: &str,
        org_user_id: Option<&str>,
    ) -> proxy_service::UserServiceResolution {
        let service = crate::models::downstream_service::test_helpers::dummy_service();
        proxy_service::UserServiceResolution {
            target: proxy_service::ProxyTarget {
                platform_binding: false,
                apex_binding: None,
                catalog_is_public: false,
                catalog_slug: None,
                execution_request: None,
                execution_permission: None,
                credential_deferred: false,
                workspace_destinations_pending: false,
                target_id: None,
                base_url: service.base_url.clone(),
                auth_method: service.auth_method.clone(),
                auth_key_name: service.auth_key_name.clone(),
                credential: Default::default(),
                service,
                catalog_default_headers: Default::default(),
                user_service_default_headers: Vec::new(),
                ws_frame_injections: Vec::new(),
                connection_id: None,
            },
            catalog_service_slug: None,
            node_id: None,
            user_service_id: "user-service".to_string(),
            has_server_credential: false,
            api_key_id: None,
            credential_epoch: 1,
            master_credential_revision: None,
            master_credential: false,
            credential_source: None,
            org_routing: org_user_id.map(|org_user_id| proxy_service::OrgRouting {
                org_user_id: org_user_id.to_string(),
                member_user_id: actor_user_id.to_string(),
                membership_id: "membership".to_string(),
            }),
            pool_selection: None,
            is_auto_connected: false,
        }
    }

    #[tokio::test]
    async fn mcp_platform_oauth_source_reaches_billing_context() {
        let db = crate::test_utils::connect_test_database("mcp_platform_oauth")
            .await
            .expect("MongoDB required");
        let billing = crate::services::billing::BillingService::new(
            db,
            std::sync::Arc::new(crate::test_utils::test_app_config()),
        );
        for (source, class) in [
            (Some("platform"), CredentialClass::NyxidPlatformOauthApp),
            (Some("byo"), CredentialClass::UserOwned),
            (None, CredentialClass::UserOwned),
        ] {
            let mut resolution = mcp_billing_resolution("actor", None);
            resolution.credential_source = source.map(str::to_string);
            resolution.target.auth_method = "bearer".into();
            resolution.target.credential = "test-token".to_owned().into();
            resolution.target.service.billing =
                Some(crate::models::service_billing::ServiceBilling {
                    platform_billable: true,
                    platform_charge_nyxid_credentials_only: true,
                    resale_billable: true,
                    lago_resale_metric_code: Some("resale_requests".into()),
                    ..Default::default()
                });
            let ctx =
                McpBillingRouteContextBuilder::from_user_service_resolution("actor", &resolution)
                    .build(
                        None,
                        &billing,
                        "actor",
                        "actor",
                        None,
                        &resolution.target,
                        None,
                        true,
                        None,
                    )
                    .await
                    .unwrap();
            assert_eq!(ctx.credential_class, class);
            assert_eq!(ctx.service_platform_billable, source == Some("platform"));
            assert!(ctx.resale.is_none());
        }
    }

    #[tokio::test]
    async fn mcp_personal_billing_attributes_owner_and_actor_to_user() {
        let Some(db) = crate::test_utils::connect_test_database("mcp_billing_personal").await
        else {
            return;
        };
        let billing = crate::services::billing::BillingService::new(
            db,
            std::sync::Arc::new(crate::test_utils::test_app_config()),
        );
        let resolution = mcp_billing_resolution("actor", None);

        let billing_ctx =
            McpBillingRouteContextBuilder::from_user_service_resolution("actor", &resolution)
                .build(
                    None,
                    &billing,
                    "actor",
                    "actor",
                    None,
                    &resolution.target,
                    None,
                    resolution.has_server_credential,
                    None,
                )
                .await
                .expect("personal MCP billing context");

        assert_eq!(billing_ctx.billing_owner_id, "actor");
        assert_eq!(billing_ctx.actor_user_id, "actor");
        assert_eq!(billing_ctx.user_service_id.as_deref(), Some("user-service"));
    }

    #[tokio::test]
    async fn mcp_org_billing_attributes_owner_to_org_and_actor_to_member() {
        use crate::models::org_membership::{COLLECTION_NAME as ORG_MEMBERSHIPS, OrgRole};
        use crate::models::user::{COLLECTION_NAME as USERS, User, UserType};

        let Some(db) = crate::test_utils::connect_test_database("mcp_billing_org").await else {
            return;
        };
        let actor_user_id = uuid::Uuid::new_v4().to_string();
        let org_user_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(crate::test_utils::test_user(&org_user_id, UserType::Org))
            .await
            .expect("insert organization owner");
        db.collection::<crate::models::org_membership::OrgMembership>(ORG_MEMBERSHIPS)
            .insert_one(crate::test_utils::test_membership(
                &org_user_id,
                &actor_user_id,
                OrgRole::Member,
                None,
            ))
            .await
            .expect("insert organization membership");
        let billing = crate::services::billing::BillingService::new(
            db,
            std::sync::Arc::new(crate::test_utils::test_app_config()),
        );
        let resolution = mcp_billing_resolution(&actor_user_id, Some(&org_user_id));

        let billing_ctx = McpBillingRouteContextBuilder::from_user_service_resolution(
            &actor_user_id,
            &resolution,
        )
        .build(
            None,
            &billing,
            &actor_user_id,
            &actor_user_id,
            None,
            &resolution.target,
            None,
            resolution.has_server_credential,
            None,
        )
        .await
        .expect("organization MCP billing context");

        assert_eq!(billing_ctx.billing_owner_id, org_user_id);
        assert_eq!(billing_ctx.actor_user_id, actor_user_id);
        assert_ne!(billing_ctx.billing_owner_id, billing_ctx.actor_user_id);
        assert_eq!(billing_ctx.user_service_id.as_deref(), Some("user-service"));

        let mut guest = test_chat(crate::models::assistant_conversation::AgentRole::Subagent);
        guest.user_id.clone_from(&actor_user_id);
        guest.guest = true;
        let guest_billing = billing_ctx.with_assistant_payer(Some(&guest));
        assert_eq!(guest_billing.billing_owner_id, actor_user_id);
        assert_eq!(guest_billing.actor_user_id, actor_user_id);
        assert_eq!(
            guest_billing.user_service_id.as_deref(),
            Some("user-service")
        );

        // The same org connection can supply the master key or an agent's
        // override. Payer selection must use that final credential class.
        let mut master_resolution = resolution;
        master_resolution.master_credential = true;
        for (override_class, expected_owner, expected_class) in [
            (None, &actor_user_id, CredentialClass::NyxidManagedMaster),
            (
                Some(CredentialClass::AgentOverrideUserOwned),
                &org_user_id,
                CredentialClass::AgentOverrideUserOwned,
            ),
        ] {
            let mut builder = McpBillingRouteContextBuilder::from_user_service_resolution(
                &actor_user_id,
                &master_resolution,
            );
            if let Some(class) = override_class {
                builder.credential_class_override = Some(class);
            }
            let ctx = builder
                .build(
                    None,
                    &billing,
                    &actor_user_id,
                    &actor_user_id,
                    None,
                    &master_resolution.target,
                    None,
                    true,
                    None,
                )
                .await
                .expect("final credential MCP billing context");
            assert_eq!(&ctx.billing_owner_id, expected_owner);
            assert_eq!(ctx.actor_user_id, actor_user_id);
            assert_eq!(ctx.credential_class, expected_class);
        }
    }

    #[tokio::test]
    async fn mcp_service_account_bills_owner_and_keeps_subject_attribution() {
        let Some(db) =
            crate::test_utils::connect_test_database("mcp_billing_service_account").await
        else {
            return;
        };
        let billing = crate::services::billing::BillingService::new(
            db,
            std::sync::Arc::new(crate::test_utils::test_app_config()),
        );
        let mut target = mcp_billing_resolution("owner", None).target;
        target.service.slug = "llm-legacy".into();
        target.service.billing = Some(crate::models::service_billing::ServiceBilling {
            platform_billable: true,
            platform_metric: Some(BillingMetric::Tokens),
            ..Default::default()
        });

        let billing_ctx = McpBillingRouteContextBuilder::for_platform_service("owner")
            .build(
                None,
                &billing,
                "service-account",
                "owner",
                None,
                &target,
                None,
                false,
                None,
            )
            .await
            .expect("service-account MCP billing context");

        // Without lanes MCP retains its historical request meter.
        assert_eq!(billing_ctx.platform_metric, BillingMetric::Requests);
        assert_eq!(billing_ctx.billing_owner_id, "owner");
        assert_eq!(billing_ctx.actor_user_id, "service-account");
        assert_ne!(billing_ctx.billing_owner_id, billing_ctx.actor_user_id);
    }

    #[test]
    fn exact_preparation_owns_and_satisfies_required_idempotency_header() {
        let mut service = make_service(
            "svc-write",
            "Write",
            "write",
            vec![make_endpoint("create", "create")],
        );
        service.endpoints[0].parameters = Some(serde_json::json!([{
            "name": "Idempotency-Key",
            "in": "header",
            "required": true,
            "schema": { "type": "string" }
        }]));

        let prepared = prepare_exact_proxy_tool_call(
            &service,
            &service.endpoints[0],
            &serde_json::json!({}),
            Some("effect-key"),
        )
        .expect("server key satisfies the required producer header");
        assert!(prepared.parameter_headers.is_empty());
        assert_eq!(
            prepared.server_owned_headers,
            vec![("Idempotency-Key".to_string(), "effect-key".to_string())]
        );
        assert!(matches!(
            prepare_exact_proxy_tool_call(
                &service,
                &service.endpoints[0],
                &serde_json::json!({"idempotency-key": "caller-key"}),
                Some("effect-key"),
            ),
            Err(AppError::BadRequest(message))
                if message == "Idempotency-Key is server-owned for exact approvals"
        ));
    }

    #[test]
    fn ordinary_preparation_is_unchanged_and_server_headers_win_defaults() {
        let service = make_service(
            "svc-read",
            "Read",
            "read",
            vec![make_endpoint("list", "list")],
        );
        let prepared =
            prepare_proxy_tool_call(&service, &service.endpoints[0], &serde_json::json!({}))
                .expect("ordinary preparation");
        assert!(prepared.server_owned_headers.is_empty());

        assert_eq!(
            proxy_service::apply_server_owned_headers(
                vec![("idempotency-key".to_string(), "default".to_string())],
                &[("Idempotency-Key".to_string(), "effect-key".to_string())],
            ),
            vec![("Idempotency-Key".to_string(), "effect-key".to_string())]
        );
    }

    #[test]
    fn program_forwarding_inventory() {
        // Check the production branch point, including every early return
        // above the direct proxy. The adjacent test exercises its default.
        let services = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/services");
        let source = std::fs::read_to_string(services.join("mcp_service.rs")).unwrap();
        let resolved = source
            .split_once("async fn execute_tool_resolved_inner(")
            .unwrap()
            .1
            .split_once("fn mcp_platform_usage(")
            .unwrap()
            .0;
        let (admission, forward) = resolved
            .split_once("forward_with_capacity(capacity,")
            .unwrap();
        // Adding asynchronous work before forwarding requires review even
        // if the sender has a new spelling and no prior inventory entry.
        assert_eq!(
            admission.matches(".await").count(),
            15,
            "review pre-dispatch work"
        );
        for sender in [
            "execute_managed(",
            "reader::execute(",
            "image_publication::execute(",
            "lark_base_writes::execute(",
            ".send_proxy_request_classified(",
            "proxy_service::forward_request_with_resource_proof(",
        ] {
            assert!(!admission.contains(sender), "early sender {sender}");
            assert_eq!(forward.matches(sender).count(), 1, "{sender}");
        }
        let proxy = std::fs::read_to_string(services.join("proxy_service.rs")).unwrap();
        assert!(proxy.contains("adapter.forward("));
        let protocol = std::fs::read_to_string(services.join("proxy_service/protocol.rs")).unwrap();
        for adapter in [".ifttt()", ".ifttt_mcp()", "telnyx_platform_service::"] {
            assert!(protocol.contains(adapter), "{adapter}");
        }
        // Program dispatch enters through the service-only meta handler.
        // Native and recursive calls must never reach another dispatcher.
        let handlers = services.parent().unwrap().join("handlers/mcp_transport");
        let program = std::fs::read_to_string(handlers.join("program.rs")).unwrap();
        for excluded in [
            r#"starts_with("nyx__")"#,
            r#"starts_with("nyxid__")"#,
            "native_activity_names().contains(tool_name)",
        ] {
            assert!(program.contains(excluded), "{excluded}");
        }
        let handler = std::fs::read_to_string(handlers.with_extension("rs")).unwrap();
        let meta = handler
            .split_once("async fn handle_meta_call_tool(")
            .unwrap()
            .1;
        let (before, _) = meta
            .split_once("mcp_service::execute_tool_response_with_outcome(")
            .unwrap();
        assert!(before.contains("services.retain(|service| !matches!(service.source, mcp_service::McpToolSource::Internal))"));
        let github = std::fs::read_to_string(handlers.join("github_reads.rs")).unwrap();
        assert!(github.contains("program::helper_read(mcp_service::execute_tool_response("));
        // Both a newly inserted and a reused proposal may be dispatched
        // independently the moment the transaction commits.
        let proposals = services.join("execution_permission_dispatch/proposals");
        for file in ["mod.rs", "v2/mod.rs"] {
            let transactions = std::fs::read_to_string(proposals.join(file)).unwrap();
            assert_eq!(
                transactions.matches("mcp_programs::dispatching()").count(),
                2,
                "{file}"
            );
        }
    }

    #[tokio::test]
    async fn program_marks_even_a_new_forwarder_before_it_runs() {
        use crate::services::service_tool_outcome::{Disposition, PROGRAM_CALL, ProgramCall};
        use nyxid_service_adapters::{ifttt, test_support};
        let mut server = test_support::fixture("").await;
        let mut call = ProgramCall::default();
        call.result.disposition = Disposition::NotSent;
        PROGRAM_CALL
            .scope(std::cell::RefCell::new(call), async {
                let outcome = forward_with_capacity(None, || async {
                    PROGRAM_CALL.with(|slot| {
                        assert!(matches!(
                            slot.borrow().result.disposition,
                            Disposition::Failed
                        ))
                    });
                    let result = server
                        .client
                        .forward(
                            ifttt::BASE_URL,
                            &reqwest::Method::POST,
                            "trigger/event",
                            None,
                            "fixture",
                            None,
                            &[],
                        )
                        .await;
                    assert!(matches!(result, Err(ifttt::Error::Transport(_))));
                    Ok(McpToolExecutionOutcome::ProviderOutcomeUnknown(
                        AppError::Internal("answer lost".into()),
                    ))
                })
                .await
                .unwrap();
                assert!(outcome.into_response().is_err());
                assert!(server.requests.try_recv().is_ok());
                assert!(server.requests.try_recv().is_err());
                PROGRAM_CALL.with(|slot| {
                    assert!(matches!(
                        slot.borrow().result.disposition,
                        Disposition::Failed
                    ))
                });
            })
            .await;
    }

    #[test]
    fn only_pre_dispatch_node_failures_may_select_a_fallback() {
        assert_eq!(
            node_dispatch_failure_disposition(false),
            NodeDispatchFailureDisposition::TryFallback
        );
        assert_eq!(
            node_dispatch_failure_disposition(true),
            NodeDispatchFailureDisposition::StopProviderOutcomeUnknown
        );
    }

    #[tokio::test]
    async fn node_stream_requires_an_explicit_terminal_frame() {
        use crate::services::node_ws_manager::StreamChunk;

        let (tx, rx) = tokio::sync::mpsc::channel(4);
        tx.send(StreamChunk::Start {
            status: 201,
            headers: Vec::new(),
        })
        .await
        .unwrap();
        tx.send(StreamChunk::Data(b"created".to_vec()))
            .await
            .unwrap();
        tx.send(StreamChunk::End).await.unwrap();
        drop(tx);

        let response = collect_node_stream_response(rx, None)
            .await
            .expect("explicitly terminated stream");
        assert_eq!(response.0, 201);
        assert_eq!(response.2, b"created".to_vec());

        let (tx, rx) = tokio::sync::mpsc::channel(2);
        tx.send(StreamChunk::Error("transport lost".to_string()))
            .await
            .unwrap();
        drop(tx);
        assert!(matches!(
            collect_node_stream_response(rx, None).await,
            Err(AppError::Internal(message))
                if message == "Node stream failed after provider dispatch"
        ));

        let (tx, rx) = tokio::sync::mpsc::channel(2);
        tx.send(StreamChunk::Data(b"partial".to_vec()))
            .await
            .unwrap();
        drop(tx);
        assert!(matches!(
            collect_node_stream_response(rx, None).await,
            Err(AppError::Internal(message))
                if message == "Node stream closed before its terminal frame"
        ));
    }

    #[tokio::test]
    async fn mcp_node_file_reader_preserves_unlimited_text_and_images_under_budget_pressure() {
        let _budget_guard =
            crate::services::assistant_upload_service::byte_budget::test_guard().await;
        use crate::services::{
            assistant_upload_service::byte_budget, node_ws_manager::StreamChunk,
        };
        let budget = byte_budget::reserve(byte_budget::CAPACITY / 2)
            .await
            .unwrap();
        let bytes = vec![b'x'; super::super::attachment_extraction::MAX_BYTES + 1];
        for mime in [
            "",
            "text/plain",
            "application/json",
            "image/png",
            "image/svg+xml",
            "application/pdf",
        ] {
            let (tx, rx) = tokio::sync::mpsc::channel(3);
            tx.send(StreamChunk::Start {
                status: 200,
                headers: vec![("content-type".into(), mime.into())],
            })
            .await
            .unwrap();
            tx.send(StreamChunk::Data(bytes.clone())).await.unwrap();
            tx.send(StreamChunk::End).await.unwrap();
            drop(tx);
            let response = collect_file_node_stream_response(rx, None).await.unwrap();
            assert!(response.reservation.is_none());
            assert_eq!(response.body, bytes);
        }
        drop(budget);
        let (tx, rx) = tokio::sync::mpsc::channel(3);
        tx.send(StreamChunk::Start {
            status: 200,
            headers: vec![("content-type".into(), "application/pdf".into())],
        })
        .await
        .unwrap();
        tx.send(StreamChunk::Data(bytes)).await.unwrap();
        tx.send(StreamChunk::End).await.unwrap();
        drop(tx);
        let response = collect_file_node_stream_response(rx, None).await.unwrap();
        assert!(response.reservation.is_none());
        assert_eq!(
            response.body.len(),
            super::super::attachment_extraction::MAX_BYTES + 1
        );
    }

    #[tokio::test]
    async fn mcp_node_file_reader_preserves_legacy_text_decoding_and_content_disposition() {
        let _budget_guard =
            crate::services::assistant_upload_service::byte_budget::test_guard().await;
        use crate::services::{
            assistant_tool_files as files, assistant_upload_service::byte_budget,
            node_ws_manager::StreamChunk,
        };
        for budget_full in [false, true] {
            let budget = if budget_full {
                Some(
                    byte_budget::reserve(byte_budget::CAPACITY / 2)
                        .await
                        .unwrap(),
                )
            } else {
                None
            };
            for (mime, bytes) in [
                ("application/x-amz-json-1.0", b"{\"data\":true}".as_slice()),
                ("application/x-amz-json-1.1", b"{\"data\":true}".as_slice()),
                ("application/jwt", b"e30.e30.signature".as_slice()),
                ("application/x-javascript", b"alert(1);".as_slice()),
                ("application/octet-stream", b"{\"data\":true}".as_slice()),
                ("application/octet-stream", b"\xef\xbb\xbfhello".as_slice()),
                (
                    "application/octet-stream; charset=windows-1252",
                    b"caf\xe9".as_slice(),
                ),
                (
                    "application/octet-stream; charset=utf-16le",
                    b"\xff\xfeh\0i\0".as_slice(),
                ),
            ] {
                for disposition in [
                    None,
                    Some("attachment"),
                    Some("inline; filename=message.json"),
                ] {
                    let mut headers = vec![("content-type".into(), mime.into())];
                    if let Some(disposition) = disposition {
                        headers.push(("content-disposition".into(), disposition.into()));
                    }
                    let (tx, rx) = tokio::sync::mpsc::channel(4);
                    tx.send(StreamChunk::Start {
                        status: 200,
                        headers,
                    })
                    .await
                    .unwrap();
                    tx.send(StreamChunk::Data(bytes[..2].to_vec()))
                        .await
                        .unwrap();
                    tx.send(StreamChunk::Data(bytes[2..].to_vec()))
                        .await
                        .unwrap();
                    tx.send(StreamChunk::End).await.unwrap();
                    drop(tx);
                    let result = collect_file_node_stream_response(rx, None).await.unwrap();
                    assert_eq!(result.body, bytes);
                    if budget_full {
                        assert!(result.reservation.is_none());
                    }
                    if result.reservation.is_none()
                        || !files::is_file(result.status, mime, disposition, &result.body)
                    {
                        let before = tool_response(200, Some(mime), bytes);
                        let after = tool_response(
                            result.status,
                            header_value(&result.headers, "content-type"),
                            &result.body,
                        );
                        assert_eq!(before.text, after.text);
                        assert_eq!(after.text, String::from_utf8_lossy(bytes));
                    } else {
                        assert!(disposition.is_some() || std::str::from_utf8(bytes).is_err());
                    }
                }
            }
            drop(budget);
        }
        // Unknown-length candidate: cross the capture limit, then keep reading
        // additional frames just like the old unlimited text reader.
        let bytes = vec![b'x'; super::super::attachment_extraction::MAX_BYTES + 1];
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        tx.send(StreamChunk::Start {
            status: 200,
            headers: vec![("content-type".into(), "application/octet-stream".into())],
        })
        .await
        .unwrap();
        tx.send(StreamChunk::Data(bytes.clone())).await.unwrap();
        tx.send(StreamChunk::Data(b"tail".to_vec())).await.unwrap();
        tx.send(StreamChunk::End).await.unwrap();
        drop(tx);
        let result = collect_file_node_stream_response(rx, None).await.unwrap();
        assert!(result.reservation.is_none());
        assert_eq!(&result.body[..bytes.len()], bytes);
        assert_eq!(&result.body[bytes.len()..], b"tail");
    }

    #[tokio::test]
    async fn mcp_node_file_collector_keeps_main_received_accounting_and_strict_limits() {
        let _budget_guard = super::super::assistant_upload_service::byte_budget::test_guard().await;
        use crate::services::node_ws_manager::StreamChunk;
        for limit in [None, Some(4), Some(100)] {
            for mime in ["application/octet-stream", "text/plain"] {
                let mut outputs = Vec::new();
                for files in [false, true] {
                    let (tx, rx) = tokio::sync::mpsc::channel(4);
                    tx.send(StreamChunk::Start {
                        status: 200,
                        headers: vec![("content-type".into(), mime.into())],
                    })
                    .await
                    .unwrap();
                    tx.send(StreamChunk::Data(
                        [b"    ".as_slice(), "€".as_bytes(), &[b'x'; 57]].concat(),
                    ))
                    .await
                    .unwrap();
                    tx.send(StreamChunk::Data(b"tail".to_vec())).await.unwrap();
                    tx.send(StreamChunk::End).await.unwrap();
                    drop(tx);
                    let (status, headers, body, received) = if files {
                        let result = collect_file_node_stream_response(rx, limit).await.unwrap();
                        (result.status, result.headers, result.body, result.received)
                    } else {
                        collect_node_stream_response(rx, limit).await.unwrap()
                    };
                    let response = owned_tool_response(
                        status,
                        header_value(&headers, "content-type"),
                        body.clone(),
                        limit,
                        true,
                    );
                    outputs.push((body, received, response.text, response.body_error));
                }
                assert_eq!(outputs[0], outputs[1]);
            }
        }
    }

    mod public_tools {
        use crate::models::downstream_service::{
            AnonymousEndpointRule, COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService,
        };
        use crate::services::mcp_service;
        use crate::test_utils::connect_test_database;
        use chrono::Utc;
        use uuid::Uuid;

        /// Build a runtime-safe (`identity_propagation_mode="none"`, no token
        /// forwarding/delegation) catalog service whose anonymous endpoints are
        /// supplied by the caller.
        fn safe_service(slug: &str, rules: Vec<AnonymousEndpointRule>) -> DownstreamService {
            DownstreamService {
                secret_context_versions: Default::default(),
                offering_kind: Default::default(),
                topics: Vec::new(),
                supplier: None,
                import_source: None,
                destination_targets: Default::default(),
                owner_user_id: None,
                recommended_skill_refs: None,
                skills_revision: 0,
                id: Uuid::new_v4().to_string(),
                name: format!("Service {slug}"),
                slug: slug.to_string(),
                description: None,
                base_url: "https://example.test".to_string(),
                service_type: "http".to_string(),
                visibility: "public".to_string(),
                auth_method: "none".to_string(),
                auth_key_name: String::new(),
                credential_encrypted: vec![],
                platform_key: None,
                auth_type: None,
                auth_scheme: None,
                openapi_spec_url: None,
                asyncapi_spec_url: None,
                streaming_supported: false,
                ssh_config: None,
                oauth_client_id: None,
                service_category: "internal".to_string(),
                requires_user_credential: false,
                is_active: true,
                deactivation_cleanup_pending_at: None,
                created_by: "admin".to_string(),
                caller_token_approved_destinations: Default::default(),
                approved_private_base_url: None,
                catalog_manager_created: false,
                tools_manager_created: false,
                icon_url: None,
                tools_credential_frozen: false,
                identity_propagation_mode: "none".to_string(),
                identity_include_user_id: false,
                identity_include_email: false,
                identity_include_name: false,
                identity_include_principal: false,
                identity_include_client: false,
                identity_jwt_audience: None,
                identity_token_issuer: None,
                forward_access_token: false,
                inject_delegation_token: false,
                delegation_token_scope: "llm:proxy".to_string(),
                provider_config_id: None,
                homepage_url: None,
                repository_url: None,
                issues_url: None,
                capabilities: None,
                inference: None,
                git_http: None,
                concurrency_policy: None,
                inference_admin_modified: false,
                credential_verification: None,
                credential_verification_admin_modified: false,
                billing: None,
                auth_notes: None,
                known_limitations: None,
                required_permissions: None,
                examples_url: None,
                recommended_skills: None,
                custom_user_agent: None,
                default_request_headers: None,
                ws_frame_injections: Vec::new(),
                developer_app_ids: None,
                introspection_client_ids: None,
                token_exchange_config: None,
                anonymous_endpoints: rules,
                proxy_operation_policy: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            }
        }

        fn rule(enabled: bool, method: &str, pattern: &str) -> AnonymousEndpointRule {
            AnonymousEndpointRule {
                id: Uuid::new_v4().to_string(),
                enabled,
                method: method.to_string(),
                path_pattern: pattern.to_string(),
                daily_quota: 100,
            }
        }

        /// `load_public_tools` exposes only enabled rules of runtime-safe
        /// services; identity-propagating services and disabled rules are
        /// filtered out. `generate_public_tool_definitions` then projects the
        /// safe rule into a `public__...` tool with a sanitized name and a
        /// structured input schema.
        #[tokio::test]
        async fn load_and_generate_filters_unsafe_and_disabled() {
            let Some(db) = connect_test_database("mcp_public_tools_filter").await else {
                return;
            };

            // (1) Safe service with one enabled + one disabled rule.
            let safe = safe_service(
                "safe-svc",
                vec![
                    rule(true, "GET", "/public/**"),
                    rule(false, "POST", "/draft/**"),
                ],
            );
            // (2) Identity-propagating service (enabled rule) -> excluded.
            let mut unsafe_svc = safe_service("identity-svc", vec![rule(true, "GET", "/x/**")]);
            unsafe_svc.identity_propagation_mode = "headers".to_string();
            unsafe_svc.forward_access_token = true;
            // (3) Safe service with only a disabled rule -> excluded entirely.
            let disabled_only = safe_service("disabled-svc", vec![rule(false, "GET", "/y/**")]);

            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .insert_many([safe.clone(), unsafe_svc, disabled_only])
                .await
                .expect("insert services");

            let services = mcp_service::load_public_tools(&db)
                .await
                .expect("load public tools");

            // Only the safe service is present, and only its enabled rule.
            assert_eq!(services.len(), 1);
            assert_eq!(services[0].service_slug, "public__safe_svc");
            assert_eq!(services[0].endpoints.len(), 1);
            assert_eq!(services[0].endpoints[0].method, "GET");
            assert_eq!(services[0].endpoints[0].path, "/public/**");

            let tools = mcp_service::generate_public_tool_definitions(&services);
            assert_eq!(tools.len(), 1);
            let tool = &tools[0];

            // Name is sanitized: only [a-z0-9_], public__ prefixed, no wildcard
            // characters leak through.
            assert!(tool.name.starts_with("public__safe_svc__"));
            assert!(
                tool.name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
                "tool name must be sanitized: {}",
                tool.name
            );
            assert!(!tool.name.contains('*'));
            assert!(!tool.name.contains('/'));

            // Input schema is a structured object exposing path/query/body.
            let schema = &tool.input_schema;
            assert_eq!(schema["type"], "object");
            assert!(schema["properties"]["path"].is_object());
            assert!(schema["properties"]["query"].is_object());
            assert!(schema["properties"].get("body").is_some());
        }

        /// A service with no enabled anonymous rules yields no public tools at
        /// all (defense in depth: the `$elemMatch` filter and the per-rule
        /// enabled filter both exclude it).
        #[tokio::test]
        async fn service_without_enabled_rules_yields_no_tools() {
            let Some(db) = connect_test_database("mcp_public_tools_none").await else {
                return;
            };
            let disabled_only = safe_service("only-disabled", vec![rule(false, "GET", "/z/**")]);
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .insert_one(&disabled_only)
                .await
                .expect("insert service");

            let services = mcp_service::load_public_tools(&db)
                .await
                .expect("load public tools");
            assert!(services.is_empty());
            assert!(mcp_service::generate_public_tool_definitions(&services).is_empty());
        }
    }
}

#[cfg(test)]
mod guest_append_classification_tests {
    use super::*;

    #[test]
    fn compiled_append_exception_is_conditional_and_does_not_change_aevatar() {
        let spec =
            super::super::catalog_spec_registry::spec_for_slug("api-google-workspace").unwrap();
        let path = "/v4/spreadsheets/{spreadsheetId}/values/{range}:append";
        assert_eq!(
            spec["paths"][path]["post"]["x-aevatar-tool"]["destructive"],
            true
        );
        assert_eq!(
            spec["paths"][path]["post"]["x-aevatar-tool"]["requiresApproval"],
            true
        );
        let marks = super::super::catalog_spec_registry::operation_marks(
            "api-google-workspace",
            "POST",
            path,
            "renamed",
        );
        let metadata = McpDurableEndpointMetadata {
            catalog_contract: true,
            destructive: marks.destructive,
            append_only: marks.append_only,
            append_only_query: marks.append_only_query,
            ..Default::default()
        };
        assert!(possible_operation_effects(&reqwest::Method::POST, metadata).uses);
        assert!(operation_effects(&reqwest::Method::POST, metadata).destructive);
        for (query, allowed) in [
            (None, false),
            (Some("insertDataOption=INSERT_ROWS"), true),
            (Some("insertDataOption=OVERWRITE"), false),
            (
                Some("insertDataOption=INSERT_ROWS&insertDataOption=OVERWRITE"),
                false,
            ),
            (Some("insertDataOption=INSERT_ROWS%26x"), false),
        ] {
            assert_eq!(
                request_effects(&reqwest::Method::POST, metadata, query, false).destructive,
                !allowed
            );
        }
        let query = Some("insertDataOption=INSERT_ROWS");
        assert!(request_effects(&reqwest::Method::DELETE, metadata, query, false).destructive);
        assert!(request_effects(&reqwest::Method::POST, metadata, query, true).destructive);
        let changes = McpDurableEndpointMetadata {
            changes_existing: Some(true),
            ..metadata
        };
        assert!(request_effects(&reqwest::Method::POST, changes, query, false).destructive);
        for (method, path) in [
            ("POST", "/v4/spreadsheets/{spreadsheetId}:batchUpdate"),
            ("PUT", "/v4/spreadsheets/{spreadsheetId}/values/{range}"),
            (
                "POST",
                "/v4/spreadsheets/{spreadsheetId}/values/{range}:clear",
            ),
        ] {
            let marks = super::super::catalog_spec_registry::operation_marks(
                "api-google-workspace",
                method,
                path,
                "",
            );
            let metadata = McpDurableEndpointMetadata {
                catalog_contract: true,
                destructive: marks.destructive,
                changes_existing: marks.changes_existing,
                append_only: marks.append_only,
                ..Default::default()
            };
            let effects = request_effects(&method.parse().unwrap(), metadata, query, false);
            assert!(effects.destructive && !effects.uses);
        }
    }

    #[test]
    fn remote_append_marker_cannot_widen_or_impersonate_compiled_route() {
        let mut spec = (*super::super::catalog_spec_registry::spec_for_slug("api-google-sheets")
            .unwrap())
        .clone();
        // This is parsed as a remote/mounted document. Even an exact copy of
        // NyxID's marker does not make it a compiled contract.
        spec["paths"]["/v4/spreadsheets/{spreadsheetId}:batchUpdate"]["post"]["x-nyxid-append-only"] =
            serde_json::json!(true);
        let mut published =
            parsed_endpoints_to_mcp(openapi_parser::parse_openapi_spec_value(&spec).unwrap());
        mark_catalog_operations(&mut published, "api-google-sheets");
        for endpoint in &published.endpoints {
            let metadata = published.durable_metadata[&endpoint.endpoint_id];
            assert!(!metadata.append_only);
            if endpoint.path.ends_with(":append") || endpoint.path.ends_with(":batchUpdate") {
                let effects = request_effects(
                    &reqwest::Method::POST,
                    metadata,
                    Some("insertDataOption=INSERT_ROWS"),
                    false,
                );
                assert!(effects.destructive && !effects.uses);
            }
        }
        let forged = super::super::catalog_spec_registry::operation_marks(
            "api-google-sheets",
            "POST",
            "/arbitrary",
            "sheets_append_values",
        );
        assert!(!forged.append_only);
        assert!(forged.destructive);
    }
}
