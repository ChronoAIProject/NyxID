use axum::{
    extract::{FromRequestParts, OriginalUri},
    http::{HeaderMap, Method, header, request::Parts},
    middleware::Next,
    response::IntoResponse,
};
use base64::Engine as _;
use mongodb::bson::doc;
use uuid::Uuid;

use crate::AppState;
use crate::crypto::jwt;
#[cfg(test)]
use crate::crypto::token::hash_token;
use crate::errors::{AppError, AppResult, access_denial::CredentialType};
use crate::models::api_key::{ApiKey, ApiKeyPurpose, COLLECTION_NAME as API_KEYS};
use crate::models::service_account::{COLLECTION_NAME as SERVICE_ACCOUNTS, ServiceAccount};
use crate::models::service_account_token::{COLLECTION_NAME as SA_TOKENS, ServiceAccountToken};
use crate::models::session::{COLLECTION_NAME as SESSIONS, Session};
use crate::models::user::{COLLECTION_NAME as USERS, User};

mod current_identity;
pub(crate) use current_identity::CurrentIdentity;

/// Internal chat acknowledgement capability. Never accepted by the public key
/// scope registry, and never grants management access on human-only REST routes.
pub const ASSISTANT_ACCOUNT_SCOPE: &str = "assistant:account";

/// Authenticated user extracted from session cookie or Bearer token.
///
/// This acts as an Axum extractor: handlers that include `AuthUser` in their
/// parameters will automatically reject unauthenticated requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthMethod {
    /// Browser session cookie
    Session,
    /// Bearer access token (JWT)
    AccessToken,
    /// Channel relay access token (JWT with `relay: true`), minted per inbound
    /// bot message and shipped to the client callback URL as `X-NyxID-User-Token`.
    /// Accepted only on proxy/LLM surfaces (rejected elsewhere by
    /// `reject_relay_tokens`); inherits the originating agent key's service/node
    /// allowlist and does NOT bypass approval enforcement (only `Session` does).
    Relay,
    /// X-API-Key header
    ApiKey,
    /// Service account client credentials
    ServiceAccount,
    /// Delegated access token
    Delegated,
}

/// Verified access token cannot be replayed from another sender (probe hop).
#[derive(Clone, Copy)]
pub struct SenderConstrainedToken;

#[derive(Debug, Clone)]
pub struct AuthUser {
    pub(crate) execution_enrolled: bool,
    /// Request-local server context, populated only from the live person enrollment.
    pub(crate) execution_permission:
        Option<std::sync::Arc<crate::services::execution_permission_dispatch::RequestContext>>,
    pub user_id: Uuid,
    pub session_id: Option<Uuid>,
    /// Assurance from the live first-party session, never from JWT claims.
    pub mfa_assured: bool,
    /// Live policy from first-party human authentication, without a second read.
    /// Other credential and synthetic contexts have no derivation authority.
    pub mfa_enabled: Option<bool>,
    /// Space-separated scopes from the access token or API key (empty for session auth).
    pub scope: String,
    /// If this is a delegated request, the OAuth client_id of the acting service.
    pub acting_client_id: Option<String>,
    /// Registered OAuth client that received this ordinary access token.
    pub oauth_client_id: Option<String>,
    /// JWT ID for online delegated-authority validation. `None` for non-JWT
    /// authentication contexts.
    pub token_jti: Option<String>,
    pub oauth_lineage: Option<crate::models::oauth_delegation_authority::OauthAuthorityLineage>,
    /// Resource-owner user ID used for approval/notification decisions.
    /// For service-account auth this points to the SA owner; otherwise `None`.
    pub approval_owner_user_id: Option<String>,
    /// How the user authenticated this request.
    pub auth_method: AuthMethod,
    /// If true, key can access ALL of the user's external services (default for non-API-key auth).
    pub allow_all_services: bool,
    /// If true, key can route through ALL of the user's nodes (default for non-API-key auth).
    pub allow_all_nodes: bool,
    /// List of UserService IDs this key can access (only checked when allow_all_services is false).
    pub allowed_service_ids: Vec<String>,
    pub org_agent_access: Option<std::sync::Arc<crate::services::org_agent_service::RequestAccess>>,
    pub assistant_agent_owner_id: Option<String>,
    pub assistant_group_id: Option<String>,
    pub assistant_operation_scopes: crate::models::agent_operation_scope::OperationScopes,
    /// Conversation authority loaded only for a real nyxid-assistant thread
    /// credential. Ordinary API keys never perform this lookup.
    pub assistant_chat:
        Option<std::sync::Arc<crate::services::assistant_acknowledgement_service::ChatAuthority>>,
    /// Keep optional turn authority out of every ordinary request's inline storage.
    pub assistant_turn_fence:
        Option<Box<crate::services::assistant_acknowledgement_service::AssistantTurnFence>>,
    /// RFC 8707 resource URI restrictions carried by OAuth bearer tokens.
    pub resource_uris: Option<Vec<String>>,
    /// List of Node IDs this key can route through (only checked when allow_all_nodes is false).
    pub allowed_node_ids: Vec<String>,
    /// API key ID when auth_method == ApiKey (for agent identity tracking)
    pub api_key_id: Option<String>,
    /// Human-readable API key name (for audit logs)
    pub api_key_name: Option<String>,
    /// Child login credential used for this request, retaining parent authority.
    pub api_key_credential_id: Option<String>,
    /// Immutable security class copied from the verified API key. Non-API-key
    /// authentication contexts use `general`.
    pub api_key_purpose: ApiKeyPurpose,
    /// Per-agent rate limit (from ApiKey), None = use user-level defaults
    pub rate_limit_per_second: Option<u32>,
    pub rate_limit_burst: Option<u32>,
    /// Client IP resolved at the trusted proxy boundary for audit entries.
    pub ip_address: Option<String>,
    /// Client User-Agent header captured at extraction time. Used to enrich audit
    /// log entries.
    pub user_agent: Option<String>,
}

impl AuthUser {
    pub(crate) fn thread_key_version(&self) -> i64 {
        self.assistant_chat
            .as_deref()
            .filter(|chat| Some(chat.api_key_id.as_str()) == self.api_key_id.as_deref())
            .map_or(0, |chat| chat.key_version)
    }

    pub fn derived_mfa_authority(&self) -> crate::services::session_authority::DerivedMfaAuthority {
        crate::services::session_authority::DerivedMfaAuthority {
            mfa_enabled: self.mfa_enabled,
            verified: self.mfa_assured,
            session_id: self.session_id,
            app_policy_revision: None,
        }
    }
}

/// Extract the User-Agent header.
fn extract_request_user_agent(parts: &Parts) -> Option<String> {
    parts
        .headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(String::from)
}

fn is_conversation_detail_read(method: &Method, path: &str) -> bool {
    let path = path.strip_prefix("/api/v1").unwrap_or(path);
    *method == Method::GET
        && path
            .strip_prefix('/')
            .and_then(|path| path.split_once('/'))
            .is_some_and(|(resource, id)| {
                matches!(resource, "keys" | "catalog") && !id.is_empty() && !id.contains('/')
            })
}

impl AuthUser {
    pub async fn ensure_live_assistant_turn(
        &self,
        db: &mongodb::Database,
        route: &str,
    ) -> AppResult<()> {
        crate::services::key_service::require_ordinary_purpose(self.api_key_purpose)?;
        let Some(fence) = self.assistant_turn_fence.as_ref() else {
            return Ok(());
        };
        let user_id = self.user_id.to_string();
        crate::services::assistant_acknowledgement_service::enforce_turn_gate(
            db,
            fence,
            &user_id,
            self.api_key_id.as_deref(),
            self.api_key_name.as_deref(),
            self.ip_address.as_deref(),
            self.user_agent.as_deref(),
            route,
        )
        .await
    }

    /// Conversation-key route restrictions are part of the live-turn rollout.
    /// Disabling the flag restores historical behavior for ordinary threads.
    /// Invocation-controlled threads retain mandatory route restrictions;
    /// unrelated ordinary keys take the no-read path.
    /// Assistant management routes (agents, grants, skills, settings,
    /// channels, groups) are refused to conversation keys regardless of the
    /// flag: an agent must never widen its own or a peer's authority through
    /// the REST API.
    pub async fn ensure_conversation_key_route_if_enabled_with_method(
        &self,
        db: &mongodb::Database,
        method: &Method,
        path: &str,
    ) -> AppResult<()> {
        if let Some(chat) = self
            .assistant_chat
            .as_deref()
            .filter(|chat| chat.workspace_report())
        {
            let path = path.strip_prefix("/api/v1").unwrap_or(path);
            // The selected bridge performs its own exact-connection dispatch.
            // It never needs the report key to pick another provider by proxy.
            let allowed = if chat.platform_model_context.is_some() {
                path.strip_prefix("/llm/gateway/v1/")
                    .is_some_and(|route| chat.report_model_route(method, route))
            } else {
                *method == Method::POST && path.starts_with("/proxy/")
            };
            if !allowed {
                return Err(AppError::AssistantTurnRequired);
            }
        }
        if self.assistant_turn_fence.is_some()
            && path
                .strip_prefix("/api/v1")
                .unwrap_or(path)
                .starts_with("/assistant/")
        {
            return self.ensure_conversation_key_route_with_method(method, path);
        }
        if self.assistant_turn_fence.is_none()
            || (!self.assistant_turn_fence.as_ref().is_some_and(|f| {
                f.invocation_controlled
                    || crate::services::channel_guest_access::is_hosted_conversation(
                        &f.conversation_id,
                    )
            }) && !crate::services::feature_flag_service::personal_flag_enabled(
                db,
                &self.user_id.to_string(),
                crate::services::feature_flag_service::ASSISTANT_LIVE_TURN_GATE_FLAG_KEY,
            )
            .await?)
        {
            return Ok(());
        }
        self.ensure_conversation_key_route_with_method(method, path)?;
        if is_conversation_detail_read(method, path) {
            self.ensure_live_assistant_turn(db, "conversation.detail_read")
                .await?;
        }
        Ok(())
    }

    pub fn ensure_conversation_key_route_with_method(
        &self,
        method: &Method,
        path: &str,
    ) -> AppResult<()> {
        if self.assistant_turn_fence.is_none() {
            return Ok(());
        }
        // Nested Axum routers may expose either the full request path or the
        // path after `/api/v1` has been stripped at this extractor boundary.
        let detail_read = is_conversation_detail_read(method, path);
        let path = path.strip_prefix("/api/v1").unwrap_or(path);
        let execution_route = path.starts_with("/proxy")
            || path.starts_with("/llm/")
            || (matches!(path, "/keys" | "/users/me") && *method == Method::GET)
            || detail_read
            || path == "/monitoring/invocation-diagnostics"
            || matches!(path, "/mcp" | "/mcp/config")
            || path.starts_with("/oracle/pools/")
                && (path.ends_with("/tasks")
                    || path.ends_with("/attach")
                    || path.ends_with("/extract"))
            || path == "/approvals/exact-service/requests"
            || path.contains("/approvals/exact-service/requests/") && path.ends_with("/status")
            || path.contains("/approvals/exact-service/requests/") && path.ends_with("/redeem")
            || path.starts_with("/assistant-attachments/")
            || (path.contains("/assistant/nyxagent/conversations/")
                || path.contains("/assistant/nyxagent/groups/"))
                && path.contains("/attachments/");
        if execution_route {
            return Ok(());
        }
        Err(AppError::Forbidden(
            "Conversation keys cannot access human management routes".to_string(),
        ))
    }

    /// Effective service allowlist for restricted API-key inventory reads.
    /// Other authentication classes retain their existing inventory behavior.
    pub fn api_key_service_scope(&self) -> Option<&[String]> {
        (self.auth_method == AuthMethod::ApiKey && !self.allow_all_services)
            .then_some(self.allowed_service_ids.as_slice())
    }

    /// Resource owner whose approval settings should be consulted.
    pub fn effective_approval_owner_user_id(&self) -> String {
        self.approval_owner_user_id
            .clone()
            .unwrap_or_else(|| self.user_id.to_string())
    }

    /// User ID whose services should be considered for proxy resolution.
    ///
    /// Service-account tokens use the service account UUID as the authenticated
    /// subject for audit/requester attribution, but proxy resources are owned
    /// by the service account's effective owner. For all non-ServiceAccount auth
    /// methods (Session, AccessToken, ApiKey) this returns `user_id.to_string()`,
    /// identical to prior behavior.
    pub fn proxy_resolution_user_id(&self) -> String {
        if self.auth_method == AuthMethod::ServiceAccount
            && let Some(owner) = &self.approval_owner_user_id
        {
            return owner.clone();
        }

        self.user_id.to_string()
    }

    /// Canonical requester type used in approval request and grant records.
    /// Session callers never enter approval flow.
    pub fn approval_requester_type(&self) -> Option<&'static str> {
        match self.auth_method {
            AuthMethod::ApiKey => Some("api_key"),
            AuthMethod::Delegated => Some("delegated"),
            AuthMethod::ServiceAccount => Some("service_account"),
            AuthMethod::AccessToken => Some("access_token"),
            AuthMethod::Relay => Some("relay"),
            AuthMethod::Session => None,
        }
    }

    /// Canonical requester ID used in approval request and grant records.
    /// Delegated tokens use acting client_id; all others use token subject.
    pub fn approval_requester_id(&self) -> String {
        self.acting_client_id
            .clone()
            .unwrap_or_else(|| self.user_id.to_string())
    }

    pub fn has_scope(&self, expected: &str) -> bool {
        scope_contains(&self.scope, expected)
    }

    pub fn can_use_rest_proxy(&self) -> bool {
        matches!(self.auth_method, AuthMethod::Session)
            || self.has_scope(PROXY_SCOPE)
            || self.has_scope(WIDE_PROXY_SCOPE)
    }

    pub fn can_use_llm_proxy(&self) -> bool {
        matches!(self.auth_method, AuthMethod::Session) || scope_allows_llm_proxy(&self.scope)
    }

    pub fn ensure_rest_proxy_access(&self) -> Result<(), AppError> {
        crate::services::key_service::require_ordinary_purpose(self.api_key_purpose)?;
        if self.can_use_rest_proxy() {
            return Ok(());
        }

        Err(AppError::insufficient_scope(format!(
            "Missing required scope for proxy access. Expected one of: {PROXY_SCOPE}, {WIDE_PROXY_SCOPE}"
        )))
    }

    pub fn ensure_llm_proxy_access(&self) -> Result<(), AppError> {
        crate::services::key_service::require_ordinary_purpose(self.api_key_purpose)?;
        if self.can_use_llm_proxy() {
            return Ok(());
        }

        Err(AppError::insufficient_scope(format!(
            "Missing required scope for LLM proxy access. Expected one of: {PROXY_SCOPE}, {WIDE_PROXY_SCOPE}, {LLM_PROXY_SCOPE}"
        )))
    }

    pub fn can_write(&self) -> bool {
        !matches!(self.auth_method, AuthMethod::ApiKey)
            || self.has_scope(WRITE_SCOPE)
            || self.has_scope(ADMIN_SCOPE)
    }

    pub fn ensure_write_scope(&self) -> Result<(), AppError> {
        if self.can_write() {
            return Ok(());
        }
        Err(AppError::insufficient_scope(
            "write or admin scope required for this operation",
        ))
    }

    pub fn ensure_management_write_scope(
        &self,
        method: &Method,
        path: &str,
    ) -> Result<(), AppError> {
        if matches!(self.auth_method, AuthMethod::ApiKey)
            && api_key_management_write_requires_scope(method, path)
        {
            self.ensure_write_scope()?;
        }
        Ok(())
    }
}

/// Name of the session cookie.
pub const SESSION_COOKIE_NAME: &str = "nyx_session";

/// Name of the access token cookie.
pub const ACCESS_TOKEN_COOKIE_NAME: &str = "nyx_access_token";

/// Scope that grants management write access (create, update, delete, rotate).
pub const WRITE_SCOPE: &str = "write";

/// Scope that grants full admin access (implies write).
pub const ADMIN_SCOPE: &str = "admin";

/// Scope that grants standard NyxID proxy access.
pub const PROXY_SCOPE: &str = "proxy";

/// Scope that grants broad delegated/service-account proxy access.
pub const WIDE_PROXY_SCOPE: &str = "proxy:*";

/// Scope that grants access to the LLM gateway.
pub const LLM_PROXY_SCOPE: &str = "llm:proxy";

/// Scope that grants read-only access to user account management resources.
pub const ACCOUNT_READ_SCOPE: &str = "account:read";

/// Scope that is reserved for the future connected-service catalog facade.
/// It never grants proxy or management access by itself.
pub const MCP_CATALOG_READ_SCOPE: &str = "mcp:catalog:read";

/// Delegation scopes that may be configured on downstream and user services.
/// OAuth-client delegation validation intentionally uses a narrower list.
pub const SERVICE_DELEGATION_SCOPES: &[&str] = &[
    crate::services::account_credit_status::READ_SCOPE,
    LLM_PROXY_SCOPE,
    WIDE_PROXY_SCOPE,
    "llm:status",
    ACCOUNT_READ_SCOPE,
    "sandbox:execute",
];

const DELEGATED_ENDPOINT_FORBIDDEN: &str = "Delegated tokens cannot access this endpoint";

fn scope_contains(scopes: &str, expected: &str) -> bool {
    scopes.split_whitespace().any(|scope| scope == expected)
}

pub fn scope_allows_rest_proxy(scopes: &str) -> bool {
    scope_contains(scopes, PROXY_SCOPE) || scope_contains(scopes, WIDE_PROXY_SCOPE)
}

pub fn scope_allows_llm_proxy(scopes: &str) -> bool {
    scope_allows_rest_proxy(scopes) || scope_contains(scopes, LLM_PROXY_SCOPE)
}

fn ensure_service_account_purpose_route(
    sa: &ServiceAccount,
    scope: &str,
    method: &Method,
    path: &str,
    websocket: bool,
) -> Result<(), AppError> {
    use crate::models::service_account::ServiceAccountPurpose;
    use crate::services::curation_grant_service::{live_grant, require_scope};
    if sa.purpose == ServiceAccountPurpose::General {
        return Ok(());
    }
    let grant = live_grant(sa)?;
    if !websocket {
        if *method == Method::GET
            && crate::services::service_account_key_read_service::is_key_metadata_path(path)
        {
            require_scope(
                sa,
                scope,
                crate::services::service_account_key_read_service::READ_SCOPE,
            )?;
            return Ok(());
        }
        if path_matches_prefix(path, "/api/v1/catalog-curation") {
            return Ok(());
        }
        if let Some(target) = &grant.ornn_proxy_service_id {
            let prefix = format!("/api/v1/proxy/{target}");
            if path_matches_prefix(path, &prefix) {
                require_scope(sa, scope, "proxy")?;
                return Ok(());
            }
        }
    }
    Err(AppError::Forbidden(
        "Curation accounts can only curate granted services and use their exact Ornn HTTP proxy"
            .into(),
    ))
}

async fn ensure_catalog_editor_route(
    db: &mongodb::Database,
    sa: &ServiceAccount,
    scope: &str,
    method: &Method,
    path: &str,
    websocket: bool,
) -> Result<(), AppError> {
    use crate::services::{
        catalog_editor_proxy_service, catalog_editor_service, curation_grant_service,
    };
    if !sa.platform_protected || websocket {
        return Err(AppError::Forbidden(
            "Catalog editor requires protected ordinary HTTP access".into(),
        ));
    }
    if *method == Method::GET
        && crate::services::service_account_key_read_service::is_key_metadata_path(path)
    {
        if !sa.catalog_scope_authorized {
            curation_grant_service::require_scope(
                sa,
                scope,
                crate::services::service_account_key_read_service::READ_SCOPE,
            )?;
        }
        return catalog_editor_service::authorize(
            db,
            sa,
            scope,
            curation_grant_service::READ_SCOPE,
        )
        .await;
    }
    if *method == Method::PUT
        && path != "/api/v1/keys"
        && crate::services::service_account_key_read_service::is_key_metadata_path(path)
    {
        return catalog_editor_service::authorize(
            db,
            sa,
            scope,
            curation_grant_service::WRITE_SCOPE,
        )
        .await;
    }
    if path_matches_prefix(path, "/api/v1/catalog-curation") {
        return Ok(());
    }
    if path_matches_prefix(path, "/api/v1/proxy") {
        let target = catalog_editor_proxy_service::authorized_target(db, sa, scope).await?;
        if path_matches_prefix(path, &format!("/api/v1/proxy/{}", target.id))
            || path_matches_prefix(path, &format!("/api/v1/proxy/s/{}", target.slug))
        {
            return Ok(());
        }
    }
    Err(AppError::Forbidden(
        "Catalog editors can only manage catalog skills and use the Ornn HTTP proxy".into(),
    ))
}

fn permission_key_execution_readback(api_key: &ApiKey, method: &Method, path: &str) -> bool {
    api_key.purpose == ApiKeyPurpose::PermissionBound
        && *method == Method::GET
        && path
            .strip_prefix("/api/v1/approvals/requests/")
            .and_then(|value| value.strip_suffix("/status"))
            .is_some_and(|id| Uuid::parse_str(id).is_ok())
}

fn exact_channel_reply_path(method: &Method, path: &str) -> bool {
    *method == Method::POST
        && matches!(
            path,
            "/api/v1/channel-relay/reply"
                | "/api/v1/channel-relay/reply/update"
                | "/api/v1/channel-relay/reply/commonmark"
                | "/api/v1/channel-relay/reply/update/commonmark"
                | "/api/v1/channel-relay/thread-reply"
                | "/api/v1/channel-relay/thread-reply/commonmark"
        )
}

pub(crate) fn ensure_api_key_purpose_route(api_key: &ApiKey, path: &str) -> Result<(), AppError> {
    // Public activation remains unavailable; no generic route, scope, child
    // or feature flag may turn this purpose into ordinary execution authority.
    crate::services::key_service::require_ordinary_purpose(api_key.purpose)?;
    if api_key.purpose == ApiKeyPurpose::PermissionBound {
        return if path == "/api/v1/permission-execution/mcp"
            || path.starts_with("/api/v1/permission-execution/rest/")
        {
            Ok(())
        } else {
            Err(AppError::Forbidden(
                "Permission-bound keys require the permission execution endpoints".into(),
            ))
        };
    }
    if api_key.purpose == ApiKeyPurpose::General
        && !api_key.allow_all_services
        && path_matches_prefix(path, "/api/v1/providers")
    {
        return Err(AppError::ApiKeyScopeForbidden(
            "Provider management requires provider-wide access. Use a human session or an unrestricted service allowlist.".into(),
        ));
    }
    if api_key.purpose != ApiKeyPurpose::ScheduledInvocation {
        return Ok(());
    }
    let concrete_proxy_route =
        path_matches_prefix(path, "/api/v1/proxy") && path != "/api/v1/proxy/services";
    if concrete_proxy_route {
        return Ok(());
    }
    Err(AppError::DurableGrantMismatch(
        "scheduled_invocation API keys are restricted to durable proxy execution routes"
            .to_string(),
    ))
}

fn api_key_management_write_requires_scope(method: &Method, path: &str) -> bool {
    // A restricted login credential can always revoke itself. The handler
    // requires the calling child identity and cannot revoke another credential.
    if *method == Method::DELETE && path == "/api/v1/auth/agent-key/self" {
        return false;
    }
    if *method == Method::POST && path == "/api/v1/workspace-requests" {
        return false;
    }
    // Diagnostic redemption is an operational follow-up to a failed proxy
    // call. The handler still enforces proxy scope, caller identity, exact
    // service authorization, and handle binding.
    if *method == Method::POST && path == "/api/v1/monitoring/invocation-diagnostics" {
        return false;
    }
    if !matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) || !path_matches_prefix(path, "/api/v1")
    {
        return false;
    }

    ![
        "/api/v1/channel-events",
        "/api/v1/channel-relay",
        "/api/v1/delegation",
        "/api/v1/llm",
        "/api/v1/proxy",
        "/api/v1/permission-execution",
        "/api/v1/ssh",
        "/api/v1/approvals/exact-service",
    ]
    .iter()
    .any(|prefix| path_matches_prefix(path, prefix))
}

fn path_matches_prefix(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

fn contains_percent_encoded_slash(path: &str) -> bool {
    path.as_bytes().windows(3).any(|window| {
        window[0] == b'%' && window[1] == b'2' && window[2].eq_ignore_ascii_case(&b'f')
    })
}

/// Return normalized path segments below `/api/v1` without applying the
/// management-route percent-encoding guard.
fn api_v1_path_segments_unchecked(path: &str) -> Option<Vec<&str>> {
    let path = path.split_once('?').map_or(path, |(path, _)| path);
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    segments
        .starts_with(&["api", "v1"])
        .then(|| segments.into_iter().skip(2).collect())
}

/// Return normalized path segments below `/api/v1`.
///
/// Duplicate and trailing slashes are collapsed by dropping empty segments.
/// Query strings are ignored. Percent-encoded slashes are rejected instead of
/// decoded so a path cannot change management route class after authorization.
fn api_v1_path_segments(path: &str) -> Option<Vec<&str>> {
    let path_without_query = path.split_once('?').map_or(path, |(path, _)| path);
    if contains_percent_encoded_slash(path_without_query) {
        return None;
    }

    api_v1_path_segments_unchecked(path)
}

/// Native delegated routes retain their existing behavior for every method and
/// scope. These routes are checked before the account-read management rule.
fn is_delegated_native_path(path: &str) -> bool {
    let Some(segments) = api_v1_path_segments_unchecked(path) else {
        return false;
    };

    if matches!(
        segments.first().copied(),
        Some("llm" | "delegation" | "proxy" | "demo" | "channel-relay" | "channel-events")
    ) {
        return true;
    }

    matches!(segments.as_slice(), ["approvals", "requests", _, "status"])
        || segments.starts_with(&["approvals", "exact-service"])
}

/// Return true for management GET classes that delegated account reads must
/// never reach. Matching is segment-based so adjacent names such as
/// `/nodesXYZ` and `/administer` remain ordinary default-allowed GET paths.
fn delegated_read_denied_path(path: &str) -> bool {
    if matches!(
        path,
        "/api/v1/llm/gateway/v1/assistant-model-context" | "/api/v1/orgs/ornn-channel-skill"
    ) {
        return true;
    }
    let Some(segments) = api_v1_path_segments(path) else {
        return true;
    };

    if matches!(
        segments.first().copied(),
        Some(
            "permission-execution"
                | "permission-keys"
                | "admin"
                | "ownership"
                | "ssh"
                | "assistant"
                | "assistant-attachments"
                | "auth"
                | "devices"
                | "cli-pairings"
                | "services"
                | "mcp"
                | "webhooks"
                | "integrations"
                | "billing"
                | "oracle"
                | "channel-adapter-bindings"
                | "channel-bots"
                | "channel-conversations"
                | "connect-links"
                | "channel-connect-links"
                | "catalog-curation"
                | "saved-logins"
                | "machines"
                | "remote-machines"
                | "machine-confirmations"
                | "onboarding"
                | "platform-personal-bindings"
                | "platform-personal-links"
        )
    ) {
        return true;
    }

    // Media downloads deliver private content, unlike the platform catalog.
    if matches!(
        segments.as_slice(),
        ["channel-relay", "messages", _, "attachments", _]
            // V2 status may carry a retained provider result. Legacy native
            // polling keeps its rule above; the handler requires exact API-key
            // identity for v2 and refuses delegated principals.
            | ["approvals", "requests", _, "status"]
            | ["workspace-requests", _]
            | ["nyxbot", "responses", _]
            | ["nyxbot", "responses", _, "events"]
            | ["users", "me", "oauth-consent-requests", _]
            | ["users", "me", "app-consent", "prepare" | "allow"]
            | ["keys", _, "monitoring"]
            | ["api-keys", _, "machine-grant"]
            | ["users", "me", "consents", _, "machine-grant"]
    ) {
        return true;
    }

    // Node WebSocket transport and both pending-credential URL shapes are
    // protocols that deliver or advance one-time credential material.
    if matches!(segments.as_slice(), ["nodes", "ws"])
        || (segments.first() == Some(&"nodes")
            && (segments.get(1) == Some(&"credentials") || segments.get(2) == Some(&"credentials")))
    {
        return true;
    }

    // Org invites expose a redeemable bearer nonce. Keep ordinary org
    // inventory readable while denying both the mounted collection route and
    // the reserved item shape should a GET handler be added later.
    if matches!(
        segments.as_slice(),
        ["orgs", _, "invites"] | ["orgs", _, "invites", _]
    ) {
        return true;
    }

    // Provider inventory and credential-presence reads stay available. OAuth
    // initiation/callback GETs mutate protocol state or deliver authorization
    // material and therefore require explicit exclusions within the family.
    matches!(
        segments.as_slice(),
        ["providers", "callback"]
            | ["providers", "callback", "continuation", ..]
            | ["providers", "codex-connection"]
            | ["providers", _, "callback"]
            | ["providers", _, "connect", "oauth"]
    )
}

fn header_contains_token(headers: &HeaderMap, name: &header::HeaderName, expected: &str) -> bool {
    headers.get_all(name).iter().any(|value| {
        value.to_str().ok().is_some_and(|value| {
            value
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case(expected))
        })
    })
}

fn is_websocket_upgrade(headers: &HeaderMap) -> bool {
    header_contains_token(headers, &header::CONNECTION, "upgrade")
        && header_contains_token(headers, &header::UPGRADE, "websocket")
}

fn delegated_request_allowed(
    method: &Method,
    path: &str,
    headers: &HeaderMap,
    scopes: &str,
) -> bool {
    if path == "/api/v1/billing/credit-status" {
        return method == Method::GET
            && scope_contains(scopes, crate::services::account_credit_status::READ_SCOPE)
            && !is_websocket_upgrade(headers);
    }
    if is_delegated_native_path(path) {
        return true;
    }

    method == Method::GET
        && scope_contains(scopes, ACCOUNT_READ_SCOPE)
        && !delegated_read_denied_path(path)
        && !is_websocket_upgrade(headers)
}

// Distinguish a missing account:read scope from an excluded route/method.
// Reuse the authorization predicate; this changes metadata, never admission.
fn delegated_denial(method: &Method, path: &str, headers: &HeaderMap) -> AppError {
    if delegated_request_allowed(method, path, headers, ACCOUNT_READ_SCOPE) {
        AppError::insufficient_scope(DELEGATED_ENDPOINT_FORBIDDEN)
    } else {
        AppError::unsupported_credential(DELEGATED_ENDPOINT_FORBIDDEN, CredentialType::Delegated)
    }
}

fn delegated_path_class(path: &str) -> String {
    api_v1_path_segments(path)
        .and_then(|segments| segments.first().map(|segment| (*segment).to_string()))
        .unwrap_or_else(|| "unknown".to_string())
}

fn ensure_delegated_claim_consistency(claims: &jwt::Claims) -> Result<(), AppError> {
    if (claims.delegated == Some(true)) != claims.act.is_some() {
        return Err(AppError::Unauthorized(
            "Invalid delegated token claims".to_string(),
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AccessScheme {
    Bearer,
    Dpop,
}

impl AccessScheme {
    pub(crate) fn parse(header: &str) -> Option<(Self, &str)> {
        let (scheme, token) = header.split_once(' ')?;
        match scheme {
            "Bearer" => Some((Self::Bearer, token)),
            "DPoP" => Some((Self::Dpop, token)),
            _ => None,
        }
    }

    pub(crate) fn require_binding(self, claims: &jwt::Claims) -> AppResult<()> {
        if self == Self::Dpop
            && claims
                .cnf
                .as_ref()
                .and_then(|cnf| cnf.jkt.as_ref())
                .is_none()
        {
            return Err(AppError::Unauthorized(
                "DPoP requires a key-bound access token".into(),
            ));
        }
        Ok(())
    }
}

fn request_token(headers: &HeaderMap) -> Option<&str> {
    AccessScheme::parse(headers.get(header::AUTHORIZATION)?.to_str().ok()?).map(|(_, token)| token)
}

#[derive(Clone, Copy)]
pub(crate) struct OAuthConsentRoute;

#[derive(Clone, Copy)]
struct ServiceAccountsExcluded;

#[derive(Clone, Copy)]
struct PersonalAccessTokenOnly;

fn relay_execution_route(method: &Method, path: &str) -> bool {
    if path_matches_prefix(path, "/api/v1/proxy") || path_matches_prefix(path, "/api/v1/llm") {
        return true;
    }
    let Some(segments) = api_v1_path_segments(path) else {
        return false;
    };
    matches!(
        (method, segments.as_slice()),
        (
            &Method::GET,
            ["approvals", "requests", _, "status"]
                | ["approvals", "exact-service", "requests", _, "status"]
        ) | (
            &Method::POST,
            ["approvals", "exact-service", "requests"]
                | ["approvals", "exact-service", "requests", _, "redeem"]
        )
    )
}

pub(crate) async fn validate_dpop_bound_access(
    parts: &Parts,
    state: &AppState,
    expected_jkt: &str,
) -> Result<(), AppError> {
    let proof = parts
        .headers
        .get("dpop")
        .ok_or_else(|| AppError::Unauthorized("DPoP proof required".to_string()))?
        .to_str()
        .map_err(|_| AppError::Unauthorized("invalid DPoP proof".to_string()))?;
    let proof_jkt = crate::crypto::dpop::validate_configured_proof(
        proof,
        parts.method.as_str(),
        parts
            .extensions
            .get::<OriginalUri>()
            .map_or_else(|| parts.uri.path(), |uri| uri.path()),
        &state.config,
        &state.db,
    )
    .await?;
    if proof_jkt != expected_jkt {
        return Err(AppError::Unauthorized("DPoP cnf mismatch".to_string()));
    }
    Ok(())
}

pub(crate) fn validate_mtls_bound_access(
    parts: &Parts,
    state: &AppState,
    expected_x5t: &str,
) -> Result<(), AppError> {
    let header_name = state
        .config
        .mtls_client_cert_header
        .as_deref()
        .filter(|header| !header.trim().is_empty())
        .ok_or_else(|| {
            AppError::Unauthorized(
                "mTLS binding required but server has no cert header configured".to_string(),
            )
        })?;
    let cert_header = parts
        .headers
        .get(header_name)
        .ok_or_else(|| {
            AppError::Unauthorized("mTLS binding required: missing cert header".to_string())
        })?
        .to_str()
        .map_err(|_| AppError::Unauthorized("invalid mTLS client certificate".to_string()))?;
    let presented = crate::crypto::mtls::cert_thumbprint_from_header(cert_header)?;
    if presented != expected_x5t {
        return Err(AppError::Unauthorized(
            "mTLS cert thumbprint mismatch".to_string(),
        ));
    }
    Ok(())
}

/// Construct identical execution authority for HTTP API keys and server-bound
/// machine jobs. Callers authenticate the credential or durable job first.
pub(crate) async fn api_key_auth_user(
    db: &mongodb::Database,
    key: &crate::models::api_key::ApiKey,
    credential_id: Option<String>,
    ip_address: Option<String>,
    user_agent: Option<String>,
) -> Result<AuthUser, AppError> {
    // ID-based reloads have not passed through raw credential validation.
    crate::services::key_service::client_keys::require_current(db, key).await?;
    authenticated_key_user(db, key, credential_id, ip_address, user_agent).await
}

async fn authenticated_key_user(
    db: &mongodb::Database,
    key: &crate::models::api_key::ApiKey,
    credential_id: Option<String>,
    ip_address: Option<String>,
    user_agent: Option<String>,
) -> Result<AuthUser, AppError> {
    api_key_auth_user_inner(
        db,
        key,
        credential_id,
        ip_address,
        user_agent,
        false,
        ThreadCheck::Current,
    )
    .await
}

/// Server-only authentication for one leased watch. Never reachable from a
/// bearer/header; it does not grant a synthetic turn or ordinary execution.
pub(crate) async fn api_key_auth_user_for_watch(
    db: &mongodb::Database,
    key: &crate::models::api_key::ApiKey,
    watch: &crate::models::async_service_operation::AsyncServiceOperation,
) -> Result<AuthUser, AppError> {
    crate::services::key_service::client_keys::require_current(db, key).await?;
    let shared_resume = if let Some(binding) = &watch.shared_execution {
        if binding.actor != watch.user_id
            || binding.agent != watch.agent_id
            || binding.conversation != watch.conversation_id
            || binding.key != watch.api_key_id
            || binding.turn != watch.turn_id
            || binding.connection != watch.service_id
            || key.id != binding.key
            || key.user_id != binding.actor
            || !crate::services::async_service_operation::owns_lease(db, watch).await?
        {
            return Err(AppError::AssistantTurnRequired);
        }
        crate::services::shared_agent_transport::revalidate_watch(db, watch).await?;
        true
    } else {
        false
    };
    let mut auth = api_key_auth_user_inner(
        db,
        key,
        None,
        None,
        None,
        shared_resume,
        watch
            .workspace_run_id
            .as_ref()
            .map_or(ThreadCheck::Current, |_| ThreadCheck::Workspace(watch)),
    )
    .await?;
    if watch.execution_task.is_some() {
        crate::services::execution_permission_dispatch::descendants::attach(
            &mut auth,
            crate::services::execution_permission_dispatch::descendants::Descendant::Watch(
                Box::new(watch.clone()),
            ),
        )?;
    } else {
        crate::services::execution_permission_dispatch::exclude(&mut auth);
    }
    Ok(auth)
}

/// Only voice's exact private-thread loader can use an idle key. This never
/// enters the HTTP/MCP authentication paths or supplies a live turn.
pub(crate) async fn api_key_auth_user_for_voice(
    db: &mongodb::Database,
    thread: &crate::models::assistant_conversation::AssistantConversation,
) -> Result<AuthUser, AppError> {
    if thread.shared_agent_thread {
        crate::services::shared_agent_transport::require_ready(db).await?;
    }
    let key = crate::services::key_service::get_api_key(
        db,
        &thread.user_id,
        &thread.credential_api_key_id,
    )
    .await?;
    let mut auth = api_key_auth_user_inner(
        db,
        &key,
        None,
        None,
        None,
        thread.shared_agent_thread,
        ThreadCheck::Current,
    )
    .await?;
    crate::services::execution_permission_dispatch::exclude(&mut auth);
    if auth.assistant_chat.as_ref().is_none_or(|chat| {
        chat.conversation_id != thread.id || chat.user_id != thread.user_id || chat.guest
    }) {
        return Err(AppError::AssistantTurnRequired);
    }
    Ok(auth)
}

enum ThreadCheck<'a> {
    Current,
    Workspace(&'a crate::models::async_service_operation::AsyncServiceOperation),
    ExecutionRevalidation(i64),
}

/// Re-authenticate the live key and check the version that entered the service
/// request against the same thread. Recording last_used_at also bumps the
/// version, so a successful current-key check alone cannot prove both.
pub(crate) async fn api_key_auth_user_for_execution_revalidation(
    db: &mongodb::Database,
    key: &crate::models::api_key::ApiKey,
    original_version: i64,
) -> Result<AuthUser, AppError> {
    api_key_auth_user_inner(
        db,
        key,
        None,
        None,
        None,
        false,
        ThreadCheck::ExecutionRevalidation(original_version),
    )
    .await
}

async fn api_key_auth_user_inner(
    db: &mongodb::Database,
    key: &crate::models::api_key::ApiKey,
    credential_id: Option<String>,
    ip_address: Option<String>,
    user_agent: Option<String>,
    shared_resume: bool,
    thread_check: ThreadCheck<'_>,
) -> Result<AuthUser, AppError> {
    crate::services::key_service::require_ordinary_purpose(key.purpose)?;
    if !key.is_active || key.expires_at.is_some_and(|at| at <= chrono::Utc::now()) {
        return Err(AppError::Unauthorized(
            "API key is inactive or expired".into(),
        ));
    }
    let user_id = Uuid::parse_str(&key.user_id)
        .map_err(|_| AppError::Internal("Invalid user_id in API key".into()))?;
    let user = db
        .collection::<User>(USERS)
        .find_one(doc! { "_id": &key.user_id })
        .await?;
    if !user.as_ref().is_some_and(|user| user.is_active) {
        return Err(AppError::Unauthorized("User account is inactive".into()));
    }
    // A personal watch resolves its exact private thread below. The normal
    // workspace lookup requires a live foreground turn.
    let workspace_watch = match thread_check {
        ThreadCheck::Workspace(watch) => Some(watch),
        _ => None,
    };
    let org_agent_access = if workspace_watch.is_some() {
        None
    } else {
        crate::services::org_agent_service::resolve_credential_access(db, key).await?
    };
    crate::services::org_group_service::validate_key(db, key, org_agent_access.as_ref()).await?;
    let (allow_all_nodes, allowed_node_ids) =
        crate::services::org_agent_service::key_nodes(db, key, org_agent_access.as_deref()).await?;
    // Channel agent keys share the historical platform label but have no row
    // in assistant_agent_credentials, so this lookup cleanly distinguishes
    // them from real per-thread conversation credentials. The ordinary-key
    // path does not read this collection.
    let mut assistant_chat = if let Some(watch) = workspace_watch {
        if !is_assistant_conversation_key_candidate(key)
            || !user.as_ref().is_some_and(|u| u.user_type.is_person())
        {
            return Err(AppError::AssistantTurnRequired);
        }
        Some(std::sync::Arc::new(
            Box::pin(
                crate::services::assistant_acknowledgement_service::workspace_watch_chat(
                    db, key, watch,
                ),
            )
            .await?,
        ))
    } else if is_assistant_conversation_key_candidate(key) {
        use crate::services::assistant_acknowledgement_service as acks;
        match thread_check {
            ThreadCheck::ExecutionRevalidation(original) if org_agent_access.is_none() => {
                Box::pin(acks::chat_for_model_revalidation(db, key, original)).await
            }
            _ => acks::chat_for_authenticated_key(db, key, org_agent_access.as_ref()).await,
        }
        .map_err(|error| {
            // An unavailable live turn lookup is not credential revocation.
            // Preserve the retryable authority distinction for every caller,
            // including Ornn's purpose-limited membership callback.
            if matches!(error, AppError::AssistantTurnRequired) {
                error
            } else if error.status_code().is_server_error() {
                AppError::OAuthAuthorityUnavailable
            } else {
                AppError::Unauthorized("Invalid authentication credentials".to_string())
            }
        })?
        .map(std::sync::Arc::new)
    } else {
        None
    };
    if org_agent_access
        .as_ref()
        .is_some_and(|a| a.workspace().is_some())
        && assistant_chat.as_ref().is_none_or(|c| {
            !c.turn_live
                || c.turn_stopped
                || c.org_agent_access
                    .as_ref()
                    .is_none_or(|a| a.workspace().is_none())
        })
    {
        return Err(AppError::AssistantTurnRequired);
    }
    if !shared_resume
        && org_agent_access
            .as_ref()
            .is_some_and(|a| a.shared().is_some())
        && assistant_chat
            .as_ref()
            .is_none_or(|c| !c.turn_live || c.turn_stopped)
    {
        return Err(AppError::AssistantTurnRequired);
    }
    let marker = user
        .as_ref()
        .filter(|u| {
            u.user_type.is_person()
                && matches!(
                    key.purpose,
                    crate::models::api_key::ApiKeyPurpose::General
                        | crate::models::api_key::ApiKeyPurpose::PermissionBound
                )
        })
        .filter(|u| {
            crate::services::execution_permission_enrollment::snapshot::candidate(db, u, &[])
        })
        .map(|_| 1);
    let execution_permission =
        crate::services::execution_permission_dispatch::RequestContext::enrolled(
            marker.or_else(|| {
                assistant_chat
                    .as_ref()
                    .and_then(|c| c.execution_task.as_ref())
                    .map(|_| 1)
            }),
            &key.user_id,
            &key.id,
            assistant_chat.as_deref(),
        );
    if let Some(context) = &execution_permission {
        context.bind_key(key, credential_id.as_deref());
    }
    if let Some(chat) = assistant_chat.as_mut() {
        std::sync::Arc::make_mut(chat).execution_permission = execution_permission.clone();
    }
    Ok(AuthUser {
        execution_enrolled: marker == Some(1),
        execution_permission,
        mfa_assured: false,
        mfa_enabled: None,
        user_id,
        session_id: None,
        scope: key.scopes.clone(),
        acting_client_id: None,
        oauth_client_id: None,
        token_jti: None,
        oauth_lineage: None,
        approval_owner_user_id: None,
        auth_method: AuthMethod::ApiKey,
        allow_all_services: key.allow_all_services,
        allow_all_nodes,
        allowed_service_ids:
            crate::services::key_service::effective_allowed_service_ids_with_access(
                db,
                key,
                org_agent_access.as_deref(),
            )
            .await?,
        org_agent_access: org_agent_access.clone(),
        assistant_group_id: key.assistant_group_id.clone(),
        assistant_agent_owner_id: key.assistant_agent_owner_id.clone(),
        assistant_operation_scopes: org_agent_access
            .as_ref()
            .and_then(|a| a.shared())
            .map_or_else(
                || key.assistant_operation_scopes.clone(),
                |a| a.operation_scopes(),
            ),
        assistant_turn_fence: assistant_chat
            .as_ref()
            .map(|chat| Box::new(chat.turn_fence())),
        assistant_chat,
        resource_uris: None,
        allowed_node_ids,
        api_key_id: Some(key.id.clone()),
        api_key_name: Some(key.name.clone()),
        api_key_credential_id: credential_id,
        api_key_purpose: key.purpose,
        rate_limit_per_second: key.rate_limit_per_second,
        rate_limit_burst: key.rate_limit_burst,
        ip_address,
        user_agent,
    })
}

/// Reconstruct the real execution identity of a persisted external Machine job.
/// The caller must first perform the source/grant/lease transaction fence. This
/// creates no credential and cannot authorize token-forwarding operations.
pub(crate) async fn machine_external_gateway_auth_user(
    db: &mongodb::Database,
    principal: &crate::models::machine_external_grant::ExternalPrincipalRef,
    node_id: &str,
    service_ids: &[String],
) -> AppResult<AuthUser> {
    use crate::models::machine_external_grant::ExternalPrincipalRef;
    let mut auth = match principal {
        ExternalPrincipalRef::ApiKey {
            user_id,
            api_key_id,
            api_key_credential_id,
        } => {
            let key = db
                .collection::<ApiKey>(API_KEYS)
                .find_one(doc! {"_id":api_key_id,"user_id":user_id})
                .await?
                .ok_or(AppError::MachinePermissionRevoked)?;
            // Repeat class checks; a durable job is never a route around a
            // changed key purpose or the Assistant owner-turn branch.
            crate::services::machine_external_grant_service::VerifiedExternalSource::from_verified_api_key(
                &key, api_key_credential_id.as_deref())?;
            let auth =
                api_key_auth_user(db, &key, api_key_credential_id.clone(), None, None).await?;
            if auth.assistant_chat.is_some() {
                return Err(AppError::MachineNotAllowed);
            }
            auth
        }
        ExternalPrincipalRef::OAuth {
            user_id,
            oauth_client_id,
        } => {
            let user = db
                .collection::<User>(USERS)
                .find_one(doc! {"_id":user_id})
                .await?
                .filter(|user| {
                    user.is_active && user.user_type == crate::models::user::UserType::Person
                })
                .ok_or(AppError::MachinePermissionRevoked)?;
            AuthUser {
                execution_enrolled: false,
                execution_permission: None,
                mfa_assured: false,
                mfa_enabled: None,
                user_id: Uuid::parse_str(&user.id).map_err(|_| AppError::MachineNotAllowed)?,
                session_id: None,
                scope: "proxy machine".into(),
                acting_client_id: None,
                oauth_client_id: Some(oauth_client_id.clone()),
                token_jti: None,
                oauth_lineage: None,
                approval_owner_user_id: None,
                auth_method: AuthMethod::AccessToken,
                allow_all_services: false,
                allow_all_nodes: false,
                allowed_service_ids: service_ids.to_vec(),
                allowed_node_ids: vec![node_id.into()],
                org_agent_access: None,
                assistant_agent_owner_id: None,
                assistant_group_id: None,
                assistant_operation_scopes: Default::default(),
                assistant_chat: None,
                assistant_turn_fence: None,
                resource_uris: None,
                api_key_id: None,
                api_key_name: None,
                api_key_credential_id: None,
                api_key_purpose: ApiKeyPurpose::General,
                rate_limit_per_second: None,
                rate_limit_burst: None,
                ip_address: None,
                user_agent: None,
            }
        }
    };
    if !auth.allow_all_nodes && !auth.allowed_node_ids.iter().any(|id| id == node_id) {
        return Err(AppError::MachinePermissionRevoked);
    }
    let effective = service_ids
        .iter()
        .filter(|id| auth.allow_all_services || auth.allowed_service_ids.contains(id))
        .cloned()
        .collect();
    auth.allow_all_nodes = false;
    auth.allowed_node_ids = vec![node_id.into()];
    auth.allow_all_services = false;
    auth.allowed_service_ids = effective;
    crate::services::execution_permission_dispatch::exclude(&mut auth);
    Ok(auth)
}

/// Conversation credentials have a durable assistant platform plus one of the
/// authority markers written by credential provisioning. This keeps ordinary
/// keys on the zero-read path even if a legacy row happens to reuse the
/// platform label.
pub(crate) fn is_assistant_conversation_key_candidate(
    key: &crate::models::api_key::ApiKey,
) -> bool {
    key.platform.as_deref()
        == Some(crate::services::assistant_agent_credential_service::ASSISTANT_PLATFORM)
        && (key.assistant_agent_owner_id.is_some()
            || key.assistant_group_id.is_some()
            || key.allow_auto_connected_services)
}

#[derive(Clone, Copy)]
pub(crate) struct AccountManagementRoute;

// The client resolves connections and verifies key metadata before and
// after issuing a key. The handlers enforce ownership for personal keys.
fn caller_management_allowed(parts: &Parts) -> bool {
    let path = parts
        .extensions
        .get::<OriginalUri>()
        .map_or_else(|| parts.uri.path(), |uri| uri.path());
    let key_detail = path
        .strip_prefix("/api/v1/api-keys/")
        .is_some_and(|id| Uuid::parse_str(id).is_ok());
    match parts.method {
        Method::GET => {
            key_detail
                || matches!(
                    path,
                    "/api/v1/services"
                        | "/api/v1/user-services"
                        | "/api/v1/api-keys"
                        | "/api/v1/catalog"
                )
        }
        Method::POST => matches!(path, "/api/v1/api-keys" | "/api/v1/api-keys/scope-plan"),
        Method::DELETE => key_detail,
        _ => false,
    }
}

async fn check_app_management(state: &AppState, parts: &Parts, client_id: &str) -> AppResult<()> {
    if parts.extensions.get::<AccountManagementRoute>().is_none() {
        return Ok(());
    }
    let route = parts
        .extensions
        .get::<axum::extract::MatchedPath>()
        .map_or("<unmatched>", axum::extract::MatchedPath::as_str);
    if parts.method == Method::GET
        && matches!(
            route,
            "/api/v1/channel-bots" | "/api/v1/channel-conversations"
        )
    {
        return Ok(());
    }
    enforce_app_management(state, client_id, &parts.method, route).await
}

pub(crate) async fn enforce_app_management(
    state: &AppState,
    client_id: &str,
    method: &Method,
    route: &str,
) -> AppResult<()> {
    state
        .app_management_observations
        .record(&state.shutdown, client_id, method, route);
    if crate::services::feature_flag_service::app_token_management_enforced(&state.db).await? {
        return Err(AppError::unsupported_credential(
            "A first-party human account session is required",
            CredentialType::OauthClient,
        ));
    }
    Ok(())
}

/// Requests for account details can consume the user read by the credential verifier.
pub struct ProfileAccount(pub User);

impl ProfileAccount {
    pub(crate) async fn load(state: &AppState, auth: &AuthUser) -> Result<Self, AppError> {
        state
            .db
            .collection::<User>(USERS)
            .find_one(doc! {"_id":auth.user_id.to_string()})
            .await?
            .map(Self)
            .ok_or_else(|| AppError::NotFound("User not found".into()))
    }
}

impl FromRequestParts<AppState> for ProfileAccount {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let mut account = None;
        let auth = AuthUser::authenticate(parts, state, Some(&mut account)).await?;
        match account {
            Some(user) => Ok(Self(user)),
            None => Self::load(state, &auth).await,
        }
    }
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = AppError;

    /// Extract the authenticated user from the request.
    ///
    /// Checks in order:
    /// 1. Authorization header (Bearer token)
    /// 2. Session cookie
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        use super::request_trace::{Phase, PhaseTimer};
        let _timer = PhaseTimer::start(Phase::Authentication);
        if parts.method == axum::http::Method::POST
            && super::request_trace::route_label(&parts.extensions)
                == "/api/v1/assistant/nyxagent/turns"
        {
            return crate::services::job_health::mongo::scope(async {
                let started = tokio::time::Instant::now();
                let user = Self::authenticate(parts, state, None).await?;
                state.jobs.assistant.turn_auth.observe(started.elapsed());
                state
                    .jobs
                    .mongodb
                    .phases
                    .turn_auth
                    .observe(crate::services::job_health::mongo::Usage::current());
                Ok(user)
            })
            .await;
        }
        Self::authenticate(parts, state, None).await
    }
}

impl AuthUser {
    /// Use the normal personal key route's token checks. No cookies, headers
    /// from the calling app, or Agent Key fallback belong to the body token.
    pub(crate) async fn personal_key_token(state: &AppState, token: &str) -> AppResult<Self> {
        let mut request = axum::http::Request::post("/api/v1/api-keys")
            .extension(AccountManagementRoute)
            .extension(ServiceAccountsExcluded)
            .extension(PersonalAccessTokenOnly)
            .body(())
            .map_err(|_| AppError::Internal("Could not prepare token check".into()))?;
        let mut authorization = header::HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| AppError::Unauthorized("Invalid access token".into()))?;
        authorization.set_sensitive(true);
        request
            .headers_mut()
            .insert(header::AUTHORIZATION, authorization);
        let (mut parts, _) = request.into_parts();
        let auth = Box::pin(Self::from_request_parts(&mut parts, state)).await?;
        if auth.auth_method != AuthMethod::AccessToken {
            return Err(AppError::Unauthorized(
                "Personal access token required".into(),
            ));
        }
        auth.ensure_write_scope()?;
        Ok(auth)
    }

    async fn authenticate(
        parts: &mut Parts,
        state: &AppState,
        account: Option<&mut Option<User>>,
    ) -> Result<Self, AppError> {
        let authenticated = async {
            let request_ip = super::rate_limit::AuditIp::from_transport(&parts.headers, &parts.extensions, state).0;
            let request_ua = extract_request_user_agent(parts);
            // Nested routers strip their mount prefixes from `parts.uri`.
            // Route authorization must use Axum's original request target.
            let request_path = parts
                .extensions
                .get::<OriginalUri>()
                .map_or_else(|| parts.uri.path(), |uri| uri.path());
            // Try Bearer token first
            if let Some(auth_header) = parts.headers.get("authorization") {
                let auth_str = auth_header.to_str().map_err(|_| {
                    AppError::Unauthorized("Invalid authorization header".to_string())
                })?;

                if let Some((scheme, token)) = AccessScheme::parse(auth_str) {
                    let personal_token = parts.extensions.get::<PersonalAccessTokenOnly>().is_some();
                    let allow_api_key_fallback = scheme == AccessScheme::Bearer && !personal_token;
                    // Try JWT verification first. If it fails for a reason
                    // other than expiry, fall back to API-key validation so
                    // that OpenAI-compatible clients (which send API keys as
                    // `Authorization: Bearer <key>`) work against the LLM
                    // gateway and proxy routes.
                    let claims = match jwt::verify_token(&state.jwt_keys, &state.config, token) {
                        Ok(claims) => claims,
                        Err(AppError::TokenExpired) => return Err(AppError::TokenExpired),
                        Err(jwt_err) => {
                            if !allow_api_key_fallback {
                                return Err(jwt_err);
                            }
                            match crate::services::key_service::validate_api_key_for_channel(
                                &state.db, token, exact_channel_reply_path(&parts.method, request_path),
                            )
                                .await
                            {
                                Ok((_api_user_id_str, api_key, credential_id)) => {
                                    let permission_readback = permission_key_execution_readback(&api_key, &parts.method, request_path);
                                    if !permission_readback {ensure_api_key_purpose_route(&api_key, request_path)?;}
                                    let auth_user = authenticated_key_user(
                                        &state.db, &api_key, credential_id,
                                        request_ip.clone(), request_ua.clone(),
                                    ).await?;
                                    if permission_readback && auth_user.execution_permission.is_none() {
                                        return Err(AppError::NotFound("Execution request unavailable".into()));
                                    }
                                    auth_user
                                        .ensure_conversation_key_route_if_enabled_with_method(
                                            &state.db,
                                            &parts.method,
                                            request_path,
                                        )
                                        .await?;
                                    auth_user.ensure_management_write_scope(
                                        &parts.method,
                                        request_path,
                                    )?;
                                    return Ok(auth_user);
                                }
                                Err(_) => return Err(jwt_err),
                            }
                        }
                    };

                    // Every NyxID delegated-token mint sets both RFC 8693
                    // `act` and `delegated: true`. Reject either half by itself
                    // after signature verification so the middleware's
                    // unverified delegated peek cannot disagree with the
                    // authoritative classifier below.
                    ensure_delegated_claim_consistency(&claims)?;

                    if personal_token && (claims.act.is_some() || claims.relay == Some(true) || claims.sa == Some(true)) {
                        return Err(AppError::Unauthorized("Personal access token required".into()));
                    }
                    if claims.token_type != "access" {
                        return Err(AppError::Unauthorized("Expected access token".to_string()));
                    }

                    scheme.require_binding(&claims)?;
                    if claims.relay == Some(true) && !relay_execution_route(&parts.method, request_path) {
                        return Err(AppError::unsupported_credential("Relay tokens cannot access this endpoint", CredentialType::Relay));
                    }
                    if claims.sa == Some(true) && parts.extensions.get::<ServiceAccountsExcluded>().is_some() {
                        return Err(AppError::unsupported_credential("Service accounts cannot access this endpoint", CredentialType::ServiceAccount));
                    }

                    if let Some(claims_jkt) = claims.cnf.as_ref().and_then(|c| c.jkt.as_deref()) {
                        validate_dpop_bound_access(parts, state, claims_jkt).await?;
                    }
                    if let Some(claims_x5t) =
                        claims.cnf.as_ref().and_then(|c| c.x5t_s256.as_deref())
                    {
                        validate_mtls_bound_access(parts, state, claims_x5t)?;
                    }

                    if claims.cnf.is_some() {
                        parts.extensions.insert(SenderConstrainedToken);
                    }

                    // Check if this is a service account token
                    if claims.sa == Some(true) {
                        let sa_id = claims.sub.clone();

                        // Verify the service account exists and is active
                        let sa = state
                            .db
                            .collection::<ServiceAccount>(SERVICE_ACCOUNTS)
                            .find_one(doc! { "_id": &sa_id, "is_active": true })
                            .await
                            .map_err(|e| AppError::Internal(format!("SA lookup failed: {e}")))?
                            .ok_or_else(|| {
                                AppError::Unauthorized(
                                    "Service account is inactive or not found".to_string(),
                                )
                            })?;

                        // Check token revocation
                        let token_record = state
                            .db
                            .collection::<ServiceAccountToken>(SA_TOKENS)
                            .find_one(doc! { "jti": &claims.jti })
                            .await
                            .map_err(|e| {
                                AppError::Internal(format!("SA token lookup failed: {e}"))
                            })?;

                        let record = token_record.ok_or_else(|| {
                            AppError::Unauthorized("Service account token not found".into())
                        })?;
                        crate::services::service_account_service::validate_token_record(
                            &sa, &claims, &record,
                        )?;
                        let request_path = parts
                            .extensions
                            .get::<OriginalUri>()
                            .map_or_else(|| parts.uri.path(), |uri| uri.path());
                        if sa.purpose == crate::models::service_account::ServiceAccountPurpose::CatalogEditor {
                            ensure_catalog_editor_route(
                                &state.db, &sa, &claims.scope, &parts.method, request_path,
                                is_websocket_upgrade(&parts.headers),
                            ).await?;
                        } else {
                            ensure_service_account_purpose_route(
                                &sa,
                                &claims.scope,
                                &parts.method,
                                request_path,
                                is_websocket_upgrade(&parts.headers),
                            )?;
                        }

                        let sa_uuid = Uuid::parse_str(&sa_id).map_err(|_| {
                            AppError::Unauthorized("Invalid service account ID".to_string())
                        })?;

                        return Ok(AuthUser {
                            execution_enrolled: false,
                            execution_permission: None,
                            mfa_assured: false,
                            mfa_enabled: None,
                            org_agent_access: None,
                            assistant_group_id: None,
                            assistant_agent_owner_id: None,
                            assistant_operation_scopes: Default::default(),
        assistant_turn_fence: None,
        assistant_chat: None,
                            user_id: sa_uuid,
                            session_id: None,
                            scope: claims.scope.clone(),
                            acting_client_id: None,
                            oauth_client_id: None,
                            token_jti: Some(claims.jti.clone()),
                            oauth_lineage: None,
                            approval_owner_user_id: Some(sa.effective_owner_user_id().to_string()),
                            auth_method: AuthMethod::ServiceAccount,
                            allow_all_services: true,
                            allow_all_nodes: true,
                            allowed_service_ids: vec![],
                            resource_uris: None,
                            allowed_node_ids: vec![],
                            api_key_id: None,
                            api_key_name: None,
                            api_key_credential_id: None,
                            api_key_purpose: ApiKeyPurpose::General,
                            rate_limit_per_second: None,
                            rate_limit_burst: None,
                            ip_address: request_ip.clone(),
                            user_agent: request_ua.clone(),
                        });
                    }

                    let user_id = Uuid::parse_str(&claims.sub)
                        .map_err(|_| AppError::Unauthorized("Invalid token subject".to_string()))?;

                    let user_id_str = user_id.to_string();
                    let access = crate::services::oauth_token_authority_service::validate_access(&state.db, &claims).await?;
                    if crate::services::oauth_broker_service::caller::binding_hash(&claims.jti).is_some()
                        && parts.extensions.get::<AccountManagementRoute>().is_some() {
                        if !caller_management_allowed(parts) {
                            return Err(AppError::Forbidden("Caller access cannot manage the account".into()))
                        }
                    } else if let Some(client_id) = access.unflagged_client_id.as_deref() {
                        check_app_management(state, parts, client_id).await?;
                    }

                    // Verify the user account is still active
                    let user_model = match access.user {
                        Some(user) if user.id == user_id_str => Some(user),
                        _ => state.db.collection::<User>(USERS).find_one(doc! {"_id": &user_id_str})
                            .await.map_err(|e| AppError::Internal(format!("User lookup failed: {e}")))?,
                    };

                    let user = match user_model {
                        Some(u) if u.is_active => u,
                        _ => {
                            return Err(AppError::Unauthorized(
                                "User account is inactive".to_string(),
                            ));
                        }
                    };

                    let auth_method = if claims.act.is_some() {
                        AuthMethod::Delegated
                    } else if claims.relay == Some(true) {
                        AuthMethod::Relay
                    } else {
                        AuthMethod::AccessToken
                    };

                    let first_party_session = auth_method == AuthMethod::AccessToken
                        && claims.client_id.is_none();

                    if auth_method == AuthMethod::Delegated {
                        if crate::services::catalog_delegation_service::scope_has_catalog_read(
                            &claims.scope,
                        ) {
                            crate::services::catalog_delegation_service::validate_live_grant(
                                &state.db,
                                &state.config,
                                &claims,
                            )
                            .await?;
                        }
                        let request_path = parts
                            .extensions
                            .get::<OriginalUri>()
                            .map_or_else(|| parts.uri.path(), |uri| uri.path());
                        if !delegated_request_allowed(
                            &parts.method,
                            request_path,
                            &parts.headers,
                            &claims.scope,
                        ) {
                            return Err(delegated_denial(&parts.method, request_path, &parts.headers));
                        }

                        if !is_delegated_native_path(request_path) {
                            let acting = claims
                                .act
                                .as_ref()
                                .expect("consistent delegated claims include act")
                                .sub
                                .as_str();
                            let path_class = delegated_path_class(request_path);
                            tracing::info!(
                                user_id = %user_id,
                                acting = %acting,
                                method = %parts.method,
                                path_class = %path_class,
                                outcome = "accepted",
                                "delegated_account_read"
                            );
                        }
                    }

                    // For relay tokens, verify the originating agent key is still
                    // active. Relay tokens are stateless JWTs that leave NyxID's
                    // trust boundary (shipped to a client callback URL); this DB
                    // check is the revocation lever the relay branch previously
                    // lacked, so deleting/deactivating the agent key immediately
                    // kills its relay tokens (matching the ApiKey path).
                    let relay_key = if auth_method == AuthMethod::Relay {
                        let key = ensure_relay_agent_key_active(&state.db, &claims).await?;
                        crate::services::org_agent_service::validate_key(&state.db, &key.user_id, key.assistant_agent_owner_id.as_deref()).await?;
                        if key.assistant_agent_owner_id.as_deref().is_some_and(|owner| owner != key.user_id) {
                            return Err(AppError::Forbidden("Organization agents do not support channel relay tokens".into()));
                        }
                        Some(key)
                    } else { None };
                    let assistant_operation_scopes = relay_key.as_ref().map(|k| k.assistant_operation_scopes.clone()).unwrap_or_default();
                    let assistant_agent_owner_id = relay_key.as_ref().and_then(|k| k.assistant_agent_owner_id.clone());

                    // Relay tokens inherit the originating agent key's scope.
                    // OAuth access tokens, including delegated tokens, carry
                    // optional resource/service restrictions in JWT claims;
                    // absent claims are legacy allow-all.
                    let (
                        allow_all_services,
                        allow_all_nodes,
                        allowed_service_ids,
                        allowed_node_ids,
                        api_key_id,
                        api_key_name,
                    ) = if auth_method == AuthMethod::Relay {
                        let (claim_all, claim_nodes_all, claim_ids, claim_nodes, key_id, key_name) =
                            relay_scope_from_claims(&claims);
                        // The token's snapshot can only narrow the live parent:
                        // a grant removed from the key stops working at once.
                        let key = relay_key.as_ref().ok_or_else(|| {
                            AppError::Unauthorized("Relay token's agent key is unavailable".into())
                        })?;
                        let key_ids = crate::services::key_service::effective_allowed_service_ids_with_access(
                            &state.db, key, None,
                        )
                        .await?;
                        let (all_services, service_ids) =
                            intersect_allowlists(claim_all, claim_ids, key.allow_all_services, key_ids);
                        let (all_nodes, node_ids) = intersect_allowlists(
                            claim_nodes_all,
                            claim_nodes,
                            key.allow_all_nodes,
                            key.allowed_node_ids.clone(),
                        );
                        (all_services, all_nodes, service_ids, node_ids, key_id, key_name)
                    } else if matches!(auth_method, AuthMethod::AccessToken | AuthMethod::Delegated)
                    {
                        (
                            claims.allow_all_services.unwrap_or(true),
                            claims.allow_all_nodes.unwrap_or(true),
                            claims.allowed_service_ids.clone().unwrap_or_default(),
                            claims.allowed_node_ids.clone().unwrap_or_default(),
                            None,
                            None,
                        )
                    } else {
                        (true, true, vec![], vec![], None, None)
                    };

                    let mut mfa_assured = false;
                    let session_id = if first_party_session {
                        if let Some(id) = claims.sid.as_deref() {
                            let id = Uuid::parse_str(id)
                                .map_err(|_| AppError::Unauthorized("Invalid session".into()))?;
                            let Some(live) = access.session.filter(|s|
                                s.id == id.to_string() && s.user_id == user_id_str && s.expires_at > chrono::Utc::now()
                            ) else {
                                return Err(AppError::Unauthorized(
                                    "Session expired or revoked".into(),
                                ));
                            };
                            if user.mfa_enabled && !crate::services::session_authority::satisfies_mfa(&live) {
                                Box::pin(crate::services::session_authority::reject_unassured(&state.db, &user_id_str, Some(&id.to_string()), "bearer", request_ip.as_deref(), request_ua.as_deref())).await?;
                                return Err(AppError::Unauthorized(
                                    "MFA verification required; sign in again".into(),
                                ));
                            }
                            mfa_assured = live.mfa_assured == Some(true);
                            Some(id)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let assistant_chat = if let Some(key) = relay_key.as_ref()
                        && is_assistant_conversation_key_candidate(key)
                    {
                        crate::services::assistant_acknowledgement_service::chat_for_authenticated_key(
                            &state.db,
                            key,
                            None,
                        )
                        .await?
                        .map(std::sync::Arc::new)
                    } else {
                        None
                    };
                    let oauth_lineage = jwt::authority_lineage(&claims);
                    let auth = AuthUser {
                        execution_enrolled: first_party_session && state.execution_enrollment.candidate(&user, &[]),
                        execution_permission: None,
                        mfa_assured,
                        mfa_enabled: (first_party_session
                            && user.user_type == crate::models::user::UserType::Person)
                            .then_some(user.mfa_enabled),
                        org_agent_access: None,
                        assistant_group_id: None,
                        assistant_agent_owner_id,
                        assistant_operation_scopes,
                        assistant_turn_fence: assistant_chat.as_ref().map(|chat| Box::new(chat.turn_fence())),
                        assistant_chat,
                        user_id,
                        session_id,
                        scope: claims.scope.clone(),
                        acting_client_id: claims.act.map(|a| a.sub),
                        oauth_client_id: claims.client_id.clone(),
                        token_jti: Some(claims.jti.clone()),
                        oauth_lineage,
                        approval_owner_user_id: None,
                        auth_method,
                        allow_all_services,
                        allow_all_nodes,
                        allowed_service_ids,
                        resource_uris: claims.resources.clone(),
                        allowed_node_ids,
                        api_key_id,
                        api_key_name,
                        api_key_credential_id: None,
                        api_key_purpose: ApiKeyPurpose::General,
                        rate_limit_per_second: None,
                        rate_limit_burst: None,
                        ip_address: request_ip.clone(),
                        user_agent: request_ua.clone(),
                    };
                    if let Some(slot) = account {
                        *slot = Some(user);
                    }
                    return Ok(auth);
                }
            }

            // Try session cookie
            let cookie_header = parts
                .headers
                .get("cookie")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");

            let session_token = if state.config.browser_sso.isolated_cookies {
                super::browser_cookies::unique_cookie(&parts.headers, super::browser_cookies::SESSION_COOKIE)
            } else {
                parse_cookie(cookie_header, SESSION_COOKIE_NAME)
            };

            if let Some(token) = session_token {
                let token_hash = crate::services::token_service::browser_session_hash(
                    token, state.config.browser_sso.isolated_cookies,
                );

                let session = state
                    .db
                    .collection::<Session>(SESSIONS)
                    .find_one(crate::services::session_authority::authenticated(doc! { "token_hash": &token_hash, "revoked": false }))
                    .await
                    .map_err(|e| AppError::Internal(format!("Session lookup failed: {e}")))?;

                if session.is_none() {
                    tracing::debug!("Session cookie present but no matching active session in DB");
                }

                match session {
                    Some(sess) if sess.expires_at > chrono::Utc::now()
                        && state.config.browser_sso.cutover_at.is_none_or(|cutover|
                            bson::DateTime::from_chrono(sess.created_at) > cutover
                        ) => {
                        let user_id = Uuid::parse_str(&sess.user_id).map_err(|_| {
                            AppError::Internal("Invalid user_id in session".to_string())
                        })?;
                        let session_id = Uuid::parse_str(&sess.id)
                            .map_err(|_| AppError::Internal("Invalid session id".to_string()))?;

                        // Verify the user account is still active
                        let user_model = state
                            .db
                            .collection::<User>(USERS)
                            .find_one(doc! { "_id": &sess.user_id })
                            .await
                            .map_err(|e| AppError::Internal(format!("User lookup failed: {e}")))?;

                        match user_model {
                            Some(u) if u.is_active => {
                                if u.mfa_enabled && !crate::services::session_authority::satisfies_mfa(&sess) {
                                    Box::pin(crate::services::session_authority::reject_unassured(&state.db, &sess.user_id, Some(&sess.id), "cookie", request_ip.as_deref(), request_ua.as_deref())).await?;
                                    return Err(AppError::Unauthorized(
                                        "MFA verification required; sign in again".into(),
                                    ));
                                }
                                if let Some(binding) = &sess.federation {
                                    crate::services::browser_sso_rp::authorize_session(
                                        state, &sess, binding, &parts.method, request_path,
                                        parts.headers.contains_key(header::UPGRADE),
                                    ).await?;
                                    parts.extensions.insert(
                                        crate::services::browser_sso_rp::FederatedBrowserSession,
                                    );
                                }
                                super::browser_cookies::namespace::authenticated(&parts.extensions, &sess);
                                // Session-based auth uses an empty scope string.
                                // RBAC-scoped claims (roles, groups) are only
                                // included in OAuth tokens that explicitly request
                                // those scopes. Session users can retrieve RBAC
                                // data via the /oauth/userinfo endpoint instead.
                                let auth = AuthUser {
                                    execution_enrolled: state.execution_enrollment.candidate(&u, &[]),
                                    execution_permission: None,
                                    mfa_assured: sess.mfa_assured == Some(true),
                                    mfa_enabled: (u.user_type == crate::models::user::UserType::Person)
                                        .then_some(u.mfa_enabled),
                                    org_agent_access: None,
                                    assistant_group_id: None,
                                    assistant_agent_owner_id: None,
                                    assistant_operation_scopes: Default::default(),
        assistant_turn_fence: None,
        assistant_chat: None,
                                    user_id,
                                    session_id: Some(session_id),
                                    scope: String::new(),
                                    acting_client_id: None,
                                    oauth_client_id: None,
                                    token_jti: None,
                                    oauth_lineage: None,
                                    approval_owner_user_id: None,
                                    auth_method: AuthMethod::Session,
                                    allow_all_services: true,
                                    allow_all_nodes: true,
                                    allowed_service_ids: vec![],
                                    resource_uris: None,
                                    allowed_node_ids: vec![],
                                    api_key_id: None,
                                    api_key_name: None,
                                    api_key_credential_id: None,
                                    api_key_purpose: ApiKeyPurpose::General,
                                    rate_limit_per_second: None,
                                    rate_limit_burst: None,
                                    ip_address: request_ip.clone(),
                                    user_agent: request_ua.clone(),
                                };
                                if let Some(slot) = account {
                                    *slot = Some(u);
                                }
                                return Ok(auth);
                            }
                            _ => {
                                // User not found or inactive -- reject session
                                tracing::warn!(
                                    user_id = %sess.user_id,
                                    "Session auth rejected: user inactive or not found"
                                );
                            }
                        }
                    }
                    Some(sess) => {
                        tracing::debug!(
                            user_id = %sess.user_id,
                            session_id = %sess.id,
                            expires_at = %sess.expires_at,
                            "Session cookie present but session expired in DB"
                        );
                    }
                    None => {}
                }
            }

            // Legacy access-token cookies are no longer accepted for browser auth.
            // We still detect their presence for logging and CSRF hardening while
            // first-party web flows migrate to session-cookie-only auth.
            let access_token = parse_cookie(cookie_header, ACCESS_TOKEN_COOKIE_NAME);

            // Try API key (X-API-Key header)
            if let Some(api_key_header) = parts.headers.get("x-api-key") {
                let api_key = api_key_header
                    .to_str()
                    .map_err(|_| AppError::Unauthorized("Invalid API key header".to_string()))?;

                let (_user_id_str, key, credential_id) =
                    crate::services::key_service::validate_api_key_for_channel(
                        &state.db, api_key, exact_channel_reply_path(&parts.method, request_path),
                    ).await?;
                let permission_readback = permission_key_execution_readback(&key, &parts.method, request_path);
                if !permission_readback {ensure_api_key_purpose_route(&key, request_path)?;}

                let auth_user = authenticated_key_user(
                    &state.db, &key, credential_id, request_ip, request_ua,
                ).await?;
                if permission_readback && auth_user.execution_permission.is_none() {
                    return Err(AppError::NotFound("Execution request unavailable".into()));
                }
                auth_user
                    .ensure_conversation_key_route_if_enabled_with_method(
                        &state.db,
                        &parts.method,
                        request_path,
                    )
                    .await?;
                auth_user.ensure_management_write_scope(&parts.method, request_path)?;
                return Ok(auth_user);
            }

            tracing::debug!(
                has_session_cookie = session_token.is_some(),
                has_access_cookie = access_token.is_some(),
                has_api_key = parts.headers.get("x-api-key").is_some(),
                has_bearer = parts.headers.get("authorization").is_some(),
                "All auth methods exhausted"
            );

            Err(AppError::Unauthorized(
                "No valid authentication credentials provided".to_string(),
            ))
            }.await?;
        let history_path = parts
            .extensions
            .get::<axum::extract::OriginalUri>()
            .map_or_else(|| parts.uri.path(), |original| original.0.path());
        if (parts.method != axum::http::Method::GET && parts.method != axum::http::Method::HEAD
            || history_path.ends_with("/connect/oauth"))
            && !["/api/v1/proxy/", "/api/v1/llm/", "/mcp"]
                .iter()
                .any(|prefix| history_path.starts_with(prefix))
        {
            crate::services::service_history::context::authenticated(&state.db, &authenticated)
                .await?;
        }
        Ok(authenticated)
    }
}

/// Resolve the service/node scope a relay token grants from its embedded
/// agent-key claims: `(allow_all_services, allow_all_nodes,
/// allowed_service_ids, allowed_node_ids, api_key_id, api_key_name)`.
///
/// Shared by the `AuthUser` extractor and the MCP transport so both enforce the
/// SAME agent-key allowlist. Previously the MCP path built its auth context
/// without reading these claims, silently treating relay tokens as unrestricted
/// (`allow_all_*` = true); routing both paths through this helper closes that
/// divergence.
/// Intersect two allow-all/allowlist pairs; either side can only narrow the other.
fn intersect_allowlists(
    left_all: bool,
    left: Vec<String>,
    right_all: bool,
    right: Vec<String>,
) -> (bool, Vec<String>) {
    match (left_all, right_all) {
        (true, true) => (true, Vec::new()),
        (true, false) => (false, right),
        (false, true) => (false, left),
        (false, false) => (
            false,
            left.into_iter().filter(|id| right.contains(id)).collect(),
        ),
    }
}

pub fn relay_scope_from_claims(
    claims: &crate::crypto::jwt::Claims,
) -> (
    bool,
    bool,
    Vec<String>,
    Vec<String>,
    Option<String>,
    Option<String>,
) {
    (
        claims.relay_allow_all_services.unwrap_or(true),
        claims.relay_allow_all_nodes.unwrap_or(true),
        claims.relay_allowed_service_ids.clone().unwrap_or_default(),
        claims.relay_allowed_node_ids.clone().unwrap_or_default(),
        claims.relay_api_key_id.clone(),
        claims.relay_api_key_name.clone(),
    )
}

/// Verify the agent API key a relay token was minted from is still active.
///
/// Relay tokens (`X-NyxID-User-Token`) are stateless JWTs delivered to a
/// client-controlled callback URL and accepted as ordinary bearer auth on the
/// proxy/LLM surfaces. Without this check the token stayed valid for its full
/// TTL even after the agent key was deleted/deactivated (API keys are
/// soft-deleted via `is_active = false`). Requiring a live agent key gives
/// operators a real revocation lever and fails closed if the id is absent.
pub async fn ensure_relay_agent_key_active(
    db: &mongodb::Database,
    claims: &crate::crypto::jwt::Claims,
) -> Result<ApiKey, AppError> {
    use crate::services::channel_guest_access::relay::RetainedRelayKey;
    let api_key_id = claims.relay_api_key_id.as_deref().ok_or_else(|| {
        AppError::Unauthorized("Relay token is missing its agent key binding".to_string())
    })?;

    let key = db
        .collection::<RetainedRelayKey>(API_KEYS)
        .find_one(doc! { "_id": api_key_id, "is_active": true })
        .await
        .map_err(|e| AppError::Internal(format!("Relay agent key lookup failed: {e}")))?
        .ok_or_else(|| {
            AppError::Unauthorized("Relay token's agent key is inactive or revoked".to_string())
        })?;
    crate::services::key_service::require_ordinary_purpose(key.key.purpose)?;
    if crate::services::erasure_admission::is_erasure_accepted(db, &key.key.user_id).await? {
        return Err(AppError::Unauthorized(
            "Relay token's agent key is inactive or revoked".into(),
        ));
    }
    key.require_relay_bearer(db, claims.relay_guest_assignment.as_deref())
        .await?;
    Ok(key.key)
}

/// Middleware that rejects relay access tokens from non-proxy endpoints.
///
/// Relay tokens (`X-NyxID-User-Token`, JWT with `relay: true`) exist so a bot
/// callback recipient can proxy on behalf of the bot owner. They are a
/// first-party bearer credential that crosses NyxID's trust boundary, so they
/// must be usable ONLY on the delegated proxy/LLM surfaces. This middleware is
/// applied to every other `/api/v1` route group so a leaked/replayed relay
/// token cannot reach user, admin, key-management, or session endpoints.
pub async fn reject_relay_tokens(
    mut request: axum::http::Request<axum::body::Body>,
    next: Next,
) -> Result<impl IntoResponse, AppError> {
    if routing_hints(&mut request).is_some_and(|h| h.relay) {
        return Err(AppError::unsupported_credential(
            "Relay tokens cannot access this endpoint",
            CredentialType::Relay,
        ));
    }
    Ok(next.run(request).await)
}

// The early rejection layers share one unverified payload parse. AuthUser
// independently verifies the credential and checks live authority.
#[derive(Clone)]
struct RoutingHints {
    authorization: header::HeaderValue,
    relay: bool,
    service_account: bool,
    delegated_scope: Option<String>,
    oauth_client: bool,
}

fn routing_hints(request: &mut axum::http::Request<axum::body::Body>) -> Option<&RoutingHints> {
    let authorization = request.headers().get(header::AUTHORIZATION)?;
    if !request
        .extensions()
        .get::<RoutingHints>()
        .is_some_and(|h| h.authorization == authorization)
    {
        let hints = RoutingHints::parse(authorization.clone(), request_token(request.headers())?)?;
        request.extensions_mut().insert(hints);
    }
    request.extensions().get()
}

impl RoutingHints {
    fn parse(authorization: header::HeaderValue, token: &str) -> Option<Self> {
        let claims = peek_jwt_claims(token)?;
        Some(Self {
            authorization,
            relay: claims["relay"] == true,
            service_account: claims["sa"] == true,
            delegated_scope: (claims["delegated"] == true)
                .then(|| claims["scope"].as_str().unwrap_or_default().to_owned()),
            oauth_client: !claims["client_id"].is_null(),
        })
    }
}

#[cfg(test)]
fn is_relay_request(request: &axum::http::Request<axum::body::Body>) -> bool {
    request_token(request.headers()).is_some_and(is_jwt_relay)
}

/// Peek at the JWT payload (without verifying signature) to check the `relay`
/// field. Mirrors `is_jwt_delegated`: a lightweight early check; a forged token
/// is still rejected later by signature verification in the `AuthUser`
/// extractor.
#[cfg(test)]
fn is_jwt_relay(token: &str) -> bool {
    RoutingHints::parse(header::HeaderValue::from_static("test"), token).is_some_and(|h| h.relay)
}

/// Fail-fast middleware for delegated tokens on management routers.
///
/// This only peeks at unverified claims. The `AuthUser` extractor repeats the
/// decision using verified claims and is the authoritative security boundary.
pub async fn reject_delegated_tokens(
    mut request: axum::http::Request<axum::body::Body>,
    next: Next,
) -> Result<impl IntoResponse, AppError> {
    if let Some(scope) = routing_hints(&mut request).and_then(|h| h.delegated_scope.clone()) {
        let request_path = request
            .extensions()
            .get::<OriginalUri>()
            .map_or_else(|| request.uri().path(), |uri| uri.path());
        if !delegated_request_allowed(request.method(), request_path, request.headers(), &scope) {
            return Err(delegated_denial(
                request.method(),
                request_path,
                request.headers(),
            ));
        }
    }
    Ok(next.run(request).await)
}

/// Peek at the JWT payload (without verifying signature) to check the `delegated` field.
///
/// This is a lightweight check that avoids full JWT verification (which happens
/// later in the `AuthUser` extractor). We only inspect the unverified claims to
/// decide whether to reject early. If the token is forged, the extractor will
/// reject it during signature verification.
#[cfg(test)]
fn is_jwt_delegated(token: &str) -> bool {
    peek_jwt_scope(token).is_some()
}

#[cfg(test)]
fn peek_jwt_scope(token: &str) -> Option<String> {
    RoutingHints::parse(header::HeaderValue::from_static("test"), token)?.delegated_scope
}

fn peek_jwt_claims(token: &str) -> Option<serde_json::Value> {
    let encoded = token.split('.').nth(1)?;

    // Decode the payload (2nd part) from base64url (without padding)
    let payload = match base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded) {
        Ok(bytes) => bytes,
        Err(_) => {
            // Retry with standard padding
            match base64::engine::general_purpose::URL_SAFE.decode(encoded) {
                Ok(bytes) => bytes,
                Err(_) => return None,
            }
        }
    };

    serde_json::from_slice(&payload).ok()
}

/// Middleware that rejects service account tokens from human-only endpoints.
pub async fn reject_service_account_tokens(
    mut request: axum::http::Request<axum::body::Body>,
    next: Next,
) -> Result<impl IntoResponse, AppError> {
    if routing_hints(&mut request).is_some_and(|h| h.service_account) {
        return Err(AppError::unsupported_credential(
            "Service accounts cannot access this endpoint",
            CredentialType::ServiceAccount,
        ));
    }
    request.extensions_mut().insert(ServiceAccountsExcluded);
    Ok(next.run(request).await)
}

/// OAuth applications never inherit the owner's NyxAgent authority. Like the
/// other rejection layers this is deny-only; the handler's verified extractor
/// still authenticates every accepted request, including session revocation.
pub async fn reject_oauth_client_tokens(
    mut request: axum::http::Request<axum::body::Body>,
    next: Next,
) -> Result<impl IntoResponse, AppError> {
    if request
        .uri()
        .path()
        .split('/')
        .any(|part| part == "nyxagent")
        && routing_hints(&mut request).is_some_and(|h| h.oauth_client)
    {
        return Err(AppError::unsupported_credential(
            "A first-party human account session is required",
            CredentialType::OauthClient,
        ));
    }
    Ok(next.run(request).await)
}

/// Middleware that rejects API-key credentials from human-only endpoints.
pub async fn reject_api_key_tokens(
    request: axum::http::Request<axum::body::Body>,
    next: Next,
) -> Result<impl IntoResponse, AppError> {
    if is_api_key_request(request.headers()) {
        return Err(AppError::unsupported_credential(
            "API keys cannot access this endpoint",
            CredentialType::ApiKey,
        ));
    }
    Ok(next.run(request).await)
}

fn is_api_key_request(headers: &HeaderMap) -> bool {
    if headers.contains_key("x-api-key") {
        return true;
    }

    request_token(headers)
        .map(|token| {
            token.starts_with("nyx_")
                || token.starts_with("nyxid_")
                || token.starts_with("nyxid_ag_")
                || token.starts_with("nyxid_sk_")
        })
        .unwrap_or(false)
}

/// Check if the request bears a service account token.
#[cfg(test)]
fn is_service_account_request(request: &axum::http::Request<axum::body::Body>) -> bool {
    request_token(request.headers()).is_some_and(is_jwt_service_account)
}

/// Peek at the JWT payload (without verifying signature) to check the `sa` field.
#[cfg(test)]
fn is_jwt_service_account(token: &str) -> bool {
    RoutingHints::parse(header::HeaderValue::from_static("test"), token)
        .is_some_and(|h| h.service_account)
}

/// Optional identity for browser entry and callback protocols. OAuth consent
/// permits anonymous entry but propagates explicit credential failures.
pub struct OptionalAuthUser(pub Option<AuthUser>);

impl FromRequestParts<AppState> for OptionalAuthUser {
    type Rejection = AppError;

    #[allow(clippy::manual_async_fn)]
    fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> impl std::future::Future<Output = Result<Self, Self::Rejection>> + Send {
        async move {
            let consent = parts.extensions.get::<OAuthConsentRoute>().is_some();
            let explicit = parts.headers.contains_key(header::AUTHORIZATION)
                || parts.headers.contains_key("x-api-key");
            let result = AuthUser::from_request_parts(parts, state).await;
            if consent {
                if let Ok(user) = &result {
                    require_first_party_human(user)?;
                }
                if explicit {
                    return result.map(|user| OptionalAuthUser(Some(user)));
                }
            }
            match result {
                Ok(user) => Ok(OptionalAuthUser(Some(user))),
                Err(AppError::Unauthorized(_)) | Err(AppError::TokenExpired) => {
                    Ok(OptionalAuthUser(None))
                }
                Err(error @ AppError::ApiKeyScopeForbidden(_)) => Err(error),
                Err(error) if consent => Err(error),
                Err(AppError::Forbidden(error))
                | Err(AppError::ForbiddenWithGuidance { message: error, .. }) => {
                    tracing::debug!(%error, "OptionalAuthUser rejected credentials");
                    Ok(OptionalAuthUser(None))
                }
                Err(other) => {
                    tracing::error!("OptionalAuthUser internal error: {other}");
                    Ok(OptionalAuthUser(None))
                }
            }
        }
    }
}

/// Parse a specific cookie value from a Cookie header string.
fn parse_cookie<'a>(cookie_header: &'a str, name: &str) -> Option<&'a str> {
    cookie_header.split(';').find_map(|pair| {
        let pair = pair.trim();
        let (key, value) = pair.split_once('=')?;
        if key.trim() == name {
            Some(value.trim())
        } else {
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_mfa_policy_never_authorizes_derivation() {
        use crate::services::session_authority::require_derived_mfa;
        for method in [
            AuthMethod::Session,
            AuthMethod::AccessToken,
            AuthMethod::ApiKey,
            AuthMethod::ServiceAccount,
            AuthMethod::Delegated,
            AuthMethod::Relay,
        ] {
            let mut auth = test_auth_user(method, "");
            for verified in [false, true] {
                auth.mfa_assured = verified;
                assert_eq!(auth.mfa_enabled, None);
                assert!(matches!(
                    require_derived_mfa(auth.derived_mfa_authority()),
                    Err(AppError::Forbidden(_))
                ));
            }
        }
    }

    #[tokio::test]
    async fn non_human_authentication_has_no_derived_mfa_policy() {
        use crate::services::{service_account_service, session_authority::require_derived_mfa};
        let db =
            crate::test_utils::connect_transaction_test_database("auth_unknown_mfa_policy").await;
        let state = crate::test_utils::test_app_state(db.clone());
        let owner = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(crate::test_utils::test_user(
                &owner,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let raw_key = format!("nyxid_ag_{}", crate::crypto::token::generate_random_token());
        let key =
            delegated_fixture_api_key(&Uuid::new_v4().to_string(), &owner, &hash_token(&raw_key));
        db.collection::<ApiKey>(API_KEYS)
            .insert_one(key)
            .await
            .unwrap();
        let (sa, secret) = service_account_service::create_service_account(
            &db,
            "Derivation policy test",
            None,
            "account:read",
            &[],
            None,
            &owner,
        )
        .await
        .unwrap();
        let sa_token = service_account_service::authenticate_client_credentials(
            &db,
            &state.config,
            &state.jwt_keys,
            &sa.client_id,
            &secret,
            None,
        )
        .await
        .unwrap()
        .access_token;
        let bearer = format!("Bearer {sa_token}");
        for enabled in [false, true] {
            db.collection::<User>(USERS)
                .update_one(
                    doc! {"_id": &owner},
                    doc! {"$set": {"mfa_enabled": enabled}},
                )
                .await
                .unwrap();
            for (name, value, expected) in [
                ("x-api-key", raw_key.as_str(), AuthMethod::ApiKey),
                ("authorization", bearer.as_str(), AuthMethod::ServiceAccount),
            ] {
                let mut parts = request_parts_with_headers(&[(name, value)]);
                let auth = AuthUser::from_request_parts(&mut parts, &state)
                    .await
                    .unwrap();
                assert_eq!(auth.auth_method, expected);
                assert_eq!(auth.mfa_enabled, None);
                assert!(matches!(
                    require_derived_mfa(auth.derived_mfa_authority()),
                    Err(AppError::Forbidden(_))
                ));
            }
            // This identity acts for a person, but did not authenticate as one.
            let auth = crate::handlers::assistant_team::owner_auth(&owner).unwrap();
            assert_eq!(auth.mfa_enabled, None);
            assert!(matches!(
                require_derived_mfa(auth.derived_mfa_authority()),
                Err(AppError::Forbidden(_))
            ));
            assert!(matches!(
                require_derived_mfa(
                    crate::test_utils::test_auth_user(&owner).derived_mfa_authority()
                ),
                Err(AppError::Forbidden(_))
            ));
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn first_party_humans_derive_with_live_policy_without_extra_user_reads() {
        use crate::services::{session_authority::require_derived_mfa, token_service};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let reads = Arc::new(AtomicUsize::new(0));
        let recorded = reads.clone();
        let handler = EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event
                && event.command.get_str("find").ok() == Some(USERS)
            {
                recorded.fetch_add(1, Ordering::SeqCst);
            }
        });
        let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
            "auth_known_mfa_policy",
            handler,
        )
        .await;
        let state = crate::test_utils::test_app_state(db.clone());
        let owner = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(crate::test_utils::test_user(
                &owner,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let tokens = token_service::create_session_and_issue_tokens(
            &db,
            &state.config,
            &state.jwt_keys,
            &owner,
            None,
            None,
        )
        .await
        .unwrap();
        let cookie = format!(
            "nyx_session={}",
            crate::crypto::token::generate_random_token()
        );
        let cookie_token = cookie.strip_prefix("nyx_session=").unwrap();
        let bearer = format!("Bearer {}", tokens.access_token);
        for (enabled, verified, allowed) in [
            (false, false, true),
            (true, true, true),
            (true, false, false),
        ] {
            db.collection::<User>(USERS)
                .update_one(
                    doc! {"_id": &owner},
                    doc! {"$set": {"mfa_enabled": enabled}},
                )
                .await
                .unwrap();
            db.collection::<Session>(SESSIONS)
                .update_one(
                    doc! {"_id": &tokens.session_id},
                    doc! {"$set": {
                    "token_hash": hash_token(cookie_token), "mfa_assured": verified,
                    "mfa_exemption": "mobile_rollout"}},
                )
                .await
                .unwrap();
            for (name, value, expected) in [
                ("cookie", cookie.as_str(), AuthMethod::Session),
                ("authorization", bearer.as_str(), AuthMethod::AccessToken),
            ] {
                let mut parts = request_parts_with_headers(&[(name, value)]);
                reads.store(0, Ordering::SeqCst);
                let auth = AuthUser::from_request_parts(&mut parts, &state)
                    .await
                    .unwrap();
                assert_eq!(auth.auth_method, expected);
                assert_eq!(auth.mfa_enabled, Some(enabled));
                assert_eq!(auth.mfa_assured, verified);
                let result = require_derived_mfa(auth.derived_mfa_authority());
                if allowed {
                    result.unwrap();
                } else {
                    assert!(matches!(result, Err(AppError::MfaStepUpRequired)));
                }
                assert_eq!(reads.load(Ordering::SeqCst), 1);
            }
        }
        // Even session-shaped credentials for an org are not human authority.
        db.collection::<User>(USERS)
            .update_one(
                doc! {"_id": &owner},
                doc! {"$set": {"user_type": "org", "mfa_enabled": false}},
            )
            .await
            .unwrap();
        for (name, value) in [
            ("cookie", cookie.as_str()),
            ("authorization", bearer.as_str()),
        ] {
            let mut parts = request_parts_with_headers(&[(name, value)]);
            reads.store(0, Ordering::SeqCst);
            let auth = AuthUser::from_request_parts(&mut parts, &state)
                .await
                .unwrap();
            assert_eq!(auth.mfa_enabled, None);
            assert!(matches!(
                require_derived_mfa(auth.derived_mfa_authority()),
                Err(AppError::Forbidden(_))
            ));
            assert_eq!(reads.load(Ordering::SeqCst), 1);
        }
        db.drop().await.unwrap();
    }

    #[test]
    fn relay_allowlists_only_narrow_the_live_parent_key() {
        let ids = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            intersect_allowlists(true, ids(&[]), true, ids(&[])),
            (true, ids(&[]))
        );
        assert_eq!(
            intersect_allowlists(true, ids(&[]), false, ids(&["a"])),
            (false, ids(&["a"]))
        );
        assert_eq!(
            intersect_allowlists(false, ids(&["a", "b"]), true, ids(&[])),
            (false, ids(&["a", "b"]))
        );
        // A grant removed from the key stops working for an older relay token.
        assert_eq!(
            intersect_allowlists(false, ids(&["a", "b"]), false, ids(&["b"])),
            (false, ids(&["b"]))
        );
    }
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode, header};
    use axum::{Router, middleware, routing::get};
    use mongodb::event::{EventHandler, command::CommandEvent};
    use std::sync::{Arc, Mutex};
    use tower::ServiceExt;
    use uuid::Uuid;

    const DELEGATED_ALLOWED_MANAGEMENT_PATHS: &[&str] = &[
        "/api/v1/users/me",
        "/api/v1/users/me/consents",
        "/api/v1/keys",
        // Assistant-action authorization evidence. Strictly fewer properties
        // than the detail read directly above it, and no secret material, so
        // it belongs in the same allowed family.
        "/api/v1/keys/key-id/authorization",
        "/api/v1/api-keys",
        "/api/v1/api-keys/key-id/authorization",
        "/api/v1/api-keys/key-id/usage",
        "/api/v1/api-keys/key-id/bindings",
        "/api/v1/nodes",
        "/api/v1/nodes/node-id",
        "/api/v1/nodes/node-id/bindings",
        "/api/v1/catalog",
        "/api/v1/catalog/openai",
        "/api/v1/user-services",
        "/api/v1/endpoints",
        "/api/v1/orgs",
        "/api/v1/orgs/org-id",
        "/api/v1/orgs/org-id/members",
        "/api/v1/approvals/requests",
        "/api/v1/approvals/grants",
        "/api/v1/sessions",
        "/api/v1/notifications/settings",
        "/api/v1/developer/oauth-clients",
        "/api/v1/service-pools",
        "/api/v1/connections",
        "/api/v1/providers",
        "/api/v1/providers/my-tokens",
        "/api/v1/providers/provider-id",
        "/api/v1/providers/provider-id/credentials",
        "/api/v1/providers/provider-id/connect/telegram",
    ];

    fn test_auth_user(auth_method: AuthMethod, scope: &str) -> AuthUser {
        AuthUser {
            execution_enrolled: false,
            execution_permission: None,
            mfa_assured: false,
            mfa_enabled: None,
            org_agent_access: None,
            assistant_group_id: None,
            assistant_agent_owner_id: None,
            assistant_operation_scopes: Default::default(),
            assistant_turn_fence: None,
            assistant_chat: None,
            user_id: Uuid::new_v4(),
            session_id: None,
            scope: scope.to_string(),
            acting_client_id: None,
            oauth_client_id: None,
            token_jti: None,
            oauth_lineage: None,
            approval_owner_user_id: None,
            auth_method,
            allow_all_services: true,
            allow_all_nodes: true,
            allowed_service_ids: vec![],
            resource_uris: None,
            allowed_node_ids: vec![],
            api_key_id: None,
            api_key_name: None,
            api_key_credential_id: None,
            api_key_purpose: ApiKeyPurpose::General,
            rate_limit_per_second: None,
            rate_limit_burst: None,
            ip_address: None,
            user_agent: None,
        }
    }

    fn request_parts_with_headers(headers: &[(&str, &str)]) -> Parts {
        let mut builder = Request::builder().uri("/api/v1/keys");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let request = builder.body(Body::empty()).unwrap();
        request.into_parts().0
    }

    fn fake_jwt_from_value(payload: serde_json::Value) -> String {
        let payload_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&payload).unwrap());
        format!("eyJhbGciOiJSUzI1NiJ9.{payload_b64}.fake_sig")
    }

    fn fake_delegated_jwt(scope: &str) -> String {
        fake_jwt_from_value(serde_json::json!({
            "sub": "user-123",
            "delegated": true,
            "act": { "sub": "aevatar" },
            "scope": scope,
        }))
    }

    async fn run_delegated_rejection_middleware(
        request: Request<Body>,
    ) -> axum::response::Response {
        Router::new()
            .fallback(|| async {
                (
                    StatusCode::IM_A_TEAPOT,
                    [("x-handler-result", "preserved")],
                    b"unchanged-handler-bytes".as_slice(),
                )
            })
            .layer(middleware::from_fn(reject_delegated_tokens))
            .oneshot(request)
            .await
            .expect("middleware response")
    }

    #[test]
    fn delegated_account_read_allows_expected_management_families() {
        let headers = HeaderMap::new();
        for path in DELEGATED_ALLOWED_MANAGEMENT_PATHS {
            assert!(
                delegated_request_allowed(&Method::GET, path, &headers, ACCOUNT_READ_SCOPE),
                "delegated account read should allow GET {path}"
            );
        }
    }

    #[test]
    fn delegated_account_read_rejects_every_management_write_method() {
        let headers = HeaderMap::new();
        for path in DELEGATED_ALLOWED_MANAGEMENT_PATHS {
            for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
                assert!(
                    !delegated_request_allowed(&method, path, &headers, ACCOUNT_READ_SCOPE),
                    "delegated account read should reject {method} {path}"
                );
            }
        }
    }

    #[test]
    fn delegated_proxy_scope_alone_cannot_read_any_management_family() {
        let headers = HeaderMap::new();
        for path in DELEGATED_ALLOWED_MANAGEMENT_PATHS {
            assert!(
                !delegated_request_allowed(&Method::GET, path, &headers, WIDE_PROXY_SCOPE),
                "plain proxy scope must not grant GET {path}"
            );
        }
    }

    #[test]
    fn catalog_read_scope_alone_grants_no_proxy_or_management_route() {
        let headers = HeaderMap::new();
        for path in ["/api/v1/keys", "/api/v1/orgs", "/api/v1/mcp/config"] {
            assert!(
                !delegated_request_allowed(&Method::GET, path, &headers, MCP_CATALOG_READ_SCOPE),
                "catalog read must not authorize GET {path}"
            );
        }
        assert!(!scope_contains(MCP_CATALOG_READ_SCOPE, PROXY_SCOPE));
        assert!(!scope_allows_llm_proxy(MCP_CATALOG_READ_SCOPE));
    }

    #[test]
    fn delegated_account_read_rejects_every_denied_class_and_protocol_get() {
        let headers = HeaderMap::new();
        let denied_paths = [
            "/api/v1/workspace-requests/request-id",
            "/api/v1/admin/users",
            "/api/v1/keys/service-id/monitoring",
            "/api/v1/ssh/service-id",
            "/api/v1/ssh/service-id/terminal",
            "/api/v1/assistant/conversations/nyxid-chat-4a1e60ebd1fd44f192bf4bb90e1812ae/state",
            "/api/v1/assistant/wire-logs/7d6f176c-45c6-4efa-95b2-12dc58a7341f",
            "/api/v1/assistant/nyxagent/machines/node-id/desktop",
            "/api/v1/machines/setups/setup-id",
            "/api/v1/remote-machines/machine-id",
            "/api/v1/machine-confirmations/confirmation-id/decision",
            "/api/v1/api-keys/key-id/machine-grant",
            "/api/v1/users/me/consents/consent-id/machine-grant",
            "/api/v1/onboarding/setups/setup-id",
            "//api/v1//onboarding/bindings/?page=2",
            "/api/v1/remote-machines/?page=2",
            "/api/v1/saved-logins/login-id",
            "/api/v1/auth/social/github",
            "/api/v1/auth/social/google/mobile-code",
            "/login/device",
            "/api/v1/devices/code/poll",
            "/api/v1/cli-pairings/pairing-id/poll",
            "/api/v1/services",
            "/api/v1/mcp/config",
            "/api/v1/webhooks/telegram",
            "/api/v1/integrations/openclaw/mappings",
            "/api/v1/billing/wallet",
            "/api/v1/billing/wallet/view",
            "/api/v1/billing/profile",
            "/api/v1/billing/invoices/invoice-id/pdf",
            "/api/v1/oracle/pools",
            "/api/v1/ownership/service/id/authorization",
            "/api/v1/ownership/service/id/destinations",
            "/api/v1/assistant/nyxagent/channels/preview",
            "/api/v1/assistant/nyxagent/channels/id/chats",
            "/api/v1/assistant/nyxagent/channels/id/org-specialist",
            "/api/v1/channel-bots",
            "/api/v1/channel-conversations/conversation-id",
            "/api/v1/nodes/ws",
            "/api/v1/nodes/node-id/credentials",
            "/api/v1/nodes/node-id/credentials/pending",
            "/api/v1/nodes/node-id/credentials/pending/pending-id",
            "/api/v1/nodes/credentials/pending/fanout-id/fan-out",
            "/api/v1/providers/callback",
            "/api/v1/providers/provider-id/callback",
            "/api/v1/providers/provider-id/connect/oauth",
            "/api/v1/orgs/org-id/invites",
            "/api/v1/orgs/org-id/invites/invite-id",
        ];

        for path in denied_paths {
            assert!(
                delegated_read_denied_path(path),
                "missing deny classification for {path}"
            );
            assert!(
                !delegated_request_allowed(&Method::GET, path, &headers, ACCOUNT_READ_SCOPE),
                "delegated account read should reject GET {path}"
            );
        }
    }

    #[test]
    fn delegated_account_read_denies_nyxbot_recovery_content() {
        let headers = HeaderMap::new();
        for path in [
            "/api/v1/nyxbot/responses/resp_example",
            "/api/v1/nyxbot/responses/resp_example/events",
        ] {
            assert!(delegated_read_denied_path(path));
            assert!(!delegated_request_allowed(
                &Method::GET,
                path,
                &headers,
                ACCOUNT_READ_SCOPE,
            ));
        }
    }

    #[test]
    fn delegated_account_read_denies_cma_management_history_and_live_views() {
        let headers = HeaderMap::new();
        for suffix in [
            "sandboxes",
            "sandboxes/id",
            "sandboxes/unregistered",
            "sandboxes/id/events",
            "cma-agents/id",
            "cma-agents/id/transcript",
            "cma-agents/id/events/snapshot",
            "cma-agents/id/events",
            "cma-agents/id/responses/response-id",
            "cma-agents/id/responses/response-id/events",
            "cma-agents/id/desktop",
            "cma-agents/id/desktop/ws",
        ] {
            let path = format!("/api/v1/assistant/nyxagent/{suffix}");
            assert!(delegated_read_denied_path(&path));
            assert!(!delegated_request_allowed(
                &Method::GET,
                &path,
                &headers,
                ACCOUNT_READ_SCOPE
            ));
        }
    }

    #[test]
    fn delegated_account_read_denies_org_invite_bearer_material() {
        let headers = HeaderMap::new();

        for path in [
            "/api/v1/orgs/org-id/invites",
            "/api/v1/orgs/org-id/invites/invite-id",
        ] {
            assert!(
                delegated_read_denied_path(path),
                "GET {path} must be denied"
            );
            assert!(!delegated_request_allowed(
                &Method::GET,
                path,
                &headers,
                ACCOUNT_READ_SCOPE,
            ));
        }

        for path in ["/api/v1/orgs", "/api/v1/orgs/org-id"] {
            assert!(
                !delegated_read_denied_path(path),
                "GET {path} stays readable"
            );
            assert!(delegated_request_allowed(
                &Method::GET,
                path,
                &headers,
                ACCOUNT_READ_SCOPE,
            ));
        }
    }

    #[test]
    fn delegated_account_read_rejects_websocket_upgrade_case_insensitively() {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONNECTION, "keep-alive, UpGrAdE".parse().unwrap());
        headers.insert(header::UPGRADE, "WebSocket".parse().unwrap());

        assert!(is_websocket_upgrade(&headers));
        assert!(!delegated_request_allowed(
            &Method::GET,
            "/api/v1/keys",
            &headers,
            ACCOUNT_READ_SCOPE,
        ));
    }

    #[test]
    fn delegated_account_read_requires_exact_case_sensitive_scope_token() {
        let headers = HeaderMap::new();
        for scope in [
            "proxy:*",
            "account:reader",
            "fooaccount:read",
            "ACCOUNT:READ",
            "account:reader account:reader",
        ] {
            assert!(
                !delegated_request_allowed(&Method::GET, "/api/v1/keys", &headers, scope),
                "scope {scope:?} must not grant account read"
            );
        }

        for scope in [
            "account:read",
            "proxy:* account:read",
            "account:read account:read",
            "\taccount:read\nproxy:* ",
        ] {
            assert!(
                delegated_request_allowed(&Method::GET, "/api/v1/keys", &headers, scope),
                "scope {scope:?} contains the exact account-read token"
            );
        }
    }

    #[test]
    fn delegated_account_read_normalizes_paths_without_prefix_confusion() {
        let headers = HeaderMap::new();
        for path in [
            "//api/v1//keys",
            "/api/v1/keys/",
            "/api/v1/keys?include=all",
            "/api/v1/nodesXYZ",
            "/api/v1/onboardingXYZ",
            "/api/v1/remote-machinesXYZ",
            "/api/v1/administer",
        ] {
            assert!(
                delegated_request_allowed(&Method::GET, path, &headers, ACCOUNT_READ_SCOPE),
                "normalized path should remain allowed: {path}"
            );
        }

        for path in [
            "/api/v1/keys%2Fsecret",
            "/api/v1/keys%2fsecret",
            "/api/v1%2Fkeys",
        ] {
            assert!(
                !delegated_request_allowed(&Method::GET, path, &headers, ACCOUNT_READ_SCOPE),
                "percent-encoded slash must fail closed: {path}"
            );
        }
    }

    #[test]
    fn delegated_native_paths_keep_plain_proxy_scope_behavior() {
        let mut websocket_headers = HeaderMap::new();
        websocket_headers.insert(header::CONNECTION, "upgrade".parse().unwrap());
        websocket_headers.insert(header::UPGRADE, "websocket".parse().unwrap());
        let native_paths = [
            "/api/v1/proxy/s/openai/v1/models",
            "/api/v1/proxy/s/openai/a%2Fb",
            "/api/v1/llm/status",
            "/api/v1/delegation/refresh",
            "/api/v1/demo",
            "/api/v1/channel-relay/reply",
            "/api/v1/channel-events/conversation-id",
            "/api/v1/approvals/requests/request-id/status",
        ];

        for path in native_paths {
            assert!(
                is_delegated_native_path(path),
                "native path not recognized: {path}"
            );
            assert!(delegated_request_allowed(
                &Method::POST,
                path,
                &websocket_headers,
                WIDE_PROXY_SCOPE,
            ));
        }

        assert!(!is_delegated_native_path(
            "/api/v1/approvals/requests/request-id"
        ));
        for scope in [WIDE_PROXY_SCOPE, "proxy account:read"] {
            assert!(!delegated_request_allowed(
                &Method::POST,
                "/api/v1/monitoring/invocation-diagnostics",
                &HeaderMap::new(),
                scope,
            ));
        }
    }

    #[test]
    fn verified_delegated_claims_must_set_actor_and_flag_together() {
        let mut claims = jwt::Claims {
            delegation_origin: None,
            oauth_lineage: None,
            protected_consent: None,
            sub: Uuid::new_v4().to_string(),
            iss: "nyxid".to_string(),
            aud: "http://localhost:3001".to_string(),
            exp: chrono::Utc::now().timestamp() + 60,
            iat: chrono::Utc::now().timestamp(),
            jti: Uuid::new_v4().to_string(),
            scope: ACCOUNT_READ_SCOPE.to_string(),
            token_type: "access".to_string(),
            client_id: None,
            roles: None,
            groups: None,
            permissions: None,
            sid: None,
            act: Some(jwt::ActorClaim {
                sub: "aevatar".to_string(),
            }),
            delegated: Some(true),
            sa: None,
            sgen: None,
            cnf: None,
            relay: None,
            relay_api_key_id: None,
            relay_guest_assignment: None,
            relay_api_key_name: None,
            relay_allowed_service_ids: None,
            relay_allowed_node_ids: None,
            relay_allow_all_services: None,
            relay_allow_all_nodes: None,
            resources: None,
            allowed_service_ids: None,
            allow_all_services: None,
            allowed_node_ids: None,
            allow_all_nodes: None,
            assistant_forward: None,
        };
        assert!(ensure_delegated_claim_consistency(&claims).is_ok());

        claims.act = None;
        assert!(matches!(
            ensure_delegated_claim_consistency(&claims),
            Err(AppError::Unauthorized(_))
        ));

        claims.act = Some(jwt::ActorClaim {
            sub: "aevatar".to_string(),
        });
        claims.delegated = None;
        assert!(matches!(
            ensure_delegated_claim_consistency(&claims),
            Err(AppError::Unauthorized(_))
        ));

        claims.act = None;
        claims.sa = Some(true);
        assert!(ensure_delegated_claim_consistency(&claims).is_ok());

        claims.sa = None;
        claims.relay = Some(true);
        assert!(ensure_delegated_claim_consistency(&claims).is_ok());

        claims.relay = None;
        assert!(ensure_delegated_claim_consistency(&claims).is_ok());
    }

    #[tokio::test]
    async fn delegated_middleware_preserves_allowed_handler_response_bytes() {
        let token = fake_delegated_jwt("proxy:* account:read");
        let request = Request::builder()
            .method(Method::GET)
            .uri("/api/v1/keys")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();

        let response = run_delegated_rejection_middleware(request).await;
        assert_eq!(response.status(), StatusCode::IM_A_TEAPOT);
        assert_eq!(response.headers()["x-handler-result"], "preserved");
        assert_eq!(
            to_bytes(response.into_body(), usize::MAX).await.unwrap(),
            "unchanged-handler-bytes"
        );
    }

    #[tokio::test]
    async fn delegated_middleware_keeps_existing_forbidden_error_for_denials() {
        for (method, path, scope) in [
            (Method::GET, "/api/v1/keys", WIDE_PROXY_SCOPE),
            (Method::POST, "/api/v1/keys", ACCOUNT_READ_SCOPE),
            (Method::GET, "/api/v1/admin/users", ACCOUNT_READ_SCOPE),
        ] {
            let token = fake_delegated_jwt(scope);
            let request = Request::builder()
                .method(method.clone())
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap();
            let response = run_delegated_rejection_middleware(request).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{method} {path}");
            let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            assert!(
                String::from_utf8_lossy(&body).contains(DELEGATED_ENDPOINT_FORBIDDEN),
                "forbidden response changed for {method} {path}"
            );
        }
    }

    #[tokio::test]
    async fn delegated_middleware_leaves_other_token_classes_byte_for_byte_unchanged() {
        let relay = fake_jwt_from_value(serde_json::json!({ "relay": true, "scope": "proxy:*" }));
        let service_account =
            fake_jwt_from_value(serde_json::json!({ "sa": true, "scope": "proxy:*" }));
        let access = fake_jwt_from_value(serde_json::json!({ "scope": "openid profile" }));
        let credentials = [
            (
                header::COOKIE.as_str(),
                "nyx_session=session-token".to_string(),
            ),
            ("x-api-key", "nyxid_ag_test-key".to_string()),
            (header::AUTHORIZATION.as_str(), format!("Bearer {relay}")),
            (
                header::AUTHORIZATION.as_str(),
                format!("Bearer {service_account}"),
            ),
            (header::AUTHORIZATION.as_str(), format!("Bearer {access}")),
        ];

        for (name, value) in credentials {
            let request = Request::builder()
                .method(Method::GET)
                .uri("/api/v1/keys")
                .header(name, value)
                .body(Body::empty())
                .unwrap();
            let response = run_delegated_rejection_middleware(request).await;
            assert_eq!(response.status(), StatusCode::IM_A_TEAPOT);
            assert_eq!(
                to_bytes(response.into_body(), usize::MAX).await.unwrap(),
                "unchanged-handler-bytes"
            );
        }
    }

    fn sign_test_claims(state: &AppState, claims: &jwt::Claims) -> String {
        let mut jwt_header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        jwt_header.kid = Some(state.jwt_keys.kid.clone());
        jsonwebtoken::encode(&jwt_header, claims, &state.jwt_keys.encoding)
            .expect("sign test claims")
    }

    #[tokio::test]
    async fn authoritative_extractor_rejects_signed_delegated_claim_inconsistency() {
        let state = crate::test_utils::test_app_state_no_db().await;
        let user_id = Uuid::new_v4();
        let token = jwt::generate_delegated_access_token(
            &state.jwt_keys,
            &state.config,
            &user_id,
            ACCOUNT_READ_SCOPE,
            "aevatar",
            60,
            None,
        )
        .unwrap();
        let valid_claims = jwt::verify_token(&state.jwt_keys, &state.config, &token).unwrap();

        let mut delegated_without_actor = valid_claims.clone();
        delegated_without_actor.act = None;
        let mut actor_without_delegated = valid_claims;
        actor_without_delegated.delegated = None;

        for claims in [delegated_without_actor, actor_without_delegated] {
            let token = sign_test_claims(&state, &claims);
            let app = Router::new()
                .route(
                    "/api/v1/keys",
                    get(|_auth: AuthUser| async { StatusCode::NO_CONTENT }),
                )
                .with_state(state.clone());
            let response = app
                .oneshot(
                    Request::builder()
                        .uri("/api/v1/keys")
                        .header(header::AUTHORIZATION, format!("Bearer {token}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
    }

    #[tokio::test]
    async fn authoritative_extractor_rejects_management_read_without_account_scope_without_middleware()
     {
        use crate::models::user::{COLLECTION_NAME as USERS, UserType};

        let Some(db) = crate::test_utils::connect_test_database(
            "auth_delegated_extractor_without_reject_middleware",
        )
        .await
        else {
            return;
        };
        let state = crate::test_utils::test_app_state(db.clone());
        let user_id = Uuid::new_v4();
        db.collection::<User>(USERS)
            .insert_one(crate::test_utils::test_user(
                &user_id.to_string(),
                UserType::Person,
            ))
            .await
            .unwrap();
        let token = jwt::generate_delegated_access_token(
            &state.jwt_keys,
            &state.config,
            &user_id,
            WIDE_PROXY_SCOPE,
            "aevatar",
            60,
            None,
        )
        .unwrap();

        let response = Router::new()
            .route("/api/v1/keys", get(|_: AuthUser| async {}))
            .with_state(state)
            .oneshot(
                Request::builder()
                    .uri("/api/v1/keys")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            json["message"],
            format!("Forbidden: {DELEGATED_ENDPOINT_FORBIDDEN}")
        );
    }

    #[tokio::test]
    async fn forged_delegated_account_read_passes_peek_but_fails_real_router_verification() {
        let Some(db) = crate::test_utils::connect_test_database("auth_delegated_forged").await
        else {
            return;
        };
        let state = crate::test_utils::test_app_state(db);
        let token = fake_delegated_jwt("proxy:* account:read");
        assert!(is_jwt_delegated(&token));
        assert_eq!(
            peek_jwt_scope(&token).as_deref(),
            Some("proxy:* account:read")
        );

        let (_, private) = crate::routes::build_router();
        let response = private
            .with_state(state)
            .oneshot(
                Request::builder()
                    .uri("/api/v1/keys")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn channel_events_authorizes_method_before_polling_body() {
        let db = crate::test_utils::connect_test_database("events_auth_order")
            .await
            .unwrap();
        let actor = Uuid::new_v4();
        db.collection::<User>(USERS)
            .insert_one(crate::test_utils::test_user(
                &actor.to_string(),
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let state = crate::test_utils::test_app_state(db);
        let session = jwt::generate_access_token(
            &state.jwt_keys,
            &state.config,
            &actor,
            "proxy:*",
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let (_, private) = crate::routes::build_router_with_state(state.clone());
        let app = private.with_state(state);
        for credential in [None, Some(session)] {
            let polled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let observed = polled.clone();
            let body = Body::from_stream(futures::stream::once(async move {
                observed.store(true, std::sync::atomic::Ordering::Relaxed);
                Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"invalid"))
            }));
            let mut request = Request::post("/api/v1/channel-events/device")
                .header(header::CONTENT_TYPE, "application/json");
            if let Some(token) = credential {
                request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
            let response = app
                .clone()
                .oneshot(request.body(body).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert!(!polled.load(std::sync::atomic::Ordering::Relaxed));
        }
    }

    #[tokio::test]
    async fn channel_events_bounds_authenticated_stream() {
        use futures::StreamExt;
        let db = crate::test_utils::connect_test_database("events_body_cap")
            .await
            .unwrap();
        let actor = Uuid::new_v4();
        db.collection::<User>(USERS)
            .insert_one(crate::test_utils::test_user(
                &actor.to_string(),
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let raw = "nyxid_ag_event_cap_fixture";
        let key = delegated_fixture_api_key(
            &Uuid::new_v4().to_string(),
            &actor.to_string(),
            &hash_token(raw),
        );
        db.collection::<crate::models::api_key::ApiKey>(API_KEYS)
            .insert_one(key)
            .await
            .unwrap();
        let mut state = crate::test_utils::test_app_state(db);
        state.config.proxy_max_body_size = 8;
        let (_, private) = crate::routes::build_router_with_state(state.clone());
        let polls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = polls.clone();
        let chunks = futures::stream::iter([b"12345", b"67890", b"abcde"]).map(move |chunk| {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok::<_, std::io::Error>(bytes::Bytes::from_static(chunk))
        });
        let request = Request::post("/api/v1/channel-events/device")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {raw}"))
            .body(Body::from_stream(chunks))
            .unwrap();
        let response = private.with_state(state).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(polls.load(std::sync::atomic::Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn channel_platform_catalog_accepts_all_management_auth_and_denies_media_delegation() {
        use crate::{crypto::jwt, models::user::UserType};
        let Some(db) = crate::test_utils::connect_test_database("channel_catalog_auth").await
        else {
            eprintln!("no local MongoDB available");
            return;
        };
        let state = crate::test_utils::test_app_state(db.clone());
        let actor = Uuid::new_v4();
        db.collection::<User>(USERS)
            .insert_one(crate::test_utils::test_user(
                &actor.to_string(),
                UserType::Person,
            ))
            .await
            .unwrap();
        let raw_key = "nyxid_ag_catalog_test_token";
        let key = delegated_fixture_api_key(
            &Uuid::new_v4().to_string(),
            &actor.to_string(),
            &hash_token(raw_key),
        );
        db.collection::<crate::models::api_key::ApiKey>(API_KEYS)
            .insert_one(key)
            .await
            .unwrap();
        let (sa, secret) = crate::services::service_account_service::create_service_account(
            &db,
            "Catalog reader",
            None,
            "account:read",
            &[],
            None,
            &actor.to_string(),
        )
        .await
        .unwrap();
        let session = jwt::generate_access_token(
            &state.jwt_keys,
            &state.config,
            &actor,
            "account:read",
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let delegated = jwt::generate_delegated_access_token(
            &state.jwt_keys,
            &state.config,
            &actor,
            "account:read",
            "catalog-client",
            3600,
            None,
        )
        .unwrap();
        let service = crate::services::service_account_service::authenticate_client_credentials(
            &db,
            &state.config,
            &state.jwt_keys,
            &sa.client_id,
            &secret,
            None,
        )
        .await
        .unwrap()
        .access_token;
        let (_, private) = crate::routes::build_router();
        let app = private.with_state(state);
        for token in [&session, &delegated, &service, raw_key] {
            let response =
                delegated_router_response(&app, Method::GET, "/api/v1/channel-platforms", token)
                    .await;
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 128 * 1024)
                .await
                .unwrap();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["platforms"].as_array().unwrap().len(), 12);
        }
        for token in [&delegated, &service] {
            let response = delegated_router_response(
                &app,
                Method::GET,
                "/api/v1/channel-relay/messages/nonexistent/attachments/0",
                token,
            )
            .await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
        for path in [
            "/api/v1/remote-machines",
            "/api/v1/machine-confirmations",
            "/api/v1/api-keys/key-id/machine-grant",
            "/api/v1/users/me/consents/consent-id/machine-grant",
            "/api/v1/onboarding/bindings",
            "/api/v1/onboarding/setups",
        ] {
            let response = delegated_router_response(&app, Method::GET, path, &delegated).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "GET {path}");
        }
        for path in [
            "/api/v1/assistant/nyxagent/voice/options",
            "/api/v1/assistant/nyxagent/voice/active",
            "/api/v1/assistant/nyxagent/conversations/id/voice-requests/rid",
            "/api/v1/assistant/nyxagent/conversations/id/voice-sessions/sid/stream",
            "/api/v1/assistant/nyxagent/conversations/id/dictation",
        ] {
            assert!(delegated_read_denied_path(path));
        }
        assert!(!delegated_read_denied_path("/api/v1/channel-platforms"));
        assert!(delegated_read_denied_path(
            "/api/v1/channel-relay/messages/id/attachments/0"
        ));
        assert!(delegated_read_denied_path(
            "/api/v1/users/me/oauth-consent-requests/id"
        ));
        for path in [
            "/api/v1/remote-machines",
            "/api/v1/remote-machines/machine-id",
        ] {
            assert!(delegated_read_denied_path(path));
        }
        db.drop().await.unwrap();
    }

    #[test]
    fn provider_management_requires_provider_wide_authority() {
        let mut key = delegated_fixture_api_key("key", "owner", "hash");
        for path in [
            "/api/v1/providers",
            "/api/v1/providers/my-tokens",
            "/api/v1/providers/provider",
            "/api/v1/providers/provider/icon",
            "/api/v1/providers/provider/services",
            "/api/v1/providers/provider/services/service",
            "/api/v1/providers/provider/connect/api-key",
            "/api/v1/providers/provider/connect/oauth",
            "/api/v1/providers/provider/connect/device-code/initiate",
            "/api/v1/providers/provider/connect/device-code/poll",
            "/api/v1/providers/provider/connect/telegram",
            "/api/v1/providers/provider/connect/telegram/callback",
            "/api/v1/providers/provider/disconnect",
            "/api/v1/providers/provider/authorization",
            "/api/v1/providers/provider/refresh",
            "/api/v1/providers/provider/credentials",
            "/api/v1/providers/provider/credentials/authorization",
            "/api/v1/providers/callback",
        ] {
            key.allow_all_services = true;
            assert!(ensure_api_key_purpose_route(&key, path).is_ok(), "{path}");
            key.allow_all_services = false;
            key.allowed_service_ids = vec!["service".into()];
            assert!(
                matches!(
                    ensure_api_key_purpose_route(&key, path),
                    Err(AppError::ApiKeyScopeForbidden(_))
                ),
                "{path}"
            );
        }
    }

    pub(super) fn delegated_fixture_api_key(
        id: &str,
        user_id: &str,
        key_hash: &str,
    ) -> crate::models::api_key::ApiKey {
        crate::models::api_key::ApiKey {
            permission_policy_id: None,
            id: id.to_string(),
            user_id: user_id.to_string(),
            name: "Delegated read fixture".to_string(),
            key_prefix: "nyxid_ag_fixture".to_string(),
            key_hash: key_hash.to_string(),
            scopes: "read proxy".to_string(),
            last_used_at: None,
            expires_at: None,
            is_active: true,
            created_at: chrono::Utc::now(),
            rotation_predecessor_id: None,
            client_ownership: None,
            machine_external_grants_present: false,
            state_version: 1,
            updated_at: Some(chrono::Utc::now()),
            description: None,
            allowed_service_ids: Vec::new(),
            allowed_platform_service_ids: Vec::new(),
            assistant_group_id: None,
            assistant_agent_owner_id: None,
            assistant_operation_scopes: Default::default(),
            allowed_node_ids: Vec::new(),
            allow_all_services: true,
            allow_auto_connected_services: false,
            allow_all_nodes: true,
            rate_limit_per_second: None,
            rate_limit_burst: None,
            platform: Some("aevatar".to_string()),
            callback_url: None,
            purpose: Default::default(),
            scheduled_write_enabled: false,
        }
    }

    fn delegated_fixture_node(
        id: &str,
        user_id: &str,
        auth_hash: &str,
        signing_hash: &str,
    ) -> crate::models::node::Node {
        crate::models::node::Node {
            machine: None,
            machine_confirm: Default::default(),
            allow_single_user_saved_logins: false,
            id: id.to_string(),
            user_id: user_id.to_string(),
            name: "Delegated read fixture node".to_string(),
            status: crate::models::node::NodeStatus::Offline,
            auth_token_hash: auth_hash.to_string(),
            signing_secret_encrypted: Some(vec![9, 8, 7, 6]),
            signing_secret_context_version: None,
            signing_secret_hash: signing_hash.to_string(),
            last_heartbeat_at: None,
            connected_at: None,
            metadata: None,
            metrics: Default::default(),
            connection_owner: None,
            is_active: true,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    async fn delegated_router_response(
        app: &Router,
        method: Method,
        path: &str,
        token: &str,
    ) -> axum::response::Response {
        app.clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("real router response")
    }

    fn assert_delegated_response_has_no_secret_fields(value: &serde_json::Value) {
        const SENSITIVE_FIELDS: &[&str] = &[
            "key",
            "key_hash",
            "credential",
            "credential_encrypted",
            "access_token",
            "access_token_encrypted",
            "refresh_token",
            "refresh_token_encrypted",
            "token",
            "token_hash",
            "auth_token",
            "auth_token_hash",
            "signing_secret",
            "signing_secret_hash",
            "signing_secret_encrypted",
            "client_secret",
            "password_hash",
            "password_reset_token",
            "email_verification_token",
            "worker_token",
            "worker_token_hash",
            "nonce",
            "secret",
            "verification_token",
            "encrypt_key",
            "user_code",
            "device_code",
        ];

        match value {
            serde_json::Value::Object(map) => {
                for (key, value) in map {
                    assert!(
                        !SENSITIVE_FIELDS.contains(&key.as_str()),
                        "delegated response exposed sensitive field {key}"
                    );
                    assert_delegated_response_has_no_secret_fields(value);
                }
            }
            serde_json::Value::Array(values) => {
                for value in values {
                    assert_delegated_response_has_no_secret_fields(value);
                }
            }
            _ => {}
        }
    }

    #[tokio::test]
    async fn aevatar_account_read_real_router_enforces_read_acl_and_redacts_secrets() {
        use crate::models::agent_service_binding::{
            AgentServiceBinding, COLLECTION_NAME as AGENT_SERVICE_BINDINGS,
        };
        use crate::models::api_key::COLLECTION_NAME as API_KEYS;
        use crate::models::node::COLLECTION_NAME as NODES;
        use crate::models::oauth_client::{COLLECTION_NAME as OAUTH_CLIENTS, OauthClient};
        use crate::models::org_invite::{COLLECTION_NAME as ORG_INVITES, OrgInvite};
        use crate::models::org_membership::{
            COLLECTION_NAME as ORG_MEMBERSHIPS, MemberScopeSource, OrgRole,
        };
        use crate::models::provider_config::{COLLECTION_NAME as PROVIDER_CONFIGS, ProviderConfig};
        use crate::models::service_pool::{
            COLLECTION_NAME as SERVICE_POOLS, PoolMemberContract, PoolStrategy, ServicePool,
            ServicePoolMember,
        };
        use crate::models::user::{COLLECTION_NAME as USERS, UserType};
        use crate::models::user_endpoint::COLLECTION_NAME as USER_ENDPOINTS;
        use crate::models::user_provider_credentials::{
            COLLECTION_NAME as USER_PROVIDER_CREDENTIALS, UserProviderCredentials,
        };
        use crate::models::user_provider_token::{
            COLLECTION_NAME as USER_PROVIDER_TOKENS, UserProviderToken,
        };
        use crate::models::user_service::COLLECTION_NAME as USER_SERVICES;
        use crate::models::user_service_connection::{
            COLLECTION_NAME as USER_SERVICE_CONNECTIONS, UserServiceConnection,
        };

        let Some(db) =
            crate::test_utils::connect_test_database("auth_delegated_account_read_router").await
        else {
            return;
        };
        crate::services::role_service::seed_system_roles(&db)
            .await
            .expect("seed platform roles");
        let state = crate::test_utils::test_app_state(db.clone());
        let actor_id = Uuid::new_v4();
        let other_user_id = Uuid::new_v4();
        let visible_org_id = Uuid::new_v4();
        let hidden_org_id = Uuid::new_v4();

        db.collection::<User>(USERS)
            .insert_many([
                crate::test_utils::test_user(&actor_id.to_string(), UserType::Person),
                crate::test_utils::test_user(&other_user_id.to_string(), UserType::Person),
                crate::test_utils::test_user(&visible_org_id.to_string(), UserType::Org),
                crate::test_utils::test_user(&hidden_org_id.to_string(), UserType::Org),
            ])
            .await
            .unwrap();
        db.collection::<crate::models::org_membership::OrgMembership>(ORG_MEMBERSHIPS)
            .insert_one(crate::test_utils::test_membership(
                &visible_org_id.to_string(),
                &actor_id.to_string(),
                OrgRole::Admin,
                None,
            ))
            .await
            .unwrap();

        let invite_nonce = "redeemable-org-invite-nonce-fixture";
        db.collection::<OrgInvite>(ORG_INVITES)
            .insert_one(OrgInvite {
                targeted: None,
                id: Uuid::new_v4().to_string(),
                org_user_id: visible_org_id.to_string(),
                nonce: invite_nonce.to_string(),
                role: OrgRole::Admin,
                scope_source: MemberScopeSource::Override,
                allowed_service_ids: None,
                created_by: actor_id.to_string(),
                expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
                redeemed_by: None,
                redeemed_at: None,
                created_at: chrono::Utc::now(),
            })
            .await
            .unwrap();

        let actor_api_key_id = Uuid::new_v4().to_string();
        let other_api_key_id = Uuid::new_v4().to_string();
        let actor_api_hash = "actor-api-key-hash-fixture";
        db.collection::<crate::models::api_key::ApiKey>(API_KEYS)
            .insert_many([
                delegated_fixture_api_key(&actor_api_key_id, &actor_id.to_string(), actor_api_hash),
                delegated_fixture_api_key(
                    &other_api_key_id,
                    &other_user_id.to_string(),
                    "other-api-key-hash-fixture",
                ),
            ])
            .await
            .unwrap();

        let actor_node_id = Uuid::new_v4().to_string();
        let other_node_id = Uuid::new_v4().to_string();
        let actor_node_auth_hash = "actor-node-auth-hash-fixture";
        let actor_node_signing_hash = "actor-node-signing-hash-fixture";
        db.collection::<crate::models::node::Node>(NODES)
            .insert_many([
                delegated_fixture_node(
                    &actor_node_id,
                    &actor_id.to_string(),
                    actor_node_auth_hash,
                    actor_node_signing_hash,
                ),
                delegated_fixture_node(
                    &other_node_id,
                    &other_user_id.to_string(),
                    "other-node-auth-hash-fixture",
                    "other-node-signing-hash-fixture",
                ),
            ])
            .await
            .unwrap();

        let raw_credential = "delegated-account-read-plaintext-secret-fixture";
        let actor_external_key_id = crate::services::user_api_key_service::create_api_key(
            &db,
            &state.encryption_keys,
            &actor_id.to_string(),
            crate::services::user_api_key_service::CreateApiKeyParams {
                label: "Secret-bearing fixture",
                credential_type: "api_key",
                credential: raw_credential,
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
                connection_id: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "active",
                source: Some("user_created"),
                source_id: None,
            },
        )
        .await
        .unwrap()
        .id;

        let actor_endpoint_id = Uuid::new_v4().to_string();
        let visible_org_endpoint_id = Uuid::new_v4().to_string();
        let hidden_org_endpoint_id = Uuid::new_v4().to_string();
        db.collection::<crate::models::user_endpoint::UserEndpoint>(USER_ENDPOINTS)
            .insert_many([
                crate::test_utils::test_user_endpoint(
                    &actor_endpoint_id,
                    &actor_id.to_string(),
                    "Actor endpoint",
                    "https://actor-api.example.test",
                    None,
                    None,
                ),
                crate::test_utils::test_user_endpoint(
                    &visible_org_endpoint_id,
                    &visible_org_id.to_string(),
                    "Visible org endpoint",
                    "https://visible-org.example.test",
                    None,
                    None,
                ),
                crate::test_utils::test_user_endpoint(
                    &hidden_org_endpoint_id,
                    &hidden_org_id.to_string(),
                    "Hidden org endpoint",
                    "https://hidden-org.example.test",
                    None,
                    None,
                ),
            ])
            .await
            .unwrap();

        let actor_service_id = Uuid::new_v4().to_string();
        let visible_org_service_id = Uuid::new_v4().to_string();
        let hidden_org_service_id = Uuid::new_v4().to_string();
        let mut actor_service = crate::test_utils::test_user_service(
            &actor_service_id,
            &actor_id.to_string(),
            "actor-service",
            &actor_endpoint_id,
            None,
            None,
        );
        actor_service.api_key_id = Some(actor_external_key_id.clone());
        actor_service.auth_method = "bearer".to_string();
        actor_service.auth_key_name = "Authorization".to_string();
        db.collection::<crate::models::user_service::UserService>(USER_SERVICES)
            .insert_many([
                actor_service,
                crate::test_utils::test_user_service(
                    &visible_org_service_id,
                    &visible_org_id.to_string(),
                    "visible-org-service",
                    &visible_org_endpoint_id,
                    None,
                    None,
                ),
                crate::test_utils::test_user_service(
                    &hidden_org_service_id,
                    &hidden_org_id.to_string(),
                    "hidden-org-service",
                    &hidden_org_endpoint_id,
                    None,
                    None,
                ),
            ])
            .await
            .unwrap();

        db.collection::<AgentServiceBinding>(AGENT_SERVICE_BINDINGS)
            .insert_one(AgentServiceBinding {
                id: Uuid::new_v4().to_string(),
                api_key_id: actor_api_key_id.clone(),
                user_service_id: actor_service_id.clone(),
                user_api_key_id: actor_external_key_id.clone(),
                user_id: actor_id.to_string(),
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            })
            .await
            .unwrap();

        let provider_id = Uuid::new_v4().to_string();
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(ProviderConfig {
                apex_profile: None,
                client_assertion: None,
                client_signing_key_encrypted: None,
                apex_api_key_encrypted: None,
                secret_context_versions: Default::default(),
                id: provider_id.clone(),
                slug: "delegated-provider".to_string(),
                name: "Delegated provider fixture".to_string(),
                description: None,
                provider_type: "oauth2".to_string(),
                authorization_url: Some("https://auth.example.test/authorize".to_string()),
                token_url: Some("https://auth.example.test/token".to_string()),
                revocation_url: None,
                revocation: None,
                default_scopes: Some(vec!["read:user".to_string()]),
                client_id_encrypted: Some(vec![1, 2, 3]),
                client_secret_encrypted: Some(vec![4, 5, 6]),
                supports_pkce: true,
                device_code_url: None,
                device_token_url: None,
                device_verification_url: None,
                hosted_callback_url: None,
                api_key_instructions: None,
                api_key_url: None,
                icon_url: None,
                documentation_url: None,
                is_active: true,
                credential_mode: "both".to_string(),
                token_endpoint_auth_method: "client_secret_post".to_string(),
                token_request_encoding: None,
                oauth_request_headers: Default::default(),
                supports_oauth_scopes: true,
                extra_auth_params: None,
                device_code_format: "rfc8628".to_string(),
                client_id_param_name: None,
                authorization_nonce_required: false,
                requires_gateway_url: false,
                created_by: actor_id.to_string(),
                revocation_seed_version: 0,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            })
            .await
            .unwrap();
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(UserProviderToken {
                secret_context_versions: Default::default(),
                id: Uuid::new_v4().to_string(),
                user_id: actor_id.to_string(),
                provider_config_id: provider_id.clone(),
                connection_id: Some(Uuid::new_v4().to_string()),
                credential_user_id: None,
                token_type: "oauth2".to_string(),
                access_token_encrypted: Some(vec![7, 8, 9]),
                refresh_token_encrypted: Some(vec![10, 11, 12]),
                token_scopes: Some("read:user".to_string()),
                expires_at: None,
                api_key_encrypted: None,
                status: "active".to_string(),
                state_version: 1,
                last_refreshed_at: None,
                last_used_at: None,
                error_message: None,
                label: Some("Connected account".to_string()),
                metadata: None,
                gateway_url: None,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            })
            .await
            .unwrap();
        db.collection::<UserProviderCredentials>(USER_PROVIDER_CREDENTIALS)
            .insert_one(UserProviderCredentials {
                secret_context_versions: Default::default(),
                id: Uuid::new_v4().to_string(),
                user_id: actor_id.to_string(),
                provider_config_id: provider_id.clone(),
                client_id_encrypted: Some(vec![13, 14, 15]),
                client_secret_encrypted: Some(vec![16, 17, 18]),
                label: Some("BYO OAuth app".to_string()),
                state_version: 1,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            })
            .await
            .unwrap();

        let oauth_client_id = Uuid::new_v4().to_string();
        let oauth_client_hash = "delegated-oauth-client-secret-hash-fixture";
        db.collection::<OauthClient>(OAUTH_CLIENTS)
            .insert_one(OauthClient {
                token_issuer: None,
                id: oauth_client_id.clone(),
                client_name: "Delegated OAuth client fixture".to_string(),
                client_secret_hash: oauth_client_hash.to_string(),
                redirect_uris: vec!["https://client.example.test/callback".to_string()],
                allowed_scopes: "openid profile".to_string(),
                scope_provenance: Default::default(),
                grant_types: "authorization_code".to_string(),
                client_type: "confidential".to_string(),
                is_active: true,
                delegation_scopes: "proxy:*".to_string(),
                default_service_catalog_slugs: Vec::new(),
                broker_capability_enabled: false,
                first_party_management: false,
                organization_directory_enabled: false,
                client_key_renewal_enabled: false,
                caller_service_id: None,
                binding_idle_days: crate::models::oauth_client::DEFAULT_BINDING_IDLE_DAYS,
                identity_event_url: None,
                identity_event_secret_encrypted: None,
                identity_event_generation: None,
                org_ids: Vec::new(),
                revocation_webhook_url: None,
                revocation_webhook_secret_encrypted: Some(vec![19, 20, 21]),
                connection_webhook_url: None,
                connection_webhook_secret_encrypted: None,
                connection_webhook_key_id: None,
                secret_context_versions: Default::default(),
                connection_webhook_enabled: false,
                created_by: Some(actor_id.to_string()),
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            })
            .await
            .unwrap();

        let service_pool_id = Uuid::new_v4().to_string();
        db.collection::<ServicePool>(SERVICE_POOLS)
            .insert_one(ServicePool {
                id: service_pool_id.clone(),
                user_id: actor_id.to_string(),
                slug: "delegated-pool".to_string(),
                name: "Delegated pool fixture".to_string(),
                description: None,
                strategy: PoolStrategy::RoundRobin,
                tier_balance: Default::default(),
                member_contract: PoolMemberContract::SameApi,
                failover: None,
                members: vec![ServicePoolMember {
                    user_service_id: actor_service_id.clone(),
                    weight: 1,
                    enabled: true,
                    priority: 0,
                    model: None,
                    same_api_compatible: false,
                    health_reset_generation: 0,
                }],
                rr_counter: 0,
                tier_counters: Default::default(),
                config_revision: 0,
                health_reset_generation: 0,
                health_observation_sequence: 0,
                is_active: true,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            })
            .await
            .unwrap();

        db.collection::<UserServiceConnection>(USER_SERVICE_CONNECTIONS)
            .insert_one(UserServiceConnection {
                secret_context_versions: Default::default(),
                id: Uuid::new_v4().to_string(),
                user_id: actor_id.to_string(),
                service_id: actor_service_id.clone(),
                credential_encrypted: Some(vec![22, 23, 24]),
                credential_type: Some("api_key".to_string()),
                credential_label: Some("Connection secret fixture".to_string()),
                metadata: None,
                is_active: true,
                state_version: 1,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            })
            .await
            .unwrap();

        let token = jwt::generate_delegated_access_token(
            &state.jwt_keys,
            &state.config,
            &actor_id,
            "proxy:* account:read",
            "aevatar",
            jwt::DELEGATED_TOKEN_TTL_SECS,
            None,
        )
        .unwrap();
        let rollback_token = jwt::generate_delegated_access_token(
            &state.jwt_keys,
            &state.config,
            &actor_id,
            WIDE_PROXY_SCOPE,
            "aevatar",
            jwt::DELEGATED_TOKEN_TTL_SECS,
            None,
        )
        .unwrap();
        let (_, private) = crate::routes::build_router();
        let app = private.with_state(state);

        let response_paths = vec![
            "/api/v1/users/me".to_string(),
            "/api/v1/keys".to_string(),
            format!("/api/v1/keys/{actor_service_id}"),
            "/api/v1/api-keys".to_string(),
            format!("/api/v1/api-keys/{actor_api_key_id}/bindings"),
            "/api/v1/nodes".to_string(),
            "/api/v1/catalog".to_string(),
            "/api/v1/user-services".to_string(),
            "/api/v1/endpoints".to_string(),
            "/api/v1/orgs".to_string(),
            format!("/api/v1/orgs/{visible_org_id}"),
            "/api/v1/sessions".to_string(),
            "/api/v1/providers".to_string(),
            "/api/v1/providers/my-tokens".to_string(),
            format!("/api/v1/providers/{provider_id}"),
            format!("/api/v1/providers/{provider_id}/credentials"),
            "/api/v1/notifications/devices".to_string(),
            format!("/api/v1/developer/oauth-clients/{oauth_client_id}"),
            "/api/v1/service-pools".to_string(),
            format!("/api/v1/service-pools/{service_pool_id}"),
            "/api/v1/connections".to_string(),
            "/api/v1/approvals/requests".to_string(),
            "/api/v1/approvals/grants".to_string(),
            "/api/v1/approvals/service-configs".to_string(),
        ];
        let mut response_json = Vec::new();
        for path in &response_paths {
            let response = delegated_router_response(&app, Method::GET, path, &token).await;
            assert_eq!(response.status(), StatusCode::OK, "GET {path}");
            let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_delegated_response_has_no_secret_fields(&json);
            let serialized = serde_json::to_string(&json).unwrap();
            for fixture in [
                raw_credential,
                actor_api_hash,
                actor_node_auth_hash,
                actor_node_signing_hash,
                oauth_client_hash,
            ] {
                assert!(
                    !serialized.contains(fixture),
                    "GET {path} exposed fixture {fixture}"
                );
            }
            response_json.push((path.as_str(), serialized));
        }

        let orgs = response_json
            .iter()
            .find(|(path, _)| *path == "/api/v1/orgs")
            .unwrap()
            .1
            .as_str();
        assert!(orgs.contains(&visible_org_id.to_string()));
        assert!(!orgs.contains(&hidden_org_id.to_string()));

        let services = response_json
            .iter()
            .find(|(path, _)| *path == "/api/v1/user-services")
            .unwrap()
            .1
            .as_str();
        assert!(services.contains(&actor_service_id));
        assert!(services.contains(&visible_org_service_id));
        assert!(!services.contains(&hidden_org_service_id));

        let invite_path = format!("/api/v1/orgs/{visible_org_id}/invites");
        let invite_response =
            delegated_router_response(&app, Method::GET, &invite_path, &token).await;
        assert_eq!(invite_response.status(), StatusCode::FORBIDDEN);
        let invite_body = to_bytes(invite_response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(!String::from_utf8_lossy(&invite_body).contains(invite_nonce));

        for path in [
            format!("/api/v1/api-keys/{other_api_key_id}"),
            format!("/api/v1/nodes/{other_node_id}"),
        ] {
            let response = delegated_router_response(&app, Method::GET, &path, &token).await;
            assert!(
                matches!(
                    response.status(),
                    StatusCode::NOT_FOUND | StatusCode::FORBIDDEN
                ),
                "cross-user GET {path} returned {}",
                response.status()
            );
        }

        for (method, path) in [
            (Method::POST, "/api/v1/keys".to_string()),
            (Method::PUT, "/api/v1/users/me".to_string()),
            (
                Method::POST,
                format!("/api/v1/api-keys/{actor_api_key_id}/rotate"),
            ),
            (
                Method::DELETE,
                format!("/api/v1/api-keys/{actor_api_key_id}"),
            ),
        ] {
            let response = delegated_router_response(&app, method.clone(), &path, &token).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{method} {path}");
        }

        let response =
            delegated_router_response(&app, Method::GET, "/api/v1/keys", &rollback_token).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let encoded_proxy_path = "/api/v1/proxy/s/actor-service/a%2Fb";
        let response =
            delegated_router_response(&app, Method::GET, encoded_proxy_path, &rollback_token).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(!String::from_utf8_lossy(&body).contains(DELEGATED_ENDPOINT_FORBIDDEN));

        let actor_node = delegated_router_response(
            &app,
            Method::GET,
            &format!("/api/v1/nodes/{actor_node_id}"),
            &token,
        )
        .await;
        assert_eq!(actor_node.status(), StatusCode::OK);
    }

    #[test]
    fn extract_request_user_agent_returns_header_value() {
        let parts = request_parts_with_headers(&[(header::USER_AGENT.as_str(), "NyxID CLI/0.6.0")]);

        assert_eq!(
            extract_request_user_agent(&parts),
            Some("NyxID CLI/0.6.0".to_string())
        );
    }

    #[test]
    fn extract_request_user_agent_returns_none_when_absent() {
        let parts = request_parts_with_headers(&[]);

        assert_eq!(extract_request_user_agent(&parts), None);
    }

    #[tokio::test]
    async fn validate_dpop_bound_access_requires_dpop_header() {
        let Some(db) = crate::test_utils::connect_test_database("auth_dpop_missing").await else {
            return;
        };
        let state = crate::test_utils::test_app_state(db);
        let parts = request_parts_with_headers(&[]);

        let err = validate_dpop_bound_access(&parts, &state, "expected-jkt")
            .await
            .expect_err("missing DPoP");

        assert!(matches!(err, AppError::Unauthorized(message) if message == "DPoP proof required"));
    }

    #[tokio::test]
    async fn ordinary_api_key_auth_does_not_read_assistant_credentials() {
        let reads = Arc::new(Mutex::new(Vec::<String>::new()));
        let recorded = reads.clone();
        let handler = EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event
                && let Ok(collection) = event.command.get_str("find")
            {
                recorded.lock().unwrap().push(collection.to_owned());
            }
        });
        let Some(db) = crate::test_utils::connect_test_database_with_command_handler(
            "auth_ordinary_key_no_fence_read",
            handler,
        )
        .await
        else {
            return;
        };

        let user_id = Uuid::new_v4().to_string();
        db.collection(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &user_id,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let created = crate::services::key_service::create_api_key(
            &db,
            &user_id,
            "ordinary-auth",
            "proxy",
            None,
            None,
            None,
            None,
            Some(true),
            Some(false),
            Some(true),
            None,
            None,
            Some("codex"),
            None,
        )
        .await
        .unwrap();
        reads.lock().unwrap().clear();

        let auth = crate::services::key_service::get_api_key(&db, &user_id, &created.id)
            .await
            .unwrap();
        api_key_auth_user(&db, &auth, None, None, None)
            .await
            .expect("ordinary API key authentication");

        {
            let reads = reads.lock().unwrap();
            assert_eq!(
                reads
                    .iter()
                    .filter(|collection| {
                        collection.as_str()
                            == crate::models::assistant_agent_credential::COLLECTION_NAME
                    })
                    .count(),
                0,
                "ordinary keys must keep the no-read assistant fence fast path"
            );
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn assistant_management_routes_refuse_conversation_keys_with_the_flag_off() {
        let Some(db) =
            crate::test_utils::connect_test_database("auth_assistant_routes_flag_off").await
        else {
            return;
        };
        let user_id = Uuid::new_v4().to_string();
        let auth = AuthUser {
            execution_enrolled: false,
            execution_permission: None,
            mfa_assured: false,
            mfa_enabled: None,
            assistant_turn_fence: Some(Box::new(
                crate::services::assistant_acknowledgement_service::AssistantTurnFence {
                    guild: None,
                    channel_adapter_origin: None,
                    invocation_id: None,
                    invocation_controlled: false,
                    platform_thread: false,
                    platform_origin: None,
                    conversation_id: "conversation".into(),
                    turn_id: Some("turn".into()),
                    turn_live: true,
                    turn_stopped: false,
                },
            )),
            user_id: Uuid::parse_str(&user_id).unwrap(),
            ..test_auth_user(AuthMethod::ApiKey, "proxy")
        };
        for path in [
            "/api/v1/assistant/nyxagent/agents/a/grants",
            "/api/v1/assistant/nyxagent/settings",
            "/api/v1/assistant/nyxagent/channels",
            "/assistant/nyxagent/agents/a/destroy",
        ] {
            assert!(
                matches!(
                    auth.ensure_conversation_key_route_if_enabled_with_method(
                        &db,
                        &Method::GET,
                        path,
                    )
                    .await,
                    Err(AppError::Forbidden(_))
                ),
                "{path}"
            );
        }
        // Attachment reads stay available, and other routes keep their
        // flag-off behavior.
        assert!(
            auth.ensure_conversation_key_route_if_enabled_with_method(
                &db,
                &Method::GET,
                "/api/v1/assistant/nyxagent/conversations/c/attachments/a",
            )
            .await
            .is_ok()
        );
        assert!(
            auth.ensure_conversation_key_route_if_enabled_with_method(
                &db,
                &Method::GET,
                "/api/v1/users/me",
            )
            .await
            .is_ok()
        );
        // Ordinary keys are not conversation keys.
        let ordinary = test_auth_user(AuthMethod::ApiKey, "proxy");
        assert!(
            ordinary
                .ensure_conversation_key_route_if_enabled_with_method(
                    &db,
                    &Method::GET,
                    "/api/v1/assistant/nyxagent/settings"
                )
                .await
                .is_ok()
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn live_turn_gate_flag_controls_fence_enforcement() {
        let Some(db) = crate::test_utils::connect_test_database("auth_live_turn_flag").await else {
            return;
        };
        let user_id = Uuid::new_v4().to_string();
        db.collection(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &user_id,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let mut auth = AuthUser {
            execution_enrolled: false,
            execution_permission: None,
            mfa_assured: false,
            mfa_enabled: None,
            assistant_turn_fence: Some(Box::new(
                crate::services::assistant_acknowledgement_service::AssistantTurnFence {
                    guild: None,
                    channel_adapter_origin: None,
                    invocation_id: None,
                    invocation_controlled: false,
                    platform_thread: false,
                    platform_origin: None,
                    conversation_id: "conversation".into(),
                    turn_id: None,
                    turn_live: false,
                    turn_stopped: false,
                },
            )),
            user_id: Uuid::parse_str(&user_id).unwrap(),
            ..test_auth_user(AuthMethod::ApiKey, "proxy")
        };

        assert!(
            auth.ensure_live_assistant_turn(&db, "test").await.is_ok(),
            "the rollout flag is off by default"
        );
        assert!(
            auth.ensure_conversation_key_route_if_enabled_with_method(
                &db,
                &Method::GET,
                "/api/v1/users/me",
            )
            .await
            .is_ok(),
            "route restrictions must preserve legacy behavior while the flag is off"
        );
        crate::services::security_readiness_service::ready_test_replica(&db).await;
        crate::services::feature_flag_service::set_platform_override(
            &db,
            crate::services::feature_flag_service::ASSISTANT_LIVE_TURN_GATE_FLAG_KEY,
            &crate::services::feature_flag_service::FlagTarget::Global,
            true,
            &user_id,
        )
        .await
        .unwrap();
        assert!(
            auth.ensure_conversation_key_route_if_enabled_with_method(
                &db,
                &Method::GET,
                "/api/v1/users/me",
            )
            .await
            .is_ok()
        );
        assert!(
            auth.ensure_conversation_key_route_if_enabled_with_method(
                &db,
                &Method::GET,
                "/api/v1/assistant-attachments/attachment/content",
            )
            .await
            .is_ok(),
            "NyxAgent image fetches must remain in the execution route set"
        );
        assert!(matches!(
            auth.ensure_live_assistant_turn(&db, "test").await,
            Err(AppError::AssistantTurnRequired)
        ));
        auth.assistant_turn_fence.as_mut().unwrap().turn_live = true;
        for path in [
            "/api/v1/llm/provider-a/v1/responses",
            "/api/v1/proxy/s/provider-b/v1/responses/compact",
            "/api/v1/mcp",
            "/api/v1/assistant-attachments/attachment/content",
        ] {
            assert!(
                auth.ensure_conversation_key_route_if_enabled_with_method(&db, &Method::GET, path)
                    .await
                    .is_ok(),
                "NyxAgent endpoint must remain reachable with a live turn: {path}"
            );
        }
        db.drop().await.unwrap();
    }

    #[test]
    fn parse_cookie_single() {
        assert_eq!(
            parse_cookie("nyx_session=abc123", "nyx_session"),
            Some("abc123")
        );
    }

    #[test]
    fn parse_cookie_multiple() {
        let header = "theme=dark; nyx_session=token123; lang=en";
        assert_eq!(parse_cookie(header, "nyx_session"), Some("token123"));
        assert_eq!(parse_cookie(header, "theme"), Some("dark"));
        assert_eq!(parse_cookie(header, "lang"), Some("en"));
    }

    #[test]
    fn parse_cookie_missing() {
        assert_eq!(parse_cookie("other=value", "nyx_session"), None);
    }

    #[test]
    fn parse_cookie_empty_header() {
        assert_eq!(parse_cookie("", "nyx_session"), None);
    }

    #[test]
    fn parse_cookie_with_spaces() {
        let header = " nyx_session = abc123 ; theme = dark ";
        assert_eq!(parse_cookie(header, "nyx_session"), Some("abc123"));
        assert_eq!(parse_cookie(header, "theme"), Some("dark"));
    }

    #[test]
    fn parse_cookie_value_with_equals() {
        // Cookie values can contain '=' (e.g. base64 tokens)
        let header = "nyx_session=abc=def=";
        // split_once only splits on first '=', so value is "abc=def="
        assert_eq!(parse_cookie(header, "nyx_session"), Some("abc=def="));
    }

    #[test]
    fn session_cookie_name_constant() {
        assert_eq!(SESSION_COOKIE_NAME, "nyx_session");
    }

    #[test]
    fn access_token_cookie_name_constant() {
        assert_eq!(ACCESS_TOKEN_COOKIE_NAME, "nyx_access_token");
    }

    #[test]
    fn api_key_auth_includes_key_identity() {
        let user = AuthUser {
            execution_enrolled: false,
            execution_permission: None,
            mfa_assured: false,
            mfa_enabled: None,
            org_agent_access: None,
            assistant_group_id: None,
            assistant_agent_owner_id: None,
            assistant_operation_scopes: Default::default(),
            assistant_turn_fence: None,
            assistant_chat: None,
            user_id: Uuid::new_v4(),
            session_id: None,
            scope: "read proxy".to_string(),
            acting_client_id: None,
            oauth_client_id: None,
            token_jti: None,
            oauth_lineage: None,
            approval_owner_user_id: None,
            auth_method: AuthMethod::ApiKey,
            allow_all_services: false,
            allow_all_nodes: true,
            allowed_service_ids: vec!["svc-1".to_string()],
            resource_uris: None,
            allowed_node_ids: vec![],
            api_key_id: Some("key-uuid-123".to_string()),
            api_key_name: Some("coding-agent".to_string()),
            api_key_credential_id: None,
            api_key_purpose: ApiKeyPurpose::General,
            rate_limit_per_second: None,
            rate_limit_burst: None,
            ip_address: None,
            user_agent: None,
        };
        assert_eq!(user.api_key_id.as_deref(), Some("key-uuid-123"));
        assert_eq!(user.api_key_name.as_deref(), Some("coding-agent"));
    }

    #[test]
    fn non_api_key_auth_has_no_key_identity() {
        let user = test_auth_user(AuthMethod::Session, "");
        assert!(user.api_key_id.is_none());
        assert!(user.api_key_name.is_none());
    }

    #[test]
    fn conversation_keys_are_restricted_to_execution_routes() {
        let mut user = test_auth_user(AuthMethod::ApiKey, "proxy");
        user.assistant_turn_fence = Some(Box::new(
            crate::services::assistant_acknowledgement_service::AssistantTurnFence {
                guild: None,
                channel_adapter_origin: None,
                invocation_id: None,
                invocation_controlled: false,
                platform_thread: false,
                platform_origin: None,
                conversation_id: "conversation".into(),
                turn_id: Some("turn".into()),
                turn_live: true,
                turn_stopped: false,
            },
        ));

        for path in [
            "/api/v1/proxy/service/path",
            "/api/v1/llm/provider",
            "/api/v1/keys",
            "/api/v1/users/me",
            "/users/me",
            "/api/v1/monitoring/invocation-diagnostics",
            "/api/v1/oracle/pools/pool/tasks",
            "/api/v1/approvals/exact-service/requests/request/redeem",
            "/api/v1/assistant-attachments/attachment/content",
            "/api/v1/assistant/nyxagent/conversations/conversation/attachments/id",
            "/api/v1/assistant/nyxagent/groups/group/attachments/id",
            "/api/v1/mcp/config",
            "/mcp",
        ] {
            assert!(
                user.ensure_conversation_key_route_with_method(&Method::GET, path)
                    .is_ok(),
                "execution route should remain available: {path}"
            );
        }
        assert!(
            user.ensure_conversation_key_route_with_method(&Method::GET, "/api/v1/keys")
                .is_ok()
        );
        assert!(
            user.ensure_conversation_key_route_with_method(&Method::POST, "/api/v1/keys")
                .is_err()
        );
        for method in [Method::HEAD, Method::POST, Method::PUT, Method::DELETE] {
            assert!(
                user.ensure_conversation_key_route_with_method(&method, "/api/v1/users/me")
                    .is_err(),
                "only GET can use conversation-key current identity"
            );
        }
        for path in [
            "/api/v1/users/me/quick-access",
            "/api/v1/assistant/agents",
            "/api/v1/channel-relay/conversations",
            "/api/v1/channel-relay/reply",
            "/api/v1/channel-events",
        ] {
            assert!(
                user.ensure_conversation_key_route_with_method(&Method::GET, path)
                    .is_err(),
                "management/channel route must reject conversation keys: {path}"
            );
        }
    }

    #[test]
    fn conversation_detail_reads_match_only_get_with_one_route_segment() {
        for prefix in ["", "/api/v1"] {
            for resource in ["keys", "catalog"] {
                let detail = format!("{prefix}/{resource}/entry");
                assert!(is_conversation_detail_read(&Method::GET, &detail));
                for method in [
                    Method::HEAD,
                    Method::POST,
                    Method::PUT,
                    Method::PATCH,
                    Method::DELETE,
                    Method::OPTIONS,
                    Method::TRACE,
                    Method::CONNECT,
                ] {
                    assert!(!is_conversation_detail_read(&method, &detail));
                }
                for tail in ["", "/", "/entry/", "/entry/child", "/entry/child/deeper"] {
                    assert!(!is_conversation_detail_read(
                        &Method::GET,
                        &format!("{prefix}/{resource}{tail}"),
                    ));
                }
            }
        }
        assert!(!is_conversation_detail_read(&Method::GET, "/keysets/entry"));
        assert!(!is_conversation_detail_read(
            &Method::GET,
            "/api/v1/api/v1/catalog/entry",
        ));
    }

    #[test]
    fn ordinary_keys_have_no_conversation_route_restriction() {
        let user = test_auth_user(AuthMethod::ApiKey, "proxy");
        assert!(
            user.ensure_conversation_key_route_with_method(&Method::GET, "/api/v1/users/me")
                .is_ok()
        );
    }

    #[test]
    fn conversation_fence_requires_a_live_non_stopped_turn() {
        let base = crate::services::assistant_acknowledgement_service::AssistantTurnFence {
            guild: None,
            channel_adapter_origin: None,
            invocation_id: None,
            invocation_controlled: false,
            platform_thread: false,
            platform_origin: None,
            conversation_id: "conversation".into(),
            turn_id: Some("turn".into()),
            turn_live: true,
            turn_stopped: false,
        };
        assert!(base.require_live().is_ok());
        for fence in [
            crate::services::assistant_acknowledgement_service::AssistantTurnFence {
                invocation_id: None,
                invocation_controlled: false,
                turn_live: false,
                ..base.clone()
            },
            crate::services::assistant_acknowledgement_service::AssistantTurnFence {
                invocation_id: None,
                invocation_controlled: false,
                turn_stopped: true,
                ..base.clone()
            },
        ] {
            assert!(matches!(
                fence.require_live(),
                Err(AppError::AssistantTurnRequired)
            ));
        }
        assert_eq!(
            (crate::services::assistant_acknowledgement_service::AssistantTurnFence {
                invocation_id: None,
                invocation_controlled: false,
                turn_id: None,
                turn_live: false,
                turn_stopped: true,
                ..base.clone()
            })
            .refusal_reason(),
            "idle"
        );
        assert_eq!(
            (crate::services::assistant_acknowledgement_service::AssistantTurnFence {
                invocation_id: None,
                invocation_controlled: false,
                turn_live: false,
                turn_stopped: true,
                ..base.clone()
            })
            .refusal_reason(),
            "stopped"
        );
        assert_eq!(
            (crate::services::assistant_acknowledgement_service::AssistantTurnFence {
                invocation_id: None,
                invocation_controlled: false,
                turn_live: false,
                turn_stopped: false,
                ..base
            })
            .refusal_reason(),
            "expired"
        );
    }

    #[test]
    fn proxy_resolution_user_id_uses_service_account_owner_when_present() {
        let mut user = test_auth_user(AuthMethod::ServiceAccount, "proxy");
        let service_account_id = user.user_id.to_string();
        let owner_id = Uuid::new_v4().to_string();
        user.approval_owner_user_id = Some(owner_id.clone());

        assert_eq!(user.proxy_resolution_user_id(), owner_id);
        assert_eq!(user.user_id.to_string(), service_account_id);
    }

    #[test]
    fn proxy_resolution_user_id_uses_subject_for_service_account_without_owner() {
        let user = test_auth_user(AuthMethod::ServiceAccount, "proxy");

        assert_eq!(user.proxy_resolution_user_id(), user.user_id.to_string());
    }

    #[test]
    fn proxy_resolution_user_id_uses_subject_for_non_service_account() {
        let mut user = test_auth_user(AuthMethod::ApiKey, "proxy");
        user.approval_owner_user_id = Some(Uuid::new_v4().to_string());

        assert_eq!(user.proxy_resolution_user_id(), user.user_id.to_string());
    }

    #[test]
    fn session_auth_can_use_proxy_without_scope() {
        let auth_user = test_auth_user(AuthMethod::Session, "");

        assert!(auth_user.can_use_rest_proxy());
        assert!(auth_user.can_use_llm_proxy());
    }

    #[test]
    fn access_tokens_require_proxy_scope_for_rest_proxy() {
        let auth_user = test_auth_user(AuthMethod::AccessToken, "openid profile email");

        assert!(!auth_user.can_use_rest_proxy());
        assert!(auth_user.ensure_rest_proxy_access().is_err());
    }

    #[test]
    fn delegated_llm_scope_does_not_grant_rest_proxy() {
        let auth_user = test_auth_user(AuthMethod::Delegated, "llm:proxy");

        assert!(!auth_user.can_use_rest_proxy());
        assert!(auth_user.can_use_llm_proxy());
    }

    #[test]
    fn api_key_proxy_scope_grants_proxy_and_llm_access() {
        let auth_user = test_auth_user(AuthMethod::ApiKey, "read proxy");

        assert!(auth_user.can_use_rest_proxy());
        assert!(auth_user.can_use_llm_proxy());
    }

    // L1: Tests for delegated token detection (C1 fix)

    #[test]
    fn is_jwt_delegated_detects_delegated_token() {
        // Build a fake JWT payload with delegated: true
        let payload = serde_json::json!({
            "sub": "user-123",
            "delegated": true,
            "act": { "sub": "client-1" }
        });
        let payload_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&payload).unwrap());
        let fake_jwt = format!("eyJhbGciOiJSUzI1NiJ9.{payload_b64}.fake_sig");
        assert!(is_jwt_delegated(&fake_jwt));
    }

    #[test]
    fn is_jwt_delegated_passes_normal_token() {
        let payload = serde_json::json!({
            "sub": "user-123",
            "scope": "openid profile"
        });
        let payload_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&payload).unwrap());
        let fake_jwt = format!("eyJhbGciOiJSUzI1NiJ9.{payload_b64}.fake_sig");
        assert!(!is_jwt_delegated(&fake_jwt));
    }

    #[test]
    fn is_jwt_delegated_handles_invalid_jwt() {
        assert!(!is_jwt_delegated("not-a-jwt"));
        assert!(!is_jwt_delegated(""));
        assert!(!is_jwt_delegated("a.b"));
        assert!(!is_jwt_delegated("a.!!!invalid_base64!!!.c"));
    }

    // Tests for service account token detection

    #[test]
    fn is_jwt_service_account_detects_sa_token() {
        let payload = serde_json::json!({
            "sub": "sa-id-123",
            "sa": true
        });
        let payload_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&payload).unwrap());
        let fake_jwt = format!("eyJhbGciOiJSUzI1NiJ9.{payload_b64}.fake_sig");
        assert!(is_jwt_service_account(&fake_jwt));
    }

    #[test]
    fn is_jwt_service_account_passes_normal_token() {
        let payload = serde_json::json!({
            "sub": "user-123",
            "scope": "openid profile"
        });
        let payload_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&payload).unwrap());
        let fake_jwt = format!("eyJhbGciOiJSUzI1NiJ9.{payload_b64}.fake_sig");
        assert!(!is_jwt_service_account(&fake_jwt));
    }

    #[test]
    fn is_jwt_service_account_false_when_sa_is_false() {
        let payload = serde_json::json!({
            "sub": "sa-id-123",
            "sa": false
        });
        let payload_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&payload).unwrap());
        let fake_jwt = format!("eyJhbGciOiJSUzI1NiJ9.{payload_b64}.fake_sig");
        assert!(!is_jwt_service_account(&fake_jwt));
    }

    #[test]
    fn is_jwt_service_account_handles_invalid_jwt() {
        assert!(!is_jwt_service_account("not-a-jwt"));
        assert!(!is_jwt_service_account(""));
        assert!(!is_jwt_service_account("a.b"));
    }

    #[test]
    fn is_jwt_delegated_false_when_delegated_is_false() {
        let payload = serde_json::json!({
            "sub": "user-123",
            "delegated": false
        });
        let payload_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&payload).unwrap());
        let fake_jwt = format!("eyJhbGciOiJSUzI1NiJ9.{payload_b64}.fake_sig");
        assert!(!is_jwt_delegated(&fake_jwt));
    }

    #[test]
    fn service_account_request_detection_uses_bearer_header() {
        let payload = serde_json::json!({
            "sub": "sa-id-123",
            "sa": true
        });
        let payload_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&payload).unwrap());
        let fake_jwt = format!("eyJhbGciOiJSUzI1NiJ9.{payload_b64}.fake_sig");
        let request = Request::builder()
            .header(header::AUTHORIZATION, format!("Bearer {fake_jwt}"))
            .body(Body::empty())
            .unwrap();

        assert!(is_service_account_request(&request));
    }

    #[test]
    fn service_account_request_detection_ignores_legacy_access_cookie() {
        let payload = serde_json::json!({
            "sub": "sa-id-123",
            "sa": true
        });
        let payload_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&payload).unwrap());
        let fake_jwt = format!("eyJhbGciOiJSUzI1NiJ9.{payload_b64}.fake_sig");
        let request = Request::builder()
            .header(
                header::COOKIE,
                format!("{ACCESS_TOKEN_COOKIE_NAME}={fake_jwt}"),
            )
            .body(Body::empty())
            .unwrap();

        assert!(!is_service_account_request(&request));
    }

    #[test]
    fn api_key_management_write_routes_require_write_scope() {
        let user = test_auth_user(AuthMethod::ApiKey, "read proxy");
        let write_routes = [
            (Method::POST, "/api/v1/api-keys"),
            (Method::POST, "/api/v1/api-keys/key-1/rotate"),
            (Method::POST, "/api/v1/keys"),
            (Method::PUT, "/api/v1/keys/key-1"),
            (Method::DELETE, "/api/v1/keys/key-1"),
            (Method::PUT, "/api/v1/endpoints/endpoint-1"),
            (Method::DELETE, "/api/v1/endpoints/endpoint-1"),
            (Method::PUT, "/api/v1/api-keys/external/key-1"),
            (Method::DELETE, "/api/v1/api-keys/external/key-1"),
            (Method::PUT, "/api/v1/user-services/service-1"),
            (Method::DELETE, "/api/v1/user-services/service-1"),
        ];

        for (method, path) in write_routes {
            assert!(
                api_key_management_write_requires_scope(&method, path),
                "{method:?} {path} should require write scope"
            );
            assert!(
                user.ensure_management_write_scope(&method, path).is_err(),
                "{method:?} {path} should reject read-only API key auth"
            );
        }
    }

    #[test]
    fn api_key_write_or_admin_scope_can_use_management_write_routes() {
        let write_user = test_auth_user(AuthMethod::ApiKey, "read write");
        let admin_user = test_auth_user(AuthMethod::ApiKey, "read admin");

        for user in [write_user, admin_user] {
            assert!(
                user.ensure_management_write_scope(&Method::POST, "/api/v1/keys")
                    .is_ok()
            );
            assert!(
                user.ensure_management_write_scope(&Method::PUT, "/api/v1/api-keys/external/key-1")
                    .is_ok()
            );
        }
    }

    #[test]
    fn api_key_read_and_operational_routes_do_not_require_management_write_scope() {
        let user = test_auth_user(AuthMethod::ApiKey, "read proxy");
        let allowed_routes = [
            (Method::GET, "/api/v1/keys"),
            (Method::GET, "/api/v1/api-keys/external"),
            (Method::POST, "/api/v1/proxy/s/openai/v1/chat/completions"),
            (Method::POST, "/api/v1/llm/gateway/v1/chat/completions"),
            (Method::POST, "/api/v1/channel-relay/reply"),
            (Method::POST, "/api/v1/channel-events/conversation-1"),
            (Method::POST, "/api/v1/ssh/service-1/exec"),
            (Method::POST, "/api/v1/monitoring/invocation-diagnostics"),
            (Method::POST, "/api/v1/workspace-requests"),
            (Method::POST, "/oauth/token"),
        ];

        for (method, path) in allowed_routes {
            assert!(
                !api_key_management_write_requires_scope(&method, path),
                "{method:?} {path} should not use management write-scope gating"
            );
            assert!(
                user.ensure_management_write_scope(&method, path).is_ok(),
                "{method:?} {path} should not reject at the management scope layer"
            );
        }
    }

    #[test]
    fn api_key_read_only_cannot_write() {
        let user = test_auth_user(AuthMethod::ApiKey, "read");
        assert!(!user.can_write());
        assert!(user.ensure_write_scope().is_err());
    }

    #[test]
    fn api_key_read_proxy_cannot_write() {
        let user = test_auth_user(AuthMethod::ApiKey, "read proxy");
        assert!(!user.can_write());
        assert!(user.ensure_write_scope().is_err());
    }

    #[test]
    fn api_key_write_scope_can_write() {
        let user = test_auth_user(AuthMethod::ApiKey, "read write");
        assert!(user.can_write());
        assert!(user.ensure_write_scope().is_ok());
    }

    #[test]
    fn api_key_admin_scope_can_write() {
        let user = test_auth_user(AuthMethod::ApiKey, "read admin");
        assert!(user.can_write());
        assert!(user.ensure_write_scope().is_ok());
    }

    #[test]
    fn session_auth_can_write_without_scope() {
        let user = test_auth_user(AuthMethod::Session, "");
        assert!(user.can_write());
        assert!(user.ensure_write_scope().is_ok());
    }

    #[test]
    fn access_token_can_write_without_scope() {
        let user = test_auth_user(AuthMethod::AccessToken, "openid profile");
        assert!(user.can_write());
        assert!(user.ensure_write_scope().is_ok());
    }

    #[test]
    fn delegated_token_can_write_without_scope() {
        let user = test_auth_user(AuthMethod::Delegated, "openid");
        assert!(user.can_write());
        assert!(user.ensure_write_scope().is_ok());
    }

    #[test]
    fn service_account_can_write_without_scope() {
        let user = test_auth_user(AuthMethod::ServiceAccount, "");
        assert!(user.can_write());
        assert!(user.ensure_write_scope().is_ok());
    }

    // -- scope_contains / scope helpers --

    #[test]
    fn scope_contains_finds_single_scope() {
        assert!(scope_contains("proxy", "proxy"));
    }

    #[test]
    fn scope_contains_finds_scope_in_list() {
        assert!(scope_contains("read proxy write", "proxy"));
        assert!(scope_contains("read proxy write", "read"));
        assert!(scope_contains("read proxy write", "write"));
    }

    #[test]
    fn scope_contains_rejects_missing_scope() {
        assert!(!scope_contains("read proxy", "write"));
    }

    #[test]
    fn scope_contains_rejects_partial_match() {
        assert!(!scope_contains("proxy:*", "proxy"));
        assert!(!scope_contains("proxy", "proxy:*"));
    }

    #[test]
    fn scope_contains_handles_empty_scopes() {
        assert!(!scope_contains("", "proxy"));
    }

    #[test]
    fn scope_contains_handles_extra_whitespace() {
        assert!(scope_contains("  read   proxy   write  ", "proxy"));
    }

    #[test]
    fn scope_allows_rest_proxy_with_proxy_scope() {
        assert!(scope_allows_rest_proxy("proxy"));
        assert!(scope_allows_rest_proxy("read proxy"));
    }

    #[test]
    fn scope_allows_rest_proxy_with_wide_scope() {
        assert!(scope_allows_rest_proxy("proxy:*"));
        assert!(scope_allows_rest_proxy("read proxy:*"));
    }

    #[test]
    fn scope_allows_rest_proxy_rejects_llm_only() {
        assert!(!scope_allows_rest_proxy("llm:proxy"));
        assert!(!scope_allows_rest_proxy("read write"));
    }

    #[test]
    fn scope_allows_llm_proxy_with_any_proxy_scope() {
        assert!(scope_allows_llm_proxy("proxy"));
        assert!(scope_allows_llm_proxy("proxy:*"));
        assert!(scope_allows_llm_proxy("llm:proxy"));
    }

    #[test]
    fn scope_allows_llm_proxy_rejects_non_proxy() {
        assert!(!scope_allows_llm_proxy("read write"));
        assert!(!scope_allows_llm_proxy("admin"));
    }

    // -- path_matches_prefix --

    #[test]
    fn path_matches_prefix_exact() {
        assert!(path_matches_prefix("/api/v1", "/api/v1"));
    }

    #[test]
    fn path_matches_prefix_with_subpath() {
        assert!(path_matches_prefix("/api/v1/keys", "/api/v1"));
        assert!(path_matches_prefix("/api/v1/keys/abc", "/api/v1"));
    }

    #[test]
    fn path_matches_prefix_rejects_partial_segment() {
        // "/api/v1extra" should NOT match prefix "/api/v1"
        assert!(!path_matches_prefix("/api/v1extra", "/api/v1"));
    }

    #[test]
    fn path_matches_prefix_rejects_unrelated() {
        assert!(!path_matches_prefix("/other/path", "/api/v1"));
    }

    #[test]
    fn public_keys_cannot_enter_any_ordinary_route_even_with_wide_scopes() {
        let mut key = delegated_fixture_api_key("key", "owner", "hash");
        key.purpose = ApiKeyPurpose::PublicNyxbot;
        key.scopes = "proxy proxy:all llm:proxy account:read admin".into();
        for path in [
            "/mcp",
            "/api/v1/mcp",
            "/api/v1/proxy/s/llm-openai/v1/responses",
            "/api/v1/llm/openai/v1/responses",
            "/api/v1/llm/gateway/v1/responses",
            "/api/v1/llm/status",
            "/api/v1/llm/pools",
            "/api/v1/api-keys",
            "/api/v1/assistant/nyxagent/turns",
        ] {
            assert!(ensure_api_key_purpose_route(&key, path).is_err(), "{path}");
        }
        let mut auth = test_auth_user(AuthMethod::ApiKey, "proxy proxy:all llm:proxy");
        auth.api_key_purpose = ApiKeyPurpose::PublicNyxbot;
        assert!(auth.ensure_rest_proxy_access().is_err());
        assert!(auth.ensure_llm_proxy_access().is_err());
    }

    #[test]
    fn personal_binding_and_link_protocol_reads_are_human_only() {
        for path in [
            "/api/v1/platform-personal-bindings",
            "/api/v1/platform-personal-bindings/id",
            "/api/v1/platform-personal-links",
            "/api/v1/platform-personal-links/id/status",
            "/api/v1/admin/usage/analytics",
            "/api/v1/admin/usage/analytics/batch",
        ] {
            assert!(delegated_read_denied_path(path), "{path}");
            assert!(!delegated_request_allowed(
                &Method::GET,
                path,
                &HeaderMap::new(),
                "account:read"
            ));
        }
    }

    #[test]
    fn scheduled_keys_are_confined_to_concrete_proxy_execution_routes() {
        let mut key = delegated_fixture_api_key("key-1", "user-1", "hash-1");
        key.purpose = crate::models::api_key::ApiKeyPurpose::ScheduledInvocation;
        key.scheduled_write_enabled = true;

        assert!(ensure_api_key_purpose_route(&key, "/api/v1/proxy/s/service/items").is_ok());
        assert!(ensure_api_key_purpose_route(&key, "/api/v1/proxy/service-id/items").is_ok());
        assert!(ensure_api_key_purpose_route(&key, "/api/v1/proxy/services").is_err());
        assert!(ensure_api_key_purpose_route(&key, "/api/v1/llm/chat/completions").is_err());
        assert!(ensure_api_key_purpose_route(&key, "/api/v1/mcp").is_err());

        key.purpose = crate::models::api_key::ApiKeyPurpose::General;
        assert!(ensure_api_key_purpose_route(&key, "/api/v1/llm/chat/completions").is_ok());
    }

    #[test]
    fn permission_keys_routes_require_exact_execution_namespace() {
        let mut key = delegated_fixture_api_key("key", "owner", "hash");
        key.purpose = ApiKeyPurpose::PermissionBound;
        for path in [
            "/api/v1/permission-execution/mcp",
            "/api/v1/permission-execution/rest/drive/v3/files/x",
        ] {
            assert!(ensure_api_key_purpose_route(&key, path).is_ok());
            assert!(!api_key_management_write_requires_scope(
                &Method::POST,
                path
            ));
            assert!(delegated_read_denied_path(path));
        }
        for path in [
            "/api/v1/proxy/a/b",
            "/api/v1/permission-execution/mcp/extra",
            "/api/v1/permission-execution/restish",
            "/api/v1/permission-keys",
            "/api/v1/auth/agent-key/self",
        ] {
            assert!(ensure_api_key_purpose_route(&key, path).is_err());
        }
    }

    #[test]
    fn native_permission_readback_is_exact_get_only() {
        let mut key = delegated_fixture_api_key("key", "owner", "hash");
        key.purpose = ApiKeyPurpose::PermissionBound;
        let path = format!("/api/v1/approvals/requests/{}/status", Uuid::new_v4());
        assert!(permission_key_execution_readback(&key, &Method::GET, &path));
        assert!(!permission_key_execution_readback(
            &key,
            &Method::POST,
            &path
        ));
        assert!(!permission_key_execution_readback(
            &key,
            &Method::GET,
            &format!("{path}/extra")
        ));
        assert!(!permission_key_execution_readback(
            &key,
            &Method::GET,
            "/api/v1/approvals/requests/no-id/status"
        ));
        assert!(ensure_api_key_purpose_route(&key, &path).is_err());
    }

    // -- approval_requester_type --

    #[test]
    fn approval_requester_type_api_key() {
        let user = test_auth_user(AuthMethod::ApiKey, "proxy");
        assert_eq!(user.approval_requester_type(), Some("api_key"));
    }

    #[test]
    fn approval_requester_type_delegated() {
        let user = test_auth_user(AuthMethod::Delegated, "proxy");
        assert_eq!(user.approval_requester_type(), Some("delegated"));
    }

    #[test]
    fn approval_requester_type_service_account() {
        let user = test_auth_user(AuthMethod::ServiceAccount, "proxy");
        assert_eq!(user.approval_requester_type(), Some("service_account"));
    }

    #[test]
    fn approval_requester_type_access_token() {
        let user = test_auth_user(AuthMethod::AccessToken, "proxy");
        assert_eq!(user.approval_requester_type(), Some("access_token"));
    }

    #[test]
    fn approval_requester_type_relay() {
        let user = test_auth_user(AuthMethod::Relay, "proxy");
        assert_eq!(user.approval_requester_type(), Some("relay"));
    }

    #[test]
    fn approval_requester_type_session_is_none() {
        let user = test_auth_user(AuthMethod::Session, "");
        assert_eq!(user.approval_requester_type(), None);
    }

    // -- approval_requester_id --

    #[test]
    fn approval_requester_id_without_acting_client() {
        let user = test_auth_user(AuthMethod::ApiKey, "proxy");
        assert_eq!(user.approval_requester_id(), user.user_id.to_string());
    }

    #[test]
    fn approval_requester_id_with_acting_client() {
        let mut user = test_auth_user(AuthMethod::Delegated, "proxy");
        user.acting_client_id = Some("client-abc".to_string());
        assert_eq!(user.approval_requester_id(), "client-abc");
    }

    // -- effective_approval_owner_user_id --

    #[test]
    fn effective_approval_owner_defaults_to_user_id() {
        let user = test_auth_user(AuthMethod::Session, "");
        assert_eq!(
            user.effective_approval_owner_user_id(),
            user.user_id.to_string()
        );
    }

    #[test]
    fn effective_approval_owner_uses_override_when_set() {
        let mut user = test_auth_user(AuthMethod::ServiceAccount, "proxy");
        user.approval_owner_user_id = Some("owner-xyz".to_string());
        assert_eq!(user.effective_approval_owner_user_id(), "owner-xyz");
    }

    // -- has_scope --

    #[test]
    fn has_scope_finds_exact_match() {
        let user = test_auth_user(AuthMethod::ApiKey, "read proxy write");
        assert!(user.has_scope("proxy"));
        assert!(user.has_scope("read"));
        assert!(user.has_scope("write"));
    }

    #[test]
    fn has_scope_rejects_absent_scope() {
        let user = test_auth_user(AuthMethod::ApiKey, "read proxy");
        assert!(!user.has_scope("admin"));
        assert!(!user.has_scope("write"));
    }

    // -- ensure_rest_proxy_access / ensure_llm_proxy_access errors --

    #[test]
    fn ensure_rest_proxy_access_error_mentions_expected_scopes() {
        let user = test_auth_user(AuthMethod::ApiKey, "read");
        let err = user.ensure_rest_proxy_access().unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("proxy"),
            "Error should mention proxy scope: {msg}"
        );
    }

    #[test]
    fn ensure_llm_proxy_access_error_mentions_expected_scopes() {
        let user = test_auth_user(AuthMethod::ApiKey, "read");
        let err = user.ensure_llm_proxy_access().unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("llm:proxy") || msg.contains("proxy"),
            "Error should mention LLM scope: {msg}"
        );
    }

    // -- relay auth method bypasses --

    #[test]
    fn relay_auth_method_allows_proxy_with_proxy_scope() {
        let user = test_auth_user(AuthMethod::Relay, "proxy");
        assert!(user.can_use_rest_proxy());
        assert!(user.can_use_llm_proxy());
    }

    #[test]
    fn relay_auth_method_without_proxy_scope_cannot_rest_proxy() {
        let user = test_auth_user(AuthMethod::Relay, "read");
        assert!(!user.can_use_rest_proxy());
    }

    // -- reject_relay_tokens detection (deny-by-default off the proxy surfaces) --

    fn fake_jwt(payload_json: &str) -> String {
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload_json.as_bytes());
        format!("header.{b64}.sig")
    }

    #[test]
    fn routing_hints_share_one_parse_and_follow_authorization_changes() {
        let token = fake_jwt(r#"{"delegated":true,"scope":"account:read","client_id":"client"}"#);
        let mut request = Request::builder()
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let hints = routing_hints(&mut request).unwrap();
        assert!(hints.oauth_client);
        assert_eq!(hints.delegated_scope.as_deref(), Some("account:read"));
        let original = hints.delegated_scope.as_ref().unwrap().as_ptr();
        assert_eq!(
            routing_hints(&mut request)
                .unwrap()
                .delegated_scope
                .as_ref()
                .unwrap()
                .as_ptr(),
            original
        );
        let replacement = fake_jwt(r#"{"relay":true,"sa":true}"#);
        request.headers_mut().insert(
            header::AUTHORIZATION,
            format!("Bearer {replacement}").parse().unwrap(),
        );
        let hints = routing_hints(&mut request).unwrap();
        assert!(hints.relay && hints.service_account);
        assert!(hints.delegated_scope.is_none() && !hints.oauth_client);
        request.headers_mut().remove(header::AUTHORIZATION);
        assert!(routing_hints(&mut request).is_none());
    }

    #[test]
    fn is_jwt_relay_detects_relay_claim() {
        assert!(is_jwt_relay(&fake_jwt(r#"{"relay":true}"#)));
        assert!(!is_jwt_relay(&fake_jwt(r#"{"relay":false}"#)));
        assert!(!is_jwt_relay(&fake_jwt(r#"{"sub":"u1"}"#)));
        assert!(!is_jwt_relay("not-a-jwt"));
        assert!(!is_jwt_relay(""));
    }

    #[test]
    fn is_relay_request_matches_bearer_relay_jwt() {
        let relay = fake_jwt(r#"{"relay":true}"#);
        let req = Request::builder()
            .uri("/api/v1/keys")
            .header("authorization", format!("Bearer {relay}"))
            .body(Body::empty())
            .unwrap();
        assert!(is_relay_request(&req));

        // A normal (non-relay) access token must NOT be treated as relay.
        let non_relay = fake_jwt(r#"{"sub":"u1"}"#);
        let req2 = Request::builder()
            .uri("/api/v1/keys")
            .header("authorization", format!("Bearer {non_relay}"))
            .body(Body::empty())
            .unwrap();
        assert!(!is_relay_request(&req2));

        // No Authorization header at all.
        let req3 = Request::builder()
            .uri("/api/v1/keys")
            .body(Body::empty())
            .unwrap();
        assert!(!is_relay_request(&req3));
    }

    // -- parse_cookie edge cases --

    #[test]
    fn parse_cookie_with_no_value() {
        // "key=" has empty value
        assert_eq!(parse_cookie("nyx_session=", "nyx_session"), Some(""));
    }

    #[test]
    fn parse_cookie_duplicate_keys_returns_first() {
        let header = "nyx_session=first; nyx_session=second";
        assert_eq!(parse_cookie(header, "nyx_session"), Some("first"));
    }

    #[test]
    fn parse_cookie_name_substring_not_matched() {
        let header = "nyx_session_extra=abc";
        assert_eq!(parse_cookie(header, "nyx_session"), None);
    }

    // -- is_jwt_delegated with padded base64 --

    #[test]
    fn is_jwt_delegated_handles_padded_base64() {
        let payload = serde_json::json!({
            "sub": "u",
            "delegated": true
        });
        // Use URL_SAFE (with padding) to produce a padded payload
        let payload_b64 =
            base64::engine::general_purpose::URL_SAFE.encode(serde_json::to_vec(&payload).unwrap());
        let fake_jwt = format!("eyJhbGciOiJSUzI1NiJ9.{payload_b64}.sig");
        assert!(is_jwt_delegated(&fake_jwt));
    }

    #[test]
    fn is_jwt_service_account_handles_padded_base64() {
        let payload = serde_json::json!({
            "sub": "s",
            "sa": true
        });
        let payload_b64 =
            base64::engine::general_purpose::URL_SAFE.encode(serde_json::to_vec(&payload).unwrap());
        let fake_jwt = format!("eyJhbGciOiJSUzI1NiJ9.{payload_b64}.sig");
        assert!(is_jwt_service_account(&fake_jwt));
    }

    // -- management write scope: delegation / relay routes are exempt --

    #[test]
    fn delegation_refresh_route_exempt_from_management_write_scope() {
        assert!(!api_key_management_write_requires_scope(
            &Method::POST,
            "/api/v1/delegation/refresh"
        ));
    }

    #[test]
    fn channel_relay_reply_route_exempt_from_management_write_scope() {
        assert!(!api_key_management_write_requires_scope(
            &Method::POST,
            "/api/v1/channel-relay/reply"
        ));
    }

    #[test]
    fn get_requests_never_require_management_write_scope() {
        assert!(!api_key_management_write_requires_scope(
            &Method::GET,
            "/api/v1/keys"
        ));
        assert!(!api_key_management_write_requires_scope(
            &Method::GET,
            "/api/v1/api-keys"
        ));
    }
    mod storage_size_tests {
        use super::*;

        fn field_size<T>(_: impl FnOnce(&AuthUser) -> &T) -> usize {
            std::mem::size_of::<T>()
        }

        fn future_size<Args, F: std::future::Future>(_: impl FnOnce(Args) -> F) -> usize {
            std::mem::size_of::<F>()
        }

        #[test]
        fn optional_turn_fence_keeps_auth_user_storage_bounded() {
            use crate::handlers::providers::{UpdateProviderRequest, update_provider};

            type UpdateProviderArgs = (AppState, AuthUser, String, UpdateProviderRequest);

            let auth_bytes = std::mem::size_of::<AuthUser>();
            let fence_slot_bytes = field_size(|auth| &auth.assistant_turn_fence);
            let provider_future_bytes =
                future_size(|(state, auth, provider_id, body): UpdateProviderArgs| {
                    update_provider(
                        axum::extract::State(state),
                        auth,
                        axum::extract::Path(provider_id),
                        axum::Json(body),
                    )
                });
            eprintln!(
                "AuthUser={auth_bytes} bytes, optional turn fence={fence_slot_bytes} bytes, \
                 ordinary update_provider future={provider_future_bytes} bytes"
            );
            assert!(auth_bytes <= 1024, "AuthUser grew to {auth_bytes} bytes");
            assert_eq!(
                fence_slot_bytes,
                std::mem::size_of::<usize>(),
                "optional turn fence must occupy one pointer in AuthUser"
            );
        }

        #[test]
        fn cloned_auth_user_keeps_independent_mutable_turn_fence() {
            let mut original = test_auth_user(AuthMethod::ApiKey, "proxy");
            original.assistant_turn_fence = Some(Box::new(
                crate::services::assistant_acknowledgement_service::AssistantTurnFence {
                    guild: None,
                    channel_adapter_origin: None,
                    invocation_id: None,
                    invocation_controlled: false,
                    platform_thread: false,
                    platform_origin: None,
                    conversation_id: "conversation".into(),
                    turn_id: Some("turn".into()),
                    turn_live: true,
                    turn_stopped: false,
                },
            ));
            let mut cloned = original.clone();
            let cloned_fence = cloned.assistant_turn_fence.as_mut().unwrap();
            cloned_fence.turn_live = false;
            cloned_fence.turn_id = Some("other-turn".into());

            let original_fence = original.assistant_turn_fence.as_ref().unwrap();
            assert!(original_fence.turn_live);
            assert_eq!(original_fence.turn_id.as_deref(), Some("turn"));
            let cloned_fence = cloned.assistant_turn_fence.as_ref().unwrap();
            assert!(!cloned_fence.turn_live);
            assert_eq!(cloned_fence.turn_id.as_deref(), Some("other-turn"));
        }
    }
}

#[cfg(test)]
mod curation_purpose_regressions {
    use super::*;

    #[test]
    fn general_service_accounts_keep_the_existing_purpose_route_projection() {
        let sa: ServiceAccount = bson::from_document(doc! {
            "_id":uuid::Uuid::new_v4().to_string(),"name":"General","client_id":"sa_test","client_secret_hash":"test-only-hash","secret_prefix":"sas_test",
            "allowed_scopes":"proxy","is_active":true,"created_by":uuid::Uuid::new_v4().to_string(),"role_ids":[],"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now(),
        }).unwrap();
        for path in [
            "/api/v1/proxy/s/slug/path",
            "/api/v1/proxy/services",
            "/api/v1/llm/status",
            "/api/v1/llm/openai/v1/models",
            "/api/v1/providers",
            "/api/v1/connections",
            "/api/v1/nodes",
            "/api/v1/oracle/pools",
            "/api/v1/triggers",
        ] {
            assert!(
                ensure_service_account_purpose_route(&sa, "proxy", &Method::GET, path, false)
                    .is_ok(),
                "{path}"
            );
            assert!(
                ensure_service_account_purpose_route(&sa, "proxy", &Method::GET, path, true)
                    .is_ok(),
                "{path}"
            );
        }
    }
}

#[cfg(test)]
#[path = "auth_denial_tests.rs"]
mod denial_tests;

pub(crate) fn require_first_party_human(user: &crate::mw::auth::AuthUser) -> AppResult<()> {
    use crate::{errors::access_denial::CredentialType, mw::auth::AuthMethod};
    if !matches!(
        user.auth_method,
        AuthMethod::Session | AuthMethod::AccessToken
    ) || user.oauth_client_id.is_some()
        || user.api_key_id.is_some()
        || user.acting_client_id.is_some()
    {
        let credential = match user.auth_method {
            AuthMethod::ApiKey => CredentialType::ApiKey,
            AuthMethod::Delegated => CredentialType::Delegated,
            AuthMethod::Relay => CredentialType::Relay,
            AuthMethod::ServiceAccount => CredentialType::ServiceAccount,
            _ if user.api_key_id.is_some() => CredentialType::ApiKey,
            _ if user.acting_client_id.is_some() => CredentialType::Delegated,
            _ => CredentialType::OauthClient,
        };
        return Err(AppError::unsupported_credential(
            "A first-party human account session is required",
            credential,
        ));
    }
    Ok(())
}

#[cfg(test)]
mod crash_management_boundary_tests {
    #[test]
    fn delegated_reads_cannot_open_crash_report_routes() {
        for path in [
            "/api/v1/admin/crash-reports",
            "/api/v1/admin/crash-reports/summary",
            "/api/v1/admin/crash-reports/123",
            "/api/v1/admin/crash-reports/releases",
        ] {
            assert!(super::delegated_read_denied_path(path));
        }
        assert!(!super::delegated_read_denied_path(
            "/api/v1/administer/crash-reportsX"
        ));
        // The existing entire admin segment also denies adjacent admin resources.
        assert!(super::delegated_read_denied_path(
            "/api/v1/admin/crash-reportsX"
        ));
    }
}
