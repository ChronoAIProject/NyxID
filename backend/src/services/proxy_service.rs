use crate::models::default_request_header::SecretHeaders;
use crate::mw::request_trace::model::SendPhase;
use nyxid_service_adapters::SecretText;
use std::sync::Arc;

use futures::TryStreamExt;
use mongodb::bson::doc;
use reqwest::Client;
use url::form_urlencoded;
use zeroize::Zeroizing;

use crate::crypto::aes::EncryptionKeys;
use crate::errors::{AppError, AppResult};
use crate::models::default_request_header::{
    self, ResolvedDefaultRequestHeader as DefaultRequestHeader,
};
use crate::models::downstream_service::{
    COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService, ProxyOperationPolicy,
};
use crate::models::provider_config::{COLLECTION_NAME as PROVIDER_CONFIGS, ProviderConfig};
use crate::models::service_account::{ServiceAccount, ServiceAccountPurpose};
use crate::models::user_api_key::{COLLECTION_NAME as USER_API_KEYS, UserApiKey};
use crate::models::user_endpoint::{COLLECTION_NAME as USER_ENDPOINTS, UserEndpoint};
use crate::models::user_provider_token::{
    COLLECTION_NAME as USER_PROVIDER_TOKENS, UserProviderToken,
};
use crate::models::user_service::{AUTO_PROVISION_SOURCE, UserService};
use crate::models::user_service_connection::{
    COLLECTION_NAME as USER_SERVICE_CONNECTIONS, UserServiceConnection,
};
use crate::models::ws_frame_injection::WsFrameInjection;
use crate::services::cloud_response_cache::{self, CloudResponseCache};
use crate::services::connection_expiry_service::ConnectionExpiryNotifier;
use crate::services::delegation_service::DelegatedCredential;
use crate::services::node_ws_manager::NodeWsManager;
use crate::services::provider_token_exchange_service::{self, TokenExchangeCache};
use crate::services::{
    agent_binding_service, gcp_sa_service, service_pool_service, user_api_key_service,
    user_service_service, user_token_service,
};
pub(crate) mod protocol;
pub(crate) use protocol::{validate_protocol_delegation, validate_protocol_request};

/// Default User-Agent injected at the proxy boundary when neither the
/// caller nor the resolved service supplies one. Resolved at compile
/// time from the backend crate's `Cargo.toml` version (same source as
/// `/health`'s `version` field) so the wire UA always tracks the
/// running build. See NyxID#514.
pub(crate) const DEFAULT_PROXY_USER_AGENT: &str =
    concat!("NyxID-Proxy/", env!("CARGO_PKG_VERSION"));

/// Request body for proxy forwarding.
pub enum ProxyBody {
    /// Body has been buffered in memory (approval path, node proxy, Codex path).
    Buffered(Option<bytes::Bytes>),
    /// Opaque uploads from the machine gateway, with a metered ingress cap.
    Streaming(axum::body::Body),
}

impl ProxyBody {
    fn buffered(self) -> AppResult<Option<bytes::Bytes>> {
        match self {
            Self::Buffered(bytes) => Ok(bytes),
            Self::Streaming(_) => Err(AppError::BadRequest(
                "This authentication method requires a bounded structured request body".into(),
            )),
        }
    }
}

/// Result of resolving a proxy target.
pub struct ProxyTarget {
    /// Reader hint from the resolved UserService. Catalog-only targets
    /// have no connection binding. Never used to authorize credentials.
    pub(crate) platform_binding: bool,
    pub(crate) apex_binding: Option<super::apex_oauth_service::ApexBinding>,
    /// Server-resolved catalog identity; absent only for custom endpoints.
    /// A missing catalog row or failed lookup must fail resolution.
    pub catalog_slug: Option<String>,
    /// Privacy eligibility from the loaded catalog row, before user projection.
    pub(crate) catalog_is_public: bool,
    pub(crate) execution_request:
        Option<std::sync::Arc<super::execution_permission_dispatch::RequestContext>>,
    pub(crate) execution_permission:
        Option<std::sync::Arc<super::execution_permission_dispatch::Permit>>,
    pub credential_deferred: bool,
    pub workspace_destinations_pending: bool,
    pub target_id: Option<String>,
    pub base_url: String,
    pub auth_method: String,
    pub auth_key_name: String,
    pub credential: Zeroizing<String>,
    pub service: DownstreamService,
    /// Admin-configured catalog-level default headers resolved from the
    /// owning `DownstreamService`. Applied only at its approved destinations. See
    /// [`crate::models::default_request_header`] for precedence semantics.
    pub(crate) catalog_default_headers: CatalogHeaders,
    /// Per-user overrides sourced from `UserService.default_request_headers`.
    /// Applied after the catalog layer; non-overridable entries win against
    /// lower layers including the catalog defaults and caller-supplied headers.
    pub user_service_default_headers: Vec<DefaultRequestHeader>,
    /// WebSocket frame-auth injection rules. For new-path services this is
    /// sourced from `UserService` first, falling back to the catalog
    /// `DownstreamService` so existing provisioned rows inherit newly-added
    /// catalog rules.
    pub ws_frame_injections: Vec<WsFrameInjection>,
    /// Per-add OAuth `connection_id` of the `UserApiKey` backing this
    /// service. `None` for legacy single-connection paths and non-OAuth
    /// services. Surfaced so the proxy handler can stamp
    /// `X-NyxID-Connection-Id` on the response and tag the audit event
    /// `event_data` with the connection — answering "which Lark Custom
    /// App made this call?" without a second DB read per request.
    pub connection_id: Option<String>,
}

/// A catalog header layer carries the recipients authorized by the same catalog
/// snapshot. A connection can be rerouted after its credentials are resolved.
#[derive(Default, Clone)]
pub(crate) struct CatalogHeaders {
    base_url: String,
    targets: std::collections::BTreeMap<String, String>,
    values: Vec<DefaultRequestHeader>,
}

impl CatalogHeaders {
    pub(crate) async fn load(
        keys: Option<&EncryptionKeys>,
        service: &DownstreamService,
    ) -> AppResult<Self> {
        if service
            .default_request_headers
            .as_ref()
            .is_none_or(Vec::is_empty)
        {
            return Ok(Self::default());
        }
        Ok(Self {
            base_url: service.base_url.clone(),
            targets: service.destination_targets.clone(),
            values: super::default_header_service::catalog(keys, service).await?,
        })
    }

    pub(crate) fn configured(&self) -> &[DefaultRequestHeader] {
        &self.values
    }

    pub(crate) fn clear(&mut self) {
        self.values.clear();
    }

    pub(crate) fn retain(&mut self, f: impl FnMut(&DefaultRequestHeader) -> bool) {
        self.values.retain(f);
    }

    #[cfg(test)]
    pub(crate) fn for_base(base_url: &str, values: Vec<DefaultRequestHeader>) -> Self {
        Self {
            base_url: base_url.to_owned(),
            values,
            ..Self::default()
        }
    }
}

/// Keep the existing approval representation where defaults apply. A withheld
/// layer still binds its configured values and a change in forwarding eligibility.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(untagged)]
pub(crate) enum CatalogHeaderBinding<T> {
    Applied(T),
    Withheld { withheld: T },
}

fn same_header_destination(left: &str, right: &str) -> bool {
    !left.is_empty()
        && !right.is_empty()
        && left.trim_end_matches('/') == right.trim_end_matches('/')
}

/// The effective owner used for catalog consent and proxy resource checks.
/// There is intentionally no default/system constructor: server-chosen
/// surfaces use `authorize_master_credential_server_chosen` instead.
#[derive(Clone, Debug)]
pub struct EffectiveActor {
    user_id: String,
}

impl EffectiveActor {
    pub(crate) fn from_user_id(user_id: impl Into<String>) -> Self {
        Self {
            user_id: user_id.into(),
        }
    }
}

/// Encrypted bytes for a catalog-owned platform credential. The private
/// constructor makes authorization the only way to produce this value.
pub struct AuthorizedMasterCredential {
    captured: DownstreamService,
}

impl AuthorizedMasterCredential {
    fn new(service: &DownstreamService) -> Self {
        Self {
            captured: service.clone(),
        }
    }

    /// Decrypt a catalog credential only after the authorization wrapper has
    /// been constructed by one of the gate functions.
    pub async fn decrypt(&self, encryption_keys: &EncryptionKeys) -> AppResult<Zeroizing<Vec<u8>>> {
        super::catalog_credential_record_service::bytes(encryption_keys, &self.captured).await
    }
}

async fn decrypt_authorized_master_credential(
    encryption_keys: &EncryptionKeys,
    credential: &AuthorizedMasterCredential,
) -> AppResult<Zeroizing<Vec<u8>>> {
    credential.decrypt(encryption_keys).await
}

async fn decrypt_user_credential(
    encryption_keys: &EncryptionKeys,
    connection: &UserServiceConnection,
) -> AppResult<Zeroizing<String>> {
    super::connection_record_service::text(encryption_keys, connection).await
}

async fn decrypt_master_credential_string(
    encryption_keys: &EncryptionKeys,
    credential: &AuthorizedMasterCredential,
) -> AppResult<Zeroizing<String>> {
    let decrypted_bytes = decrypt_authorized_master_credential(encryption_keys, credential).await?;
    std::str::from_utf8(&decrypted_bytes)
        .map(|value| Zeroizing::new(value.to_owned()))
        .map_err(|_| AppError::Internal("Failed to decode credential".into()))
}

impl ProxyTarget {
    fn catalog_header_destination(&self) -> bool {
        let layer = &self.catalog_default_headers;
        same_header_destination(&layer.base_url, &self.base_url)
            || self.target_id.as_ref().and_then(|id| layer.targets.get(id)) == Some(&self.base_url)
    }

    pub(crate) fn catalog_headers(&self) -> &[DefaultRequestHeader] {
        if self.catalog_header_destination() {
            self.catalog_default_headers.configured()
        } else {
            &[]
        }
    }

    pub(crate) fn catalog_header_binding<'a, T>(
        &'a self,
        project: impl FnOnce(&'a [DefaultRequestHeader]) -> T,
    ) -> CatalogHeaderBinding<T> {
        let configured = self.catalog_default_headers.configured();
        let values = project(configured);
        if configured.is_empty() || self.catalog_header_destination() {
            CatalogHeaderBinding::Applied(values)
        } else {
            CatalogHeaderBinding::Withheld { withheld: values }
        }
    }

    fn approved_private_base(&self) -> Option<&str> {
        self.service
            .approved_private_base_url
            .as_deref()
            .filter(|base| {
                self.catalog_slug.is_some()
                    && self.service.owner_user_id.is_none()
                    && *base == self.service.base_url
            })
    }

    pub(crate) async fn direct_destination(
        &self,
        url: &str,
        path: &str,
    ) -> AppResult<super::proxy_destination::Destination> {
        super::proxy_destination::Destination::for_request(
            self.approved_private_base(),
            &self.base_url,
            url,
        )
        .await
        .inspect_err(|failure| failure.log(&self.service, "GET", path, false))
        .map_err(AppError::from)
    }

    fn http_clients(
        &self,
        url: &reqwest::Url,
        method: &str,
        path: &str,
        redirect: bool,
    ) -> AppResult<Arc<super::proxy_destination::http::Clients>> {
        super::proxy_destination::http::for_url(
            self.approved_private_base(),
            &self.base_url,
            url,
            false,
        )
        .inspect_err(|failure| failure.log(&self.service, method, path, redirect))
        .map_err(AppError::from)
    }

    pub(crate) fn require_credential_materialized(&self) -> AppResult<()> {
        if self.credential_deferred {
            return Err(AppError::Forbidden(
                "Organization connection requires execution admission".into(),
            ));
        }
        Ok(())
    }
}

/// Catalog master credentials stay on NyxID, including legacy internal rows.
/// Owner nodes may inject their own keys but must never receive this key.
pub fn uses_server_held_master(target: &ProxyTarget) -> bool {
    !target.service.requires_user_credential && target.auth_method != "none"
}

fn master_credential_required(service: &DownstreamService) -> bool {
    // Identity propagation is additive to the service's own auth method. A
    // bearer row may inject both its catalog credential and a delegation token.
    service.auth_method != "none"
}

/// Authorize and wrap a catalog master credential before decryption.
pub async fn authorize_master_credential(
    db: &mongodb::Database,
    service: &DownstreamService,
    actor: &EffectiveActor,
) -> AppResult<AuthorizedMasterCredential> {
    if !service.destination_targets.is_empty() {
        return Err(AppError::ValidationError(
            "Destination targets do not support platform keys".into(),
        ));
    }
    super::platform_key_service::require_ordinary_use(service)?;
    super::retired_service_service::require_available(service)?;
    super::security_readiness_service::require_platform(db, actor_addressed_policy_required())
        .await?;
    if service.platform_key.is_some() {
        super::platform_key_service::require(db, service, &actor.user_id).await?;
        validate_actor_addressed_master_credential_policy(service)?;
        return Ok(AuthorizedMasterCredential::new(service));
    }
    validate_master_credential_service(service)?;
    validate_actor_addressed_master_credential_policy(service)?;

    match service.visibility.as_str() {
        "public" => {}
        "private" => {
            let Some(app_ids) = service
                .developer_app_ids
                .as_ref()
                .filter(|ids| !ids.is_empty())
            else {
                tracing::warn!(
                    service_id = %service.id,
                    service_slug = %service.slug,
                    reason = "private_service_missing_developer_app_ids",
                    "Catalog master credential authorization denied"
                );
                return Err(AppError::NotFound("Service not found".to_string()));
            };
            let app_refs: Vec<&str> = app_ids.iter().map(String::as_str).collect();
            let consented = crate::services::unified_key_service::load_valid_app_consents(
                db,
                &actor.user_id,
                &app_refs,
            )
            .await?;
            if !app_ids.iter().any(|id| consented.contains(id.as_str())) {
                tracing::warn!(
                    service_id = %service.id,
                    service_slug = %service.slug,
                    reason = "missing_valid_developer_app_consent",
                    "Catalog master credential authorization denied"
                );
                return Err(AppError::NotFound("Service not found".to_string()));
            }
        }
        _ => {
            tracing::warn!(
                service_id = %service.id,
                service_slug = %service.slug,
                reason = "unknown_visibility",
                "Catalog master credential authorization denied"
            );
            return Err(AppError::NotFound("Service not found".to_string()));
        }
    }

    Ok(AuthorizedMasterCredential::new(service))
}

/// Server-selected platform surfaces may serve public rows only.  Private
/// rows have no real user actor and are therefore refused by construction.
pub async fn authorize_master_credential_server_chosen(
    _db: &mongodb::Database,
    service: &DownstreamService,
) -> AppResult<AuthorizedMasterCredential> {
    if !service.destination_targets.is_empty() {
        return Err(AppError::ValidationError(
            "Destination targets do not support platform keys".into(),
        ));
    }
    super::platform_key_service::require_ordinary_use(service)?;
    super::retired_service_service::require_available(service)?;
    if let Some(config) = &service.platform_key
        && (!config.enabled
            || config.audience != crate::models::downstream_service::PlatformKeyAudience::Public
            || !crate::services::platform_key_service::has_platform_key(service))
    {
        return Err(AppError::NotFound("Service not found".to_string()));
    }
    // The remaining legacy server-selected gates (public visibility,
    // internal master shape) still apply; no anonymous grants are added.
    if !master_credential_required(service) {
        tracing::error!(
            service_id = %service.id,
            service_slug = %service.slug,
            reason = "master_credential_not_required",
            "Server-chosen catalog credential gate reached for a non-credentialed service"
        );
        return Err(AppError::Internal(
            "platform service does not require a master credential".to_string(),
        ));
    }
    if service.visibility != "public" {
        tracing::error!(
            service_id = %service.id,
            service_slug = %service.slug,
            reason = "invalid_server_chosen_master_credential_service",
            "Server-chosen catalog master credential authorization denied"
        );
        return Err(AppError::NotFound("Service not found".to_string()));
    }
    validate_master_credential_service(service)?;

    // Server-chosen callers cannot name downstream operations: the server
    // constructs the request. A caller operation allowlist therefore has no
    // meaning on this path, and absent policy remains passthrough by design.
    Ok(AuthorizedMasterCredential::new(service))
}

/// Validate the platform-credential row shape shared by actor-addressed and
/// server-chosen surfaces before either path wraps the credential.
fn validate_master_credential_service(service: &DownstreamService) -> AppResult<()> {
    if !is_valid_master_credential_service(service) {
        tracing::warn!(
            service_id = %service.id,
            service_slug = %service.slug,
            reason = "invalid_master_credential_service",
            "Catalog master credential authorization denied"
        );
        return Err(AppError::NotFound("Service not found".to_string()));
    }

    Ok(())
}

/// Actor-addressed callers choose an operation, so platform credentials on
/// this path must carry an explicit operation policy.
/// Whether an actor-addressed master-credential row must carry an operation policy.
///
/// Ships **disabled**. Enabling it denies every actor-addressed call to a platform row
/// that has no `proxy_operation_policy` — which is the desired end state, but changes
/// behaviour for rows that exist today (e.g. `chrono-llm-public`, reachable via
/// `/proxy/s/{slug}` and `/llm/*`). Operators enable it after confirming, from real
/// traffic, that every such row either carries a policy or receives no actor-addressed
/// calls. Off by default so deploying this code is a no-op.
pub(crate) fn actor_addressed_policy_required() -> bool {
    std::env::var("PLATFORM_REQUIRE_OPERATION_POLICY")
        .ok()
        .map(|v| {
            let v = v.trim().to_ascii_lowercase();
            v == "1" || v == "true" || v == "yes"
        })
        .unwrap_or(false)
}

fn validate_actor_addressed_master_credential_policy(service: &DownstreamService) -> AppResult<()> {
    // A row holding a platform credential must state what it may do. Absent
    // policy is deny, not passthrough (V1_SPEC item 2). Present-but-empty
    // policy still resolves here and denies at the operation layer.
    validate_actor_addressed_master_credential_policy_with(
        service,
        actor_addressed_policy_required(),
    )
}

/// Pure form of the check above, so tests can exercise both flag states without
/// mutating process-global environment (cargo runs tests as threads in one process,
/// so `set_var` would leak the flag into every concurrent test).
fn validate_actor_addressed_master_credential_policy_with(
    service: &DownstreamService,
    policy_required: bool,
) -> AppResult<()> {
    if policy_required && service.proxy_operation_policy.is_none() {
        tracing::warn!(
            service_id = %service.id,
            service_slug = %service.slug,
            reason = "master_credential_missing_operation_policy",
            "Catalog master credential authorization denied"
        );
        return Err(AppError::NotFound("Service not found".to_string()));
    }

    Ok(())
}

fn is_valid_master_credential_service(service: &DownstreamService) -> bool {
    master_credential_required(service)
        && service.is_active
        && service.service_type == "http"
        && service.service_category == "internal"
        && !service.requires_user_credential
        && !service.credential_encrypted.is_empty()
        && service.provider_config_id.is_none()
}

pub(crate) struct PreparedDelegatedRequest {
    pub path: SecretText,
    pub query: Option<SecretText>,
    pub delegated_headers: SecretHeaders,
}

/// Resolve the non-authentication headers that will be sent by either HTTP
/// transport. Callers supply an already allowlisted base list; this function
/// applies the shared user-agent, identity, default, delegated, and
/// server-owned precedence rules.
pub(crate) fn sensitive_header_value(value: &str) -> AppResult<reqwest::header::HeaderValue> {
    let mut value = reqwest::header::HeaderValue::from_str(value)
        .map_err(|_| AppError::Internal("Invalid downstream header value".into()))?;
    value.set_sensitive(true);
    Ok(value)
}

fn apply_outbound_headers(
    mut request: reqwest::RequestBuilder,
    headers: &SecretHeaders,
) -> AppResult<reqwest::RequestBuilder> {
    for (name, value) in headers {
        request = request.header(name, sensitive_header_value(value)?);
    }
    Ok(request)
}

pub(crate) fn build_effective_outbound_headers(
    target: &ProxyTarget,
    outbound_headers: impl Into<SecretHeaders>,
    identity_headers: &[(String, String)],
    delegated_headers: &[(String, String)],
    extra_outbound_headers: &[(String, String)],
) -> SecretHeaders {
    let mut outbound_headers = outbound_headers.into();
    if let Some(ref user_agent) = target.service.custom_user_agent
        && reqwest::header::HeaderValue::from_str(user_agent).is_ok()
    {
        outbound_headers.retain(|(name, _)| !name.eq_ignore_ascii_case("user-agent"));
        outbound_headers.push(("user-agent".to_string(), user_agent.clone()));
    } else if !outbound_headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
    {
        outbound_headers.push((
            "user-agent".to_string(),
            DEFAULT_PROXY_USER_AGENT.to_string(),
        ));
    }
    outbound_headers.extend(identity_headers.iter().cloned());
    outbound_headers = default_request_header::merge_into_header_list(
        outbound_headers,
        &[
            target.catalog_headers(),
            target.user_service_default_headers.as_slice(),
        ],
    );

    if let Some(credential_name) = credential_header_name(target) {
        outbound_headers.retain(|(name, _)| !name.eq_ignore_ascii_case(&credential_name));
    }
    for (delegated_name, _) in delegated_headers {
        outbound_headers.retain(|(name, _)| !name.eq_ignore_ascii_case(delegated_name));
    }
    if target.auth_method == "aws_sigv4" {
        outbound_headers.retain(|(name, _)| {
            !matches!(
                name.to_ascii_lowercase().as_str(),
                "x-amz-date" | "x-amz-content-sha256" | "x-amz-security-token" | "authorization"
            )
        });
    }
    outbound_headers.extend(delegated_headers.iter().cloned());
    let mut outbound_headers = apply_server_owned_headers(outbound_headers, extra_outbound_headers);
    // This authority is minted only for the exact final admitted request. No
    // caller, catalog default, delegated credential or node route may supply it.
    outbound_headers
        .retain(|(name, _)| !name.eq_ignore_ascii_case(super::resource_request_proof::HEADER));
    if let Some(binding) = &target.apex_binding {
        outbound_headers.retain(|(name, _)| {
            !name.eq_ignore_ascii_case(super::apex_oauth_service::API_KEY_HEADER)
        });
        outbound_headers.push((
            super::apex_oauth_service::API_KEY_HEADER.into(),
            binding.api_key.to_string(),
        ));
    }
    outbound_headers
}

pub(crate) fn apply_server_owned_headers(
    headers: impl Into<SecretHeaders>,
    server_owned_headers: &[(String, String)],
) -> SecretHeaders {
    let mut headers = headers.into();
    for (name, value) in server_owned_headers {
        headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        headers.push((name.clone(), value.clone()));
    }
    headers
}

/// Request-local verified credential material. Never persisted in MCP sessions or exposed by Debug.
#[derive(Clone)]
pub(crate) struct CallerToken(zeroize::Zeroizing<String>);

impl std::ops::Deref for CallerToken {
    type Target = str;
    fn deref(&self) -> &str {
        self.0.as_str()
    }
}

impl std::fmt::Debug for CallerToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CallerToken([REDACTED])")
    }
}

impl CallerToken {
    /// Retain a credential only for the lifetime of the authenticated request.
    /// The caller must validate and classify the value before constructing it.
    pub(crate) fn from_verified(value: &str) -> Self {
        Self(zeroize::Zeroizing::new(value.to_owned()))
    }
}

/// The REST passthrough contract: only a supplied Bearer header, never a
/// synthesized token or an x-api-key. Scheduled invocation credentials stay
/// inside NyxID. Authentication must succeed before using this value.
pub(crate) fn caller_bearer_token_for_downstream(
    headers: &axum::http::HeaderMap,
    scheduled_invocation: bool,
) -> Option<CallerToken> {
    if scheduled_invocation {
        return None;
    }
    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(CallerToken::from_verified)
}

/// Whether every node that can receive the request belongs to `actor`.
/// A direct request has no such node.
pub(crate) async fn route_owned_by(
    db: &mongodb::Database,
    actor: &str,
    route: Option<&super::node_routing_service::NodeRoute>,
) -> AppResult<bool> {
    let Some(route) = route else {
        return Ok(true);
    };
    let ids: Vec<_> = std::iter::once(route.node_id.as_str())
        .chain(route.fallback_node_ids.iter().map(String::as_str))
        .collect();
    let owned = db
        .collection::<mongodb::bson::Document>(crate::models::node::COLLECTION_NAME)
        .count_documents(doc! {"_id": {"$in": &ids}, "user_id": actor, "is_active": true})
        .await?;
    Ok(owned == ids.len() as u64)
}

/// Release a supplied credential only to the authorized concrete destination
/// and, for node HTTP, to a route whose possible recipients the caller owns.
pub(crate) async fn admit_caller_bearer<'a>(
    db: &mongodb::Database,
    actor: &str,
    connection: Option<&str>,
    target: &ProxyTarget,
    route: Option<&super::node_routing_service::NodeRoute>,
    bearer: Option<&'a str>,
    server_headers: &[(String, String)],
) -> AppResult<Option<&'a str>> {
    let Some(bearer) = forwarded_caller_token(target, bearer, server_headers) else {
        return Ok(None);
    };
    let denied =
        || AppError::Forbidden("This destination cannot receive the caller's access token".into());
    if !route_owned_by(db, actor, route).await? {
        return Err(denied());
    }
    let mut personal_endpoint = false;
    if let Some(id) = connection {
        let row = super::service_history::collection::<UserService>(
            db,
            crate::models::user_service::COLLECTION_NAME,
        )
        .find_one(doc! {"_id": id, "is_active": true, "deleted_at": null})
        .await?
        .ok_or_else(denied)?;
        if !row.forward_access_token
            || row.catalog_service_id.as_deref().unwrap_or(&row.id) != target.service.id
        {
            return Err(denied());
        }
        if row.user_id == actor
            && row.source.as_deref() != Some(AUTO_PROVISION_SOURCE)
            && target.target_id.is_none()
        {
            personal_endpoint =
                super::service_history::collection::<UserEndpoint>(db, USER_ENDPOINTS)
                    .count_documents(
                        doc! {"_id": &row.endpoint_id, "user_id": actor, "url": &target.base_url},
                    )
                    .await?
                    != 0;
            if personal_endpoint && row.catalog_service_id.is_none() {
                return Ok(Some(bearer));
            }
        }
    }
    if target.catalog_slug.is_none() {
        return Err(denied());
    }
    let catalog = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! {"_id": &target.service.id, "is_active": true})
        .await?
        .ok_or_else(denied)?;
    // A directly owned connection may opt in independently of its catalog
    // defaults. An inherited forwarding flag needs approval for the catalog destination.
    if !catalog.forward_access_token {
        return if personal_endpoint {
            Ok(Some(bearer))
        } else {
            Err(denied())
        };
    }
    if super::caller_token_approval::approved(
        &catalog,
        target.target_id.as_deref(),
        &target.base_url,
    ) {
        Ok(Some(bearer))
    } else {
        Err(denied())
    }
}

/// Credential ownership follows the resolved service, falling back to the
/// authenticated proxy principal (the effective owner for a service account).
/// This is independent of the caller subject and the eventual billing payer.
pub(crate) fn delegated_credential_owner<'a>(
    proxy_resolution_user_id: &'a str,
    effective_service_owner: Option<&'a str>,
) -> &'a str {
    effective_service_owner.unwrap_or(proxy_resolution_user_id)
}

/// A server-owned Authorization header must survive caller bearer forwarding.
/// Both HTTP paths use this seam; service credential injection stays separate.
pub(crate) fn forwarded_caller_token<'a>(
    target: &ProxyTarget,
    caller_token: Option<&'a str>,
    extra_outbound_headers: &[(String, String)],
) -> Option<&'a str> {
    if target.service.forward_access_token
        && !extra_outbound_headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("authorization"))
    {
        caller_token
    } else {
        None
    }
}

/// Caller headers that are safe to forward to downstream HTTP services.
///
/// This is the single admission policy for both direct and node-routed HTTP
/// requests. Framing, hop-by-hop, authentication, and NyxID trust-boundary
/// headers stay outside the allowlist and are generated or injected by the
/// component that owns them.
///
/// In addition to the explicit list below, any caller-supplied header whose
/// lowercased name starts with `x-openclaw-` is forwarded. OpenClaw gateways
/// require arbitrary namespaced headers (e.g. `x-openclaw-scopes`) to select
/// operator permissions; listing every one individually caused the bug in
/// NyxID#161 where `x-openclaw-scopes` was silently stripped. The prefix is
/// narrow enough to keep sensitive NyxID/infrastructure headers (authorization,
/// cookie, x-nyxid-*) outside the passthrough.
const ALLOWED_FORWARD_HEADERS: &[&str] = &[
    "git-protocol",
    "content-type",
    "accept",
    "accept-language",
    "accept-encoding",
    // content-length intentionally excluded: reqwest recalculates it from the
    // actual body, and forwarding the original value causes mismatches when
    // middleware or translators modify the request body.
    "user-agent",
    "x-request-id",
    "x-correlation-id",
    "idempotency-key",
    "traceparent",
    "tracestate",
    "last-event-id",
    "prefer",
    "x-trace-id",
    "range",
    // PostgREST schema selection and item ranges.
    "accept-profile",
    "content-profile",
    "range-unit",
    "if-range",
    "if-none-match",
    "if-modified-since",
    // Write preconditions must survive both direct and node-routed HTTP.
    "if-match",
    "if-unmodified-since",
    // A caller that holds a lease on a piece of work names the actor, the run
    // and the lease's fence. Without them it can claim work through the proxy
    // and not finish it. The downstream service checks all three.
    "acting-as",
    "acting-run",
    "fencing-token",
    // OpenRouter app-attribution headers. `HTTP-Referer` is OpenRouter's
    // nonstandard spelling (the standard `Referer` a browser auto-sends
    // stays blocked); `X-Title` is the legacy attribution name. A caller
    // only sends these deliberately, to claim its own ranking credit on
    // openrouter.ai — forwarding them lets that credit stand, and the
    // seeded `llm-openrouter` defaults (`overridable: true`) fill the gap
    // when they are absent.
    "http-referer",
    "x-title",
    // LinkedIn API version selection; its `/rest/*` endpoints reject
    // requests without `LinkedIn-Version`.
    "linkedin-version",
    "x-restli-protocol-version",
];

/// Namespaced header prefixes that should be forwarded transparently.
///
/// Headers under `x-openclaw-*` are caller-supplied OpenClaw routing / scope
/// hints; the gateway owns their semantics, so NyxID must not strip them.
///
/// Headers under `x-amz-*` are AWS-namespace headers. Most callers will
/// use them as routing hints — notably `X-Amz-Target` for JSON-RPC
/// services like Cost Explorer, which dispatches operations entirely
/// via that header rather than a URL path. We forward those through.
/// The signer-managed subset (`Authorization`, `X-Amz-Date`,
/// `X-Amz-Content-Sha256`, `X-Amz-Security-Token`) is stripped from
/// `outbound_headers` later in `forward_request` (search for "BLOCKER 8"
/// in the auth dispatch) before the signer adds its own canonical
/// values, so duplicate-injection on the wire is impossible.
///
/// Headers under `x-goog-*` are GCP-namespace headers (e.g.
/// `X-Goog-User-Project` for billing-quota project selection on BigQuery
/// calls against the billing-export dataset). NyxID#716.
///
/// Headers under `x-openrouter-*` are OpenRouter app-attribution /
/// marketplace headers (`X-OpenRouter-Title`, `X-OpenRouter-Categories`).
/// Callers set them deliberately; forwarding lets a self-attributing app
/// keep its ranking credit instead of the seeded NyxID defaults.
const ALLOWED_FORWARD_HEADER_PREFIXES: &[&str] =
    &["x-openclaw-", "x-amz-", "x-goog-", "x-openrouter-"];

/// Returns `true` when the lowercased header name matches a downstream-owned
/// namespace that is safe to forward.
pub(crate) fn is_allowed_forward_header_prefix(name_lower: &str) -> bool {
    ALLOWED_FORWARD_HEADER_PREFIXES
        .iter()
        .any(|prefix| name_lower.starts_with(prefix))
}

/// Returns `true` when the header name is in the HTTP allowlist or matches an
/// allowlisted prefix. Caller must lowercase the name before calling.
fn is_allowed_forward_header(name_lower: &str) -> bool {
    ALLOWED_FORWARD_HEADERS.contains(&name_lower) || is_allowed_forward_header_prefix(name_lower)
}

pub(crate) fn normalize_idempotency_key(headers: &mut http::HeaderMap) -> AppResult<()> {
    let mut values = headers.get_all("idempotency-key").iter();
    let Some(first) = values.next() else {
        return Ok(());
    };
    if values.any(|value| value.as_bytes() != first.as_bytes()) {
        return Err(AppError::ValidationError(
            "Conflicting Idempotency-Key headers".into(),
        ));
    }
    // Both the node frame and the encrypted approval payload use strings.
    // Refuse unrepresentable bytes instead of dispatching an unkeyed request.
    std::str::from_utf8(first.as_bytes())
        .map_err(|_| AppError::ValidationError("Invalid Idempotency-Key header".into()))?;
    let mut key = first.clone();
    key.set_sensitive(true);
    headers.insert("idempotency-key", key);
    Ok(())
}

pub(crate) fn prepare_idempotency_defaults(
    target: &mut ProxyTarget,
    headers: &http::HeaderMap,
) -> AppResult<()> {
    if credential_header_name(target)
        .is_some_and(|name| name.eq_ignore_ascii_case("idempotency-key"))
    {
        return Err(AppError::ValidationError(
            "Idempotency-Key cannot be used for credential injection".into(),
        ));
    }
    let Some(key) = headers.get("idempotency-key") else {
        // A static default would give unrelated requests the same identity.
        let keep =
            |header: &DefaultRequestHeader| !header.name.eq_ignore_ascii_case("idempotency-key");
        target.catalog_default_headers.retain(keep);
        target.user_service_default_headers.retain(keep);
        return Ok(());
    };
    if target
        .catalog_headers()
        .iter()
        .chain(&target.user_service_default_headers)
        .any(|header| {
            !header.overridable
                && header.name.eq_ignore_ascii_case("idempotency-key")
                && header.value.as_bytes() != key.as_bytes()
        })
    {
        return Err(AppError::ValidationError(
            "Idempotency-Key conflicts with a configured default".into(),
        ));
    }
    Ok(())
}

/// Collect caller headers admitted by the shared downstream HTTP policy.
///
/// Header names are normalized by `HeaderMap`, matching remains
/// case-insensitive, and repeated values retain their map iteration order for
/// the existing deterministic merge rules in `merge_into_header_list`.
#[cfg(test)]
pub(crate) fn collect_forward_headers(headers: &http::HeaderMap) -> Vec<(String, String)> {
    collect_forward_headers_with_defaults(headers, &[])
}

/// An overridable service default also admits the caller's value. Recheck the
/// default-header denylist so legacy rows cannot open reserved header names.
pub(crate) fn collect_forward_headers_with_defaults(
    headers: &http::HeaderMap,
    default_layers: &[&[DefaultRequestHeader]],
) -> Vec<(String, String)> {
    // W3C Trace Context requires `tracestate` to be ignored when its
    // accompanying `traceparent` is absent or invalid. Validate before the
    // generic allowlist walk so direct and node-routed HTTP use one policy.
    let traceparent_valid = valid_traceparent_header(headers);
    let tracestate_valid = traceparent_valid && valid_tracestate_headers(headers);

    headers
        .iter()
        .filter_map(|(name, value)| {
            let name_lower = name.as_str().to_ascii_lowercase();
            let overridable_default =
                !default_request_header::is_denylisted_header_name(&name_lower)
                    && default_layers
                        .iter()
                        .flat_map(|layer| layer.iter())
                        .any(|header| {
                            header.overridable && header.name.eq_ignore_ascii_case(&name_lower)
                        });
            if !is_allowed_forward_header(&name_lower) && !overridable_default {
                return None;
            }
            if name_lower == "traceparent" && !traceparent_valid {
                return None;
            }
            if name_lower == "tracestate" && !tracestate_valid {
                return None;
            }
            let text = if name_lower == "idempotency-key" {
                std::str::from_utf8(value.as_bytes()).ok()?
            } else {
                value.to_str().ok()?
            };
            Some((name_lower, text.to_owned()))
        })
        .collect()
}

/// Validate the inbound W3C Trace Context without normalizing it. NyxID does
/// not currently create an OpenTelemetry child span for proxy exchanges, so it
/// acts as a transparent forwarder and preserves valid values byte-for-byte.
/// If proxy spans are added later, that instrumentation must generate a child
/// `parent-id` instead. Invalid `traceparent` values cause both trace headers
/// to be ignored, as required by the W3C processing model.
pub(crate) fn valid_traceparent_header(headers: &http::HeaderMap) -> bool {
    let mut parents = headers.get_all("traceparent").iter();
    let Some(parent) = parents.next().and_then(|value| value.to_str().ok()) else {
        return false;
    };
    parents.next().is_none() && valid_traceparent(parent)
}

fn valid_tracestate_headers(headers: &http::HeaderMap) -> bool {
    let mut states = Vec::new();
    for value in headers.get_all("tracestate").iter() {
        let Ok(value) = value.to_str() else {
            return false;
        };
        states.push(value);
    }
    states.is_empty() || valid_tracestate(&states)
}

fn valid_traceparent(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() < 55 || bytes[2] != b'-' || bytes[35] != b'-' || bytes[52] != b'-' {
        return false;
    }
    let version = &bytes[0..2];
    let trace_id = &bytes[3..35];
    let parent_id = &bytes[36..52];
    let flags = &bytes[53..55];
    if !version.iter().all(u8::is_ascii_hexdigit)
        || !trace_id.iter().all(u8::is_ascii_hexdigit)
        || !parent_id.iter().all(u8::is_ascii_hexdigit)
        || !flags.iter().all(u8::is_ascii_hexdigit)
        || bytes[..55].iter().any(|byte| byte.is_ascii_uppercase())
        || version == b"ff"
        || trace_id.iter().all(|byte| *byte == b'0')
        || parent_id.iter().all(|byte| *byte == b'0')
    {
        return false;
    }

    // Version 00 has a fixed width. Future versions retain the first 55-byte
    // layout and may append lower-case hexadecimal extension fields. Validate
    // their framing without interpreting or rewriting them.
    if version == b"00" {
        return bytes.len() == 55;
    }
    bytes.len() == 55
        || (bytes.len() > 56
            && bytes[55] == b'-'
            && bytes[56..]
                .iter()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f' | b'-')))
}

fn valid_tracestate(values: &[&str]) -> bool {
    use std::collections::HashSet;

    let combined_len =
        values.iter().map(|value| value.len()).sum::<usize>() + values.len().saturating_sub(1);
    if combined_len > 512 {
        return false;
    }

    let mut keys = HashSet::new();
    let mut member_count = 0usize;
    for header_value in values {
        for member in header_value.split(',') {
            member_count += 1;
            if member_count > 32 {
                return false;
            }
            let member = member.trim_matches([' ', '\t']);
            let Some((key, value)) = member.split_once('=') else {
                return false;
            };
            if !valid_tracestate_key(key) || !valid_tracestate_value(value) || !keys.insert(key) {
                return false;
            }
        }
    }
    member_count > 0
}

fn valid_tracestate_key(key: &str) -> bool {
    fn simple_part(value: &str, max_len: usize, first_alpha_only: bool) -> bool {
        if value.is_empty() || value.len() > max_len {
            return false;
        }
        let mut bytes = value.bytes();
        let Some(first) = bytes.next() else {
            return false;
        };
        let first_valid =
            first.is_ascii_lowercase() || (!first_alpha_only && first.is_ascii_digit());
        first_valid
            && bytes.all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'_' | b'-' | b'*' | b'/')
            })
    }

    match key.split_once('@') {
        Some((tenant, system)) if !system.contains('@') => {
            simple_part(tenant, 241, false) && simple_part(system, 14, true)
        }
        Some(_) => false,
        None => simple_part(key, 256, true),
    }
}

fn valid_tracestate_value(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && !value.ends_with(' ')
        && value
            .bytes()
            .all(|byte| (0x20..=0x7e).contains(&byte) && !matches!(byte, b',' | b'='))
}

/// Header name the current `auth_method` will inject via
/// `RequestBuilder::header` (or equivalent). Returns `None` for methods
/// that touch the URL (`query`, `path`), the body (`body`), or don't
/// inject anything (`none`).
///
/// Used on every transport that layers caller / default headers ahead
/// of the credential: the direct HTTP path strips collisions out of
/// `outbound_headers`, and the node-routed paths
/// (`handlers/proxy.rs`, `services/mcp_service.rs`) strip them out of
/// `NodeProxyRequest.headers` before sending to the node agent — the
/// agent then locally appends the credential, and we want the wire to
/// carry exactly one value for that name. NyxID#356.
pub(crate) fn credential_header_name(target: &ProxyTarget) -> Option<String> {
    match target.auth_method.as_str() {
        "header" => {
            let trimmed = target.auth_key_name.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        "bearer" | "bot_bearer" | "basic" | "ifttt_mcp" => Some("authorization".to_string()),
        // SigV4 sets Authorization plus several `X-Amz-*` headers; the only
        // one a caller-supplied or catalog default header could collide with
        // is `Authorization`, so we strip just that. The `X-Amz-*` headers
        // are added unconditionally by sign_request and are not expected
        // from upstream sources.
        "aws_sigv4" => Some("authorization".to_string()),
        "token_exchange" => target
            .service
            .token_exchange_config
            .as_ref()
            .and_then(|cfg| {
                let inj = cfg.injection.as_str();
                if let Some(custom) = inj.strip_prefix("header:") {
                    let trimmed = custom.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                } else if matches!(inj, "bearer" | "bot_bearer" | "token") {
                    Some("authorization".to_string())
                } else {
                    None
                }
            }),
        _ => None,
    }
}

fn validate_path_injection_prefix(value: &str) -> AppResult<()> {
    if value.trim().is_empty()
        || value.chars().any(char::is_whitespace)
        || value.contains('/')
        || value.contains('\\')
        || value.contains('?')
        || value.contains('#')
        || value.contains('\0')
        || value.contains("..")
        || value.contains('%')
    {
        return Err(AppError::BadRequest(
            "Service requirement is misconfigured for path injection. Please contact your admin."
                .to_string(),
        ));
    }

    Ok(())
}

fn validate_path_injection_credential(value: &str) -> AppResult<()> {
    if value.trim().is_empty()
        || value.chars().any(char::is_whitespace)
        || value.contains('/')
        || value.contains('\\')
        || value.contains('?')
        || value.contains('#')
        || value.contains('\0')
        || value.contains("..")
        || value.contains('%')
    {
        return Err(AppError::BadRequest(
            "Stored provider credential is invalid for path injection. Reconnect the provider."
                .to_string(),
        ));
    }

    Ok(())
}

fn contains_dot_segment(value: &str) -> bool {
    value
        .split('/')
        .any(|segment| segment == "." || segment == "..")
}

fn contains_raw_path_breaker(value: &str) -> bool {
    value.contains('\\')
        || value.contains('?')
        || value.contains('#')
        || value.contains("//")
        || value.chars().any(char::is_control)
        || contains_dot_segment(value)
}

fn contains_percent_encoded_path_breaker(value: &str) -> bool {
    let lower = Zeroizing::new(value.to_ascii_lowercase());
    lower.contains("%2f")
        || lower.contains("%5c")
        || lower.contains("%00")
        || lower.contains("%3f")
        || lower.contains("%23")
        || lower.split('/').any(|segment| {
            let decoded_dots = Zeroizing::new(segment.replace("%2e", "."));
            matches!(decoded_dots.as_str(), "." | "..")
        })
}

fn contains_nested_percent_encoded_path_breaker(value: &str) -> bool {
    let mut current = Zeroizing::new(value.to_string());

    // Axum decodes one layer before handlers see the wildcard path. Some
    // downstream routers and proxies decode additional layers, so walk a few
    // more rounds and reject anything that decodes to invalid UTF-8, exceeds
    // the nesting bound, or collapses into a path separator, fragment/query
    // delimiter, control character, or dot-segment.
    for _ in 0..8 {
        if contains_percent_encoded_path_breaker(&current) {
            return true;
        }

        let std::borrow::Cow::Owned(bytes) = urlencoding::decode_binary(current.as_bytes()) else {
            return false;
        };
        let Ok(decoded) = crate::crypto::guarded_utf8(Zeroizing::new(bytes)) else {
            return true;
        };

        if contains_raw_path_breaker(&decoded) {
            return true;
        }

        if decoded.as_str() == current.as_str() {
            return false;
        }

        current = decoded;
    }

    true
}

pub(crate) fn validate_requested_proxy_path(path: &str) -> AppResult<()> {
    if contains_raw_path_breaker(path) || contains_nested_percent_encoded_path_breaker(path) {
        return Err(AppError::BadRequest("Invalid proxy path".to_string()));
    }

    Ok(())
}

/// When `target.auth_method` is `"path"`, synthesize a `DelegatedCredential`
/// so `build_forward_path` / `prepare_delegated_request` inject the path
/// prefix (e.g. `/bot<token>/`).  Appends in-place and returns the
/// (possibly extended) slice.
pub fn extend_with_path_credential(delegated: &mut Vec<DelegatedCredential>, target: &ProxyTarget) {
    if target.auth_method == "path" && !target.credential.is_empty() {
        delegated.push(DelegatedCredential {
            provider_slug: String::new(),
            injection_method: "path".to_string(),
            injection_key: target.auth_key_name.clone(),
            credential: target.credential.clone(),
        });
    }
}

pub(crate) fn build_forward_path(
    path: &str,
    delegated_credentials: &[DelegatedCredential],
) -> AppResult<SecretText> {
    validate_requested_proxy_path(path)?;
    let mut parts: Vec<&str> = Vec::new();
    for cred in delegated_credentials {
        if cred.injection_method == "path" {
            validate_path_injection_prefix(&cred.injection_key)?;
            validate_path_injection_credential(&cred.credential)?;
            parts.extend([cred.injection_key.as_str(), cred.credential.as_str(), "/"]);
        }
    }
    let path = path.trim_start_matches('/');
    if path.is_empty() {
        parts.pop();
    } else {
        parts.push(path);
    }
    let final_path = SecretText::concat(&parts);
    validate_requested_proxy_path(&final_path)?;
    Ok(final_path)
}

pub(crate) fn prepare_delegated_request(
    path: &str,
    query: Option<&str>,
    delegated_credentials: &[DelegatedCredential],
) -> AppResult<PreparedDelegatedRequest> {
    let mut delegated_headers = SecretHeaders::default();
    let mut query_parts = Vec::new();
    if let Some(query) = query.filter(|q| !q.is_empty()) {
        query_parts.push(SecretText::from(query));
    }

    for cred in delegated_credentials {
        match cred.injection_method.as_str() {
            "bearer" => delegated_headers.push((
                cred.injection_key.clone(),
                format!("Bearer {}", cred.credential.as_str()),
            )),
            "header" => {
                delegated_headers.push((
                    cred.injection_key.clone(),
                    cred.credential.as_str().to_owned(),
                ));
            }
            "query" => {
                // Percent encoding uses at most three output bytes per input byte.
                let capacity = 3 * (cred.injection_key.len() + cred.credential.len()) + 1;
                let encoded = form_urlencoded::Serializer::new(String::with_capacity(capacity))
                    .append_pair(&cred.injection_key, &cred.credential)
                    .finish();
                query_parts.push(SecretText::from(encoded));
            }
            "path" => {}
            _ => {}
        }
    }

    Ok(PreparedDelegatedRequest {
        path: build_forward_path(path, delegated_credentials)?,
        query: match query_parts.len() {
            0 | 1 => query_parts.pop(),
            _ => Some(
                query_parts
                    .iter()
                    .map(SecretText::as_str)
                    .collect::<Vec<_>>()
                    .join("&")
                    .into(),
            ),
        },
        delegated_headers,
    })
}

pub(crate) struct PreparedNodeRequest {
    pub path: SecretText,
    pub query: Option<SecretText>,
    pub headers: SecretHeaders,
}

/// Prepare the same URL substitutions and header precedence for REST and MCP
/// node frames. The node still owns its local service credential injection.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_node_request(
    target: &ProxyTarget,
    path: &str,
    query: Option<&str>,
    base_headers: impl Into<SecretHeaders>,
    identity_headers: &[(String, String)],
    delegated: &[DelegatedCredential],
    caller_token: Option<&str>,
    extra_outbound_headers: &[(String, String)],
) -> AppResult<PreparedNodeRequest> {
    let mut base_headers = base_headers.into();
    target.require_credential_materialized()?;
    if target.apex_binding.is_some() {
        return Err(super::apex_oauth_service::reconnect());
    }
    super::lark_attachment_tool::refuse_reserved_path(path)?;
    let mut node_delegated = delegated.to_vec();
    extend_with_path_credential(&mut node_delegated, target);
    let prepared = prepare_delegated_request(path, query, &node_delegated)?;
    let path = if prepared.path.starts_with('/') {
        prepared.path
    } else {
        SecretText::concat(&["/", &prepared.path])
    };
    if let Some(token) = forwarded_caller_token(target, caller_token, extra_outbound_headers) {
        base_headers.push_secret((
            "authorization".into(),
            nyxid_service_adapters::SecretText::concat(&["Bearer ", token]).into_zeroizing(),
        ));
    }
    let mut headers = build_effective_outbound_headers(
        target,
        base_headers,
        identity_headers,
        &prepared.delegated_headers,
        extra_outbound_headers,
    );
    crate::turn_trace::inject_secret_egress(&mut headers);
    Ok(PreparedNodeRequest {
        path,
        query: prepared.query,
        headers,
    })
}

/// Resolve a downstream service by its slug.
/// Returns the service document or NotFound.
pub async fn resolve_service_by_slug(
    db: &mongodb::Database,
    slug: &str,
) -> AppResult<DownstreamService> {
    db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "slug": slug, "is_active": true })
        .await?
        .ok_or_else(|| AppError::NotFound("Service not found".to_string()))
}

/// Resolve a platform-owned downstream service with NO caller state.
///
/// This backs surfaces where the target is chosen by the server, not named
/// by the caller (today: the assistant chat pass-through). The caller cannot
/// address anything else, so every per-user input that the caller-addressed
/// path consults is deliberately skipped:
///
/// - **no `UserServiceConnection` lookup** -- a user who once connected the
///   same catalog service personally and then disconnected it would otherwise
///   get `You have disconnected from this service` on a platform surface they
///   never connected;
/// - **no gateway-URL override** -- that is a per-user provider concept
///   (`UserProviderToken.gateway_url`), and a service whose base URL only
///   exists per user cannot back a platform surface;
/// - **no per-user credential** -- guarded below: a `requires_user_credential`
///   service is a provisioning error here, not a caller error.
///
/// The credential is the service row's master credential, exactly as the
/// caller-addressed path resolves it for `service_category = "internal"`.
pub async fn resolve_admin_proxy_target(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    service_id: &str,
) -> AppResult<ProxyTarget> {
    let service = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "_id": service_id })
        .await?
        .ok_or_else(|| AppError::NotFound("Downstream service not found".to_string()))?;

    // A misconfigured platform row is a server fault, not a caller error:
    // the caller had no say in which service this is.
    super::platform_key_service::require_ordinary_use(&service)?;
    super::retired_service_service::require_available(&service)?;
    if !service.is_active {
        return Err(AppError::Internal(format!(
            "platform service '{}' is inactive",
            service.slug
        )));
    }
    if service.service_type != "http" {
        return Err(AppError::Internal(format!(
            "platform service '{}' is not an HTTP service",
            service.slug
        )));
    }
    if service.service_category == "provider" {
        return Err(AppError::Internal(format!(
            "platform service '{}' is a provider and cannot be proxied",
            service.slug
        )));
    }
    if service.requires_user_credential {
        return Err(AppError::Internal(format!(
            "platform service '{}' requires a user credential and cannot back a platform surface",
            service.slug
        )));
    }

    let catalog_default_headers = CatalogHeaders::load(Some(encryption_keys), &service).await?;
    let ws_frame_injections = service.ws_frame_injections.clone();

    if service.auth_method == "none" {
        return Ok(ProxyTarget {
            platform_binding: false,
            apex_binding: None,
            catalog_is_public: super::catalog_service::is_public_unowned_discovery_entry(&service),
            catalog_slug: Some(service.slug.clone()),
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending:
                super::destination_routing::workspace_destinations_pending(&service),
            target_id: None,
            base_url: service.base_url.clone(),
            auth_method: service.auth_method.clone(),
            auth_key_name: service.auth_key_name.clone(),
            credential: Default::default(),
            service,
            catalog_default_headers,
            user_service_default_headers: Vec::new(),
            ws_frame_injections,
            connection_id: None,
        });
    }

    // SEC-M3: raw decrypted bytes stay wrapped so they zero on drop.
    let authorized = authorize_master_credential_server_chosen(db, &service).await?;
    // Deliberately NOT rate limited here. This path backs `TargetMode::AdminManaged`,
    // which serves the live assistant surface: a per-service bucket would be shared by
    // every caller platform-wide, so one user could starve all others — the inverse of
    // what the per-user limit exists to do. Per-user limiting applies on actor-addressed
    // paths only, where there is an actor to key on.
    let credential = decrypt_master_credential_string(encryption_keys, &authorized).await?;

    Ok(ProxyTarget {
        platform_binding: false,
        apex_binding: None,
        catalog_is_public: super::catalog_service::is_public_unowned_discovery_entry(&service),
        catalog_slug: Some(service.slug.clone()),
        execution_request: None,
        execution_permission: None,
        credential_deferred: false,
        workspace_destinations_pending: super::destination_routing::workspace_destinations_pending(
            &service,
        ),
        target_id: None,
        base_url: service.base_url.clone(),
        auth_method: service.auth_method.clone(),
        auth_key_name: service.auth_key_name.clone(),
        credential,
        service,
        catalog_default_headers,
        user_service_default_headers: Vec::new(),
        ws_frame_injections,
        connection_id: None,
    })
}

/// Resolve the granted catalog endpoint without inheriting owner connections.
pub async fn resolve_curation_proxy_target(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    sa: &ServiceAccount,
    service_id: &str,
    platform_user_rate_limit: crate::mw::rate_limit::PlatformUserRateLimitPolicy,
) -> AppResult<(ProxyTarget, bool)> {
    let service = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! {"_id": service_id, "is_active": true, "service_type": "http"})
        .await?
        .ok_or_else(|| AppError::NotFound("HTTP catalog service not found".into()))?;
    super::platform_key_service::require_ordinary_use(&service)?;
    super::retired_service_service::require_available(&service)?;
    let scope_authorized_editor =
        sa.purpose == ServiceAccountPurpose::CatalogEditor && sa.catalog_scope_authorized;
    if !scope_authorized_editor && service.proxy_operation_policy.is_none() {
        return Err(AppError::Forbidden(
            "Curation proxy target requires an explicit proxy operation policy".into(),
        ));
    }
    if service.service_category == "provider" {
        return Err(AppError::Forbidden(
            "Provider services cannot be proxied".into(),
        ));
    }
    let connection = db
        .collection::<UserServiceConnection>(USER_SERVICE_CONNECTIONS)
        .find_one(doc! {"user_id": &sa.id, "service_id": service_id})
        .await?;
    if connection.as_ref().is_some_and(|c| !c.is_active) {
        return Err(AppError::Forbidden(
            "Service account connection is disabled".into(),
        ));
    }
    let (credential, master_credential) = match connection
        .as_ref()
        .filter(|row| row.credential_encrypted.is_some())
    {
        Some(connection) => (
            decrypt_user_credential(encryption_keys, connection).await?,
            false,
        ),
        None if service.auth_method == "none" && !service.requires_user_credential => {
            (Zeroizing::default(), false)
        }
        None if scope_authorized_editor
            && is_valid_master_credential_service(&service)
            && matches!(service.identity_propagation_mode.as_str(), "jwt" | "both")
            && service.platform_key.is_none()
            && service.destination_targets.is_empty() =>
        {
            let actor = EffectiveActor::from_user_id(&sa.id);
            let authorized = authorize_master_credential(db, &service, &actor).await?;
            crate::mw::rate_limit::enforce_platform_user_limit(
                db,
                platform_user_rate_limit,
                &service.id,
                &sa.id,
            )
            .await?;
            (
                decrypt_master_credential_string(encryption_keys, &authorized).await?,
                true,
            )
        }
        None => {
            return Err(AppError::Forbidden(
                "A dedicated service-account connection credential is required".into(),
            ));
        }
    };
    Ok((
        ProxyTarget {
            platform_binding: false,
            apex_binding: None,
            catalog_is_public: super::catalog_service::is_public_unowned_discovery_entry(&service),
            catalog_slug: Some(service.slug.clone()),
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending:
                super::destination_routing::workspace_destinations_pending(&service),
            target_id: None,
            base_url: service.base_url.clone(),
            auth_method: service.auth_method.clone(),
            auth_key_name: service.auth_key_name.clone(),
            credential,
            catalog_default_headers: CatalogHeaders::load(Some(encryption_keys), &service).await?,
            user_service_default_headers: Vec::new(),
            ws_frame_injections: Vec::new(),
            connection_id: None,
            service,
        },
        master_credential,
    ))
}

/// Resolve the downstream service and credential for a proxy request.
///
/// Enforces that the user has an active connection. For "connection" services,
/// uses the per-user credential. For "internal" services, uses the master credential.
/// Provider services are not proxyable.
pub async fn resolve_proxy_target(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    service_id: &str,
    platform_user_rate_limit: crate::mw::rate_limit::PlatformUserRateLimitPolicy,
) -> AppResult<ProxyTarget> {
    // Load the downstream service
    let mut service = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "_id": service_id })
        .await?
        .ok_or_else(|| AppError::NotFound("Downstream service not found".to_string()))?;

    super::platform_key_service::require_ordinary_use(&service)?;
    super::retired_service_service::require_available(&service)?;
    super::catalog_service::require_connection_access(db, user_id, &service).await?;
    if !service.is_active {
        return Err(AppError::BadRequest("Service is inactive".to_string()));
    }

    if service.service_type != "http" {
        return Err(AppError::BadRequest(
            "SSH services are not available through the HTTP proxy".to_string(),
        ));
    }

    // Provider services cannot be proxied to
    if service.service_category == "provider" {
        return Err(AppError::BadRequest(
            "Provider services are not proxyable".to_string(),
        ));
    }

    // Check for user connection (required for credential services, optional for auto-connect)
    let user_conn = db
        .collection::<UserServiceConnection>(USER_SERVICE_CONNECTIONS)
        .find_one(doc! {
            "user_id": user_id,
            "service_id": service_id,
        })
        .await?;

    // If user has explicitly disconnected (is_active: false), block access
    if let Some(ref conn) = user_conn
        && !conn.is_active
    {
        return Err(AppError::Forbidden(
            "You have disconnected from this service".to_string(),
        ));
    }

    if service.platform_key.is_some()
        && user_conn.is_none()
        && !user_has_legacy_personal_connection(db, user_id, None, Some(&service.id)).await?
    {
        return resolve_catalog_platform_target(
            db,
            encryption_keys,
            user_id,
            service,
            platform_user_rate_limit,
        )
        .await;
    }

    // For services requiring user credentials, a connection record is mandatory
    if service.requires_user_credential && user_conn.is_none() {
        return Err(AppError::Forbidden(
            "You must connect to this service before making requests".to_string(),
        ));
    }

    // No-auth services: skip credential handling entirely.
    //
    // Still resolve the gateway URL override so per-user gateway
    // services (e.g. OpenClaw, where the seed `base_url` is the
    // `https://openclaw-gateway.invalid` placeholder and the real URL
    // lives on `UserProviderToken.gateway_url`) get the right
    // `base_url` on the strict path -- which is what the direct WS
    // route uses. Errors propagate so a missing gateway URL surfaces
    // as `Connect your <provider> instance first` instead of building
    // a request against the placeholder. See ChronoAIProject/NyxID#160.
    if service.auth_method == "none" {
        if service.provider_config_id.is_none() && service.platform_key.is_some() {
            super::platform_key_service::require(db, &service, user_id).await?;
        }
        let base_url = resolve_gateway_url_override(db, user_id, &mut service)
            .await?
            .unwrap_or_else(|| service.base_url.clone());
        let catalog_default_headers = CatalogHeaders::load(Some(encryption_keys), &service).await?;
        let ws_frame_injections = service.ws_frame_injections.clone();
        return Ok(ProxyTarget {
            platform_binding: false,
            apex_binding: None,
            catalog_is_public: super::catalog_service::is_public_unowned_discovery_entry(&service),
            catalog_slug: Some(service.slug.clone()),
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending:
                super::destination_routing::workspace_destinations_pending(&service),
            target_id: None,
            base_url,
            auth_method: service.auth_method.clone(),
            auth_key_name: service.auth_key_name.clone(),
            credential: Default::default(),
            service,
            catalog_default_headers,
            user_service_default_headers: Vec::new(),
            ws_frame_injections,
            // Legacy single-tenant path: no per-connection multiplexing.
            connection_id: None,
        });
    }

    // Determine which credential to use
    let credential = if service.requires_user_credential {
        let connection = user_conn
            .as_ref()
            .filter(|row| row.credential_encrypted.is_some())
            .ok_or_else(|| {
                AppError::BadRequest(
                    "Connection is missing credential. Please reconnect with your API key."
                        .to_string(),
                )
            })?;
        decrypt_user_credential(encryption_keys, connection).await?
    } else if master_credential_required(&service) {
        let actor = EffectiveActor::from_user_id(user_id.to_string());
        let authorized = authorize_master_credential(db, &service, &actor).await?;
        crate::mw::rate_limit::enforce_platform_user_limit(
            db,
            platform_user_rate_limit,
            &service.id,
            &actor.user_id,
        )
        .await?;
        decrypt_master_credential_string(encryption_keys, &authorized).await?
    } else {
        Zeroizing::default()
    };

    let base_url = resolve_gateway_url_override(db, user_id, &mut service)
        .await?
        .unwrap_or_else(|| service.base_url.clone());

    let catalog_default_headers = CatalogHeaders::load(Some(encryption_keys), &service).await?;
    let ws_frame_injections = service.ws_frame_injections.clone();
    Ok(ProxyTarget {
        platform_binding: false,
        apex_binding: None,
        catalog_is_public: super::catalog_service::is_public_unowned_discovery_entry(&service),
        catalog_slug: Some(service.slug.clone()),
        execution_request: None,
        execution_permission: None,
        credential_deferred: false,
        workspace_destinations_pending: super::destination_routing::workspace_destinations_pending(
            &service,
        ),
        target_id: None,
        base_url,
        auth_method: service.auth_method.clone(),
        auth_key_name: service.auth_key_name.clone(),
        credential,
        service,
        catalog_default_headers,
        user_service_default_headers: Vec::new(),
        ws_frame_injections,
        connection_id: None,
    })
}

/// Resolve proxy target with lenient credential handling for node-routed requests.
///
pub(crate) async fn resolve_catalog_platform_target(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    owner_id: &str,
    mut service: DownstreamService,
    rate_limit: crate::mw::rate_limit::PlatformUserRateLimitPolicy,
) -> AppResult<ProxyTarget> {
    if super::platform_key_service::no_auth_platform_service(&service) {
        super::platform_key_service::require(db, &service, owner_id).await?;
        return Ok(ProxyTarget {
            platform_binding: false,
            apex_binding: None,
            catalog_is_public: super::catalog_service::is_public_unowned_discovery_entry(&service),
            catalog_slug: Some(service.slug.clone()),
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending:
                super::destination_routing::workspace_destinations_pending(&service),
            target_id: None,
            base_url: service.base_url.clone(),
            auth_method: "none".into(),
            auth_key_name: String::new(),
            credential: Default::default(),
            catalog_default_headers: CatalogHeaders::load(Some(encryption_keys), &service).await?,
            user_service_default_headers: vec![],
            ws_frame_injections: service.ws_frame_injections.clone(),
            connection_id: None,
            service,
        });
    }
    let actor = EffectiveActor::from_user_id(owner_id);
    let authorized = authorize_master_credential(db, &service, &actor).await?;
    let (auth_method, auth_key_name) =
        super::platform_key_service::effective_auth(db, &service).await?;
    crate::mw::rate_limit::enforce_platform_user_limit(db, rate_limit, &service.id, owner_id)
        .await?;
    let credential = decrypt_master_credential_string(encryption_keys, &authorized).await?;
    service.auth_method = auth_method.clone();
    service.auth_key_name = auth_key_name.clone();
    service.requires_user_credential = false;
    Ok(ProxyTarget {
        platform_binding: false,
        apex_binding: None,
        catalog_is_public: super::catalog_service::is_public_unowned_discovery_entry(&service),
        catalog_slug: Some(service.slug.clone()),
        execution_request: None,
        execution_permission: None,
        credential_deferred: false,
        workspace_destinations_pending: super::destination_routing::workspace_destinations_pending(
            &service,
        ),
        target_id: None,
        base_url: service.base_url.clone(),
        auth_method,
        auth_key_name,
        credential,
        catalog_default_headers: CatalogHeaders::load(Some(encryption_keys), &service).await?,
        user_service_default_headers: vec![],
        ws_frame_injections: service.ws_frame_injections.clone(),
        connection_id: None,
        service,
    })
}

/// Unlike `resolve_proxy_target()`, this does NOT require a connection record or
/// credential for "connection" services. Returns `(ProxyTarget, has_credential)`
/// where `has_credential` indicates whether a server-side credential was resolved
/// (i.e. standard proxy fallback is viable).
pub async fn resolve_proxy_target_lenient(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    service_id: &str,
    platform_user_rate_limit: crate::mw::rate_limit::PlatformUserRateLimitPolicy,
) -> AppResult<(ProxyTarget, bool)> {
    let mut service = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "_id": service_id })
        .await?
        .ok_or_else(|| AppError::NotFound("Downstream service not found".to_string()))?;

    super::platform_key_service::require_ordinary_use(&service)?;
    super::retired_service_service::require_available(&service)?;
    super::catalog_service::require_connection_access(db, user_id, &service).await?;
    if !service.is_active {
        return Err(AppError::BadRequest("Service is inactive".to_string()));
    }

    if service.service_type != "http" {
        return Err(AppError::BadRequest(
            "SSH services are not available through the HTTP proxy".to_string(),
        ));
    }

    if service.service_category == "provider" {
        return Err(AppError::BadRequest(
            "Provider services are not proxyable".to_string(),
        ));
    }

    // No-auth services: no credential needed.
    //
    // Resolve the gateway URL override so per-user gateway services
    // (e.g. OpenClaw, where the seed `base_url` is the
    // `https://openclaw-gateway.invalid` placeholder and the real URL
    // lives on `UserProviderToken.gateway_url`) get the right
    // `base_url` -- but tolerate a missing server-side gateway URL.
    // The lenient path is used for node-routed requests, where the
    // node agent has the target URL configured locally; treating
    // "no UserProviderToken" as a hard error here would break
    // node-managed OpenClaw setups that intentionally keep the URL
    // off the server. We hand the node an empty `base_url` so its
    // `proxy_executor` falls back to the credential's `target_url()`.
    //
    // The returned `has_server_credential` flag must reflect whether
    // the SERVER on its own can complete the request without the
    // node. For the empty-base_url case it cannot: a direct fallback
    // would call `forward_request` against `""` and surface as an
    // internal error instead of the intended "node offline" failure.
    // So we only mark the server target viable when we resolved a
    // concrete URL (either the user's gateway override or the seed
    // base_url for non-gateway services).
    // See ChronoAIProject/NyxID#160.
    if service.platform_key.is_some()
        && !user_has_legacy_personal_connection(db, user_id, None, Some(&service.id)).await?
    {
        let target = resolve_catalog_platform_target(
            db,
            encryption_keys,
            user_id,
            service,
            platform_user_rate_limit,
        )
        .await?;
        return Ok((target, true));
    }
    if service.auth_method == "none" {
        if service.provider_config_id.is_none() && service.platform_key.is_some() {
            super::platform_key_service::require(db, &service, user_id).await?;
        }
        let (base_url, has_server_credential) =
            match resolve_gateway_url_override(db, user_id, &mut service).await {
                Ok(Some(url)) => (url, true),
                Ok(None) => (service.base_url.clone(), true),
                Err(_) => (String::new(), false),
            };
        let catalog_default_headers = CatalogHeaders::load(Some(encryption_keys), &service).await?;
        let ws_frame_injections = service.ws_frame_injections.clone();
        return Ok((
            ProxyTarget {
                platform_binding: false,
                apex_binding: None,
                catalog_is_public: super::catalog_service::is_public_unowned_discovery_entry(
                    &service,
                ),
                catalog_slug: Some(service.slug.clone()),
                execution_request: None,
                execution_permission: None,
                credential_deferred: false,
                workspace_destinations_pending:
                    super::destination_routing::workspace_destinations_pending(&service),
                target_id: None,
                base_url,
                auth_method: service.auth_method.clone(),
                auth_key_name: service.auth_key_name.clone(),
                credential: Default::default(),
                service,
                catalog_default_headers,
                user_service_default_headers: Vec::new(),
                ws_frame_injections,
                connection_id: None,
            },
            has_server_credential,
        ));
    }

    // Try to resolve a credential, but don't fail if missing
    let user_conn = db
        .collection::<UserServiceConnection>(USER_SERVICE_CONNECTIONS)
        .find_one(doc! {
            "user_id": user_id,
            "service_id": service_id,
        })
        .await?;

    // Respect explicit disconnection even in lenient mode
    if let Some(ref conn) = user_conn
        && !conn.is_active
    {
        return Err(AppError::Forbidden(
            "You have disconnected from this service".to_string(),
        ));
    }

    let (credential, has_credential) = if service.requires_user_credential {
        match user_conn
            .as_ref()
            .filter(|row| row.credential_encrypted.is_some())
        {
            Some(connection) => (
                decrypt_user_credential(encryption_keys, connection).await?,
                true,
            ),
            None => (Zeroizing::default(), false),
        }
    } else if master_credential_required(&service) {
        let actor = EffectiveActor::from_user_id(user_id.to_string());
        let authorized = authorize_master_credential(db, &service, &actor).await?;
        crate::mw::rate_limit::enforce_platform_user_limit(
            db,
            platform_user_rate_limit,
            &service.id,
            &actor.user_id,
        )
        .await?;
        (
            decrypt_master_credential_string(encryption_keys, &authorized).await?,
            true,
        )
    } else {
        (Zeroizing::default(), false)
    };

    let base_url = resolve_gateway_url_override(db, user_id, &mut service)
        .await?
        .unwrap_or_else(|| service.base_url.clone());

    let catalog_default_headers = CatalogHeaders::load(Some(encryption_keys), &service).await?;
    let ws_frame_injections = service.ws_frame_injections.clone();
    Ok((
        ProxyTarget {
            platform_binding: false,
            apex_binding: None,
            catalog_is_public: super::catalog_service::is_public_unowned_discovery_entry(&service),
            catalog_slug: Some(service.slug.clone()),
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending:
                super::destination_routing::workspace_destinations_pending(&service),
            target_id: None,
            base_url,
            auth_method: service.auth_method.clone(),
            auth_key_name: service.auth_key_name.clone(),
            credential,
            service,
            catalog_default_headers,
            user_service_default_headers: Vec::new(),
            ws_frame_injections,
            connection_id: None,
        },
        has_credential,
    ))
}

/// Result of resolving a proxy target from the UserService model.
pub struct UserServiceResolution {
    pub target: ProxyTarget,
    /// Immutable catalog identity for protocol-specific adapters. This stays
    /// canonical when the user-facing `UserService.slug` is disambiguated.
    pub catalog_service_slug: Option<String>,
    pub node_id: Option<String>,
    pub user_service_id: String,
    pub has_server_credential: bool,
    /// Identity of the UserApiKey injected after resolution. `None` for
    /// no-auth and catalog master-credential paths.
    pub api_key_id: Option<String>,
    /// `UserApiKey.credential_epoch` of that key, or `1` when no user key
    /// was resolved.
    pub credential_epoch: i64,
    /// Stable, non-secret revision of the catalog master credential. Catalog
    /// rows keep credential_epoch at one, so health fencing uses this metadata
    /// to distinguish a rotated platform key.
    pub master_credential_revision: Option<String>,
    /// True when the injected credential is the catalog service's master
    /// credential (auto-provisioned UserService with no user key), not a
    /// key the user supplied. Drives resale credential classification.
    pub master_credential: bool,
    /// OAuth app provenance of the resolved UserApiKey, for platform charging.
    pub credential_source: Option<String>,
    /// Set when the resolved UserService was reached via org membership
    /// (the actor has no personal copy). `None` means personal credentials.
    pub org_routing: Option<OrgRouting>,
    /// Set when a slug resolved through a `ServicePool` before selecting
    /// the concrete `UserService` member.
    pub pool_selection: Option<service_pool_service::PoolSelection>,
    /// True when the resolved UserService is a platform-managed,
    /// credential-free auto-provisioned catalog service. Approval resolution
    /// uses this only to suppress the implicit global default; explicit
    /// per-service policies remain authoritative.
    pub is_auto_connected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalResolutionHint {
    pub service_id: String,
    pub service_owner_id: String,
    pub is_auto_connected: bool,
}

/// Audit metadata for proxy calls that resolved through an org membership
/// instead of the actor's own credentials.
#[derive(Debug, Clone)]
pub struct OrgRouting {
    pub org_user_id: String,
    pub member_user_id: String,
    pub membership_id: String,
}

fn admin_only_allows_role(
    user_service: &UserService,
    role: crate::models::org_membership::OrgRole,
) -> bool {
    crate::services::user_service_service::role_can_proxy_service(role, user_service)
}

async fn lookup_service_pool_member(
    db: &mongodb::Database,
    owner_id: &str,
    slug: Option<&str>,
) -> AppResult<Option<(UserService, service_pool_service::PoolSelection)>> {
    match slug {
        Some(slug) => service_pool_service::resolve_member(db, owner_id, slug).await,
        None => Ok(None),
    }
}

#[derive(Clone, Copy)]
pub struct ProxyExecutionContext<'a> {
    pool: bool,
    assistant_chat: Option<&'a super::assistant_acknowledgement_service::ChatAuthority>,
    shared_access: Option<&'a super::shared_agent_service::RequestAccess>,
    pub connection_expiry_notifier: Option<&'a ConnectionExpiryNotifier>,
    pub platform_user_rate_limit: crate::mw::rate_limit::PlatformUserRateLimitPolicy,
}

impl<'a> ProxyExecutionContext<'a> {
    pub(crate) fn with_pool(mut self) -> Self {
        self.pool = true;
        self
    }
    pub fn with_assistant_chat(
        mut self,
        chat: Option<&'a super::assistant_acknowledgement_service::ChatAuthority>,
    ) -> Self {
        self.assistant_chat = chat;
        self
    }
    pub fn with_assistant_access(
        mut self,
        access: Option<&'a super::org_agent_service::RequestAccess>,
    ) -> Self {
        self.shared_access = access.and_then(|a| a.shared());
        self
    }
    pub const fn new(
        connection_expiry_notifier: Option<&'a ConnectionExpiryNotifier>,
        platform_user_rate_limit: crate::mw::rate_limit::PlatformUserRateLimitPolicy,
    ) -> Self {
        Self {
            pool: false,
            connection_expiry_notifier,
            platform_user_rate_limit,
            shared_access: None,
            assistant_chat: None,
        }
    }
}

#[derive(Clone, Copy)]
struct ProxyCredentialResolution<'a> {
    pool: bool,
    assistant_chat: Option<&'a super::assistant_acknowledgement_service::ChatAuthority>,
    shared_access: Option<&'a super::shared_agent_service::RequestAccess>,
    connection_expiry_notifier: Option<&'a ConnectionExpiryNotifier>,
    platform_user_rate_limit: crate::mw::rate_limit::PlatformUserRateLimitPolicy,
    materialize_credentials: bool,
    resolve_header_values: bool,
}

impl<'a> ProxyCredentialResolution<'a> {
    fn materialize(context: ProxyExecutionContext<'a>) -> Self {
        Self {
            pool: context.pool,
            shared_access: context.shared_access,
            assistant_chat: context.assistant_chat,
            connection_expiry_notifier: context.connection_expiry_notifier,
            platform_user_rate_limit: context.platform_user_rate_limit,
            materialize_credentials: true,
            resolve_header_values: true,
        }
    }

    fn read_only_snapshot() -> Self {
        Self {
            pool: false,
            shared_access: None,
            assistant_chat: None,
            connection_expiry_notifier: None,
            platform_user_rate_limit: crate::mw::rate_limit::PlatformUserRateLimitPolicy::disabled(
            ),
            materialize_credentials: false,
            resolve_header_values: true,
        }
    }
}

/// Resolve proxy target from the new UserService model.
///
/// Resolution order (critical -- see ChronoAIProject/NyxID#209 Codex review):
///
/// 1. **Personal new-path `UserService`** (short-circuit). Most common case.
/// 2. **Legacy personal guard.** If the user has a pre-migration personal
///    `UserServiceConnection` or `UserProviderToken` for this slug, return
///    `Ok(None)` so the handler runs its legacy path. The legacy personal
///    connection must outrank any org-shared credential the user might
///    inherit; otherwise joining an org silently retargets the user's own
///    creds, or worse, blocks them with a 403 when the org membership is
///    viewer / scope-restricted.
/// 3. **Org fallback.** Bounded by a wall-clock timeout. Only runs when
///    the user has *no* personal connection of any kind.
///
/// Returns `Ok(Some(UserServiceResolution))` when a target is resolved.
/// Returns `Ok(None)` to signal the caller should fall back to old resolution.
pub async fn resolve_proxy_target_from_user_service(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    _node_ws_manager: &Arc<NodeWsManager>,
    user_id: &str,
    slug: Option<&str>,
    catalog_service_id: Option<&str>,
    execution_context: ProxyExecutionContext<'_>,
) -> AppResult<Option<UserServiceResolution>> {
    resolve_proxy_target_from_user_service_with_mode(
        db,
        Some(encryption_keys),
        user_id,
        slug,
        catalog_service_id,
        ProxyCredentialResolution::materialize(execution_context),
        true,
    )
    .await
}

/// Resolve the configured model slug with the same personal/legacy/org order
/// as execution, without credential effects or pool selection. Only the guest
/// default-route gate uses this; ordinary requests retain their existing work.
pub(crate) async fn read_default_model_authority(
    db: &mongodb::Database,
    actor: &str,
    slug: &str,
) -> AppResult<Option<UserServiceResolution>> {
    resolve_proxy_target_from_user_service_with_mode(
        db,
        None,
        actor,
        Some(slug),
        None,
        ProxyCredentialResolution {
            resolve_header_values: false,
            ..ProxyCredentialResolution::read_only_snapshot()
        },
        false,
    )
    .await
}

async fn refuse_model_pool(
    db: &mongodb::Database,
    owner: &str,
    slug: Option<&str>,
) -> AppResult<()> {
    if let Some(slug) = slug
        && db
            .collection::<mongodb::bson::Document>("service_pools")
            .find_one(doc! {"user_id":owner,"slug":slug,"is_active":true})
            .await?
            .is_some()
    {
        return Err(AppError::GuestModelRouteRequired);
    }
    Ok(())
}

async fn resolve_proxy_target_from_user_service_with_mode(
    db: &mongodb::Database,
    encryption_keys: Option<&EncryptionKeys>,
    user_id: &str,
    slug: Option<&str>,
    catalog_service_id: Option<&str>,
    credential_resolution: ProxyCredentialResolution<'_>,
    allow_pools: bool,
) -> AppResult<Option<UserServiceResolution>> {
    // Keep catalog/credential resolution state on the heap; callers combine
    // several of these futures when revalidating delegated execution.
    Box::pin(async move {
        // NyxID#974 routing boundary: identical-instance service pools belong
        // here, before `finish_resolution()`, because this function is the
        // authoritative place that preserves personal/legacy/org precedence and
        // chooses the concrete `UserService`. `node_routing_service` only handles
        // node failover after a service member has already been selected.

        // 1. Personal lookup (short-circuit for the common case).
        let personal = lookup_user_service(db, user_id, slug, catalog_service_id).await?;
        if let Some(us) = personal {
            return Ok(Some(
                finish_resolution(
                    db,
                    encryption_keys,
                    user_id,
                    us,
                    None,
                    None,
                    credential_resolution,
                )
                .await?,
            ));
        }
        if !allow_pools && catalog_service_id.is_none() {
            refuse_model_pool(db, user_id, slug).await?;
        }
        if allow_pools
            && catalog_service_id.is_none()
            && let Some((us, pool_selection)) =
                lookup_service_pool_member(db, user_id, slug).await?
        {
            tracing::debug!(
                user_id = %user_id,
                pool_id = %pool_selection.pool_id,
                pool_slug = %pool_selection.pool_slug,
                chosen_user_service_id = %pool_selection.selected_member_id,
                strategy = %pool_selection.strategy.as_str(),
                "Resolved proxy target via service pool"
            );
            return Ok(Some(
                finish_resolution(
                    db,
                    encryption_keys,
                    user_id,
                    us,
                    None,
                    Some(pool_selection),
                    credential_resolution,
                )
                .await?,
            ));
        }

        // 2. Legacy personal guard. Preserves the invariant that pre-migration
        //    personal connections beat org-shared credentials. See function doc.
        if user_has_legacy_personal_connection(db, user_id, slug, catalog_service_id).await? {
            if !allow_pools {
                return Err(AppError::GuestModelRouteRequired);
            }
            return Ok(None);
        }

        // 3. Org fallback. Bounded by a wall-clock timeout so a degraded Mongo
        //    doesn't make every proxy 404 hang.
        let memberships =
            match crate::services::org_service::find_active_memberships_with_timeout(db, user_id)
                .await
            {
                Ok(rows) => rows,
                Err(crate::errors::AppError::OrgQueryTimeout) => {
                    return Err(AppError::OrgQueryTimeout);
                }
                Err(crate::errors::AppError::NotFound(_)) => {
                    tracing::debug!(
                        resolution_user_id = %user_id,
                        "Proxy resolution id is not a user; treating org memberships as empty"
                    );
                    Vec::new()
                }
                Err(e) => return Err(e),
            };
        if memberships.is_empty() {
            return Ok(None);
        }

        // 3. Walk memberships in priority order. find_active_memberships_with_timeout
        //    has already moved primary_org_id to the front.
        let mut role_denied = false;
        for membership in &memberships {
            let org_us =
                lookup_user_service(db, &membership.org_user_id, slug, catalog_service_id).await?;
            let (org_us, pool_selection) = if let Some(org_us) = org_us {
                (org_us, None)
            } else if catalog_service_id.is_none() {
                if !allow_pools {
                    refuse_model_pool(db, &membership.org_user_id, slug).await?;
                    continue;
                }
                match lookup_service_pool_member(db, &membership.org_user_id, slug).await? {
                    Some((svc, selection)) => (svc, Some(selection)),
                    None => continue,
                }
            } else {
                continue;
            };

            // Role check: Viewer cannot proxy.
            if !membership.role.can_proxy() {
                role_denied = true;
                tracing::debug!(
                    user_id = %user_id,
                    org_user_id = %membership.org_user_id,
                    role = ?membership.role,
                    "Org membership role insufficient for proxy"
                );
                continue;
            }

            if !admin_only_allows_role(&org_us, membership.role) {
                role_denied = true;
                tracing::debug!(
                    user_id = %user_id,
                    org_user_id = %membership.org_user_id,
                    user_service_id = %org_us.id,
                    role = ?membership.role,
                    "Org membership role blocked by admin_only service policy"
                );
                continue;
            }

            // Scope check: inherited role defaults or member overrides may
            // restrict access to a subset.
            let effective_scope =
                crate::services::org_role_scope_service::effective_scope_for_membership(
                    db, membership,
                )
                .await?;
            if !crate::services::org_role_scope_service::scope_allows(&effective_scope, &org_us.id)
            {
                role_denied = true;
                tracing::debug!(
                    user_id = %user_id,
                    org_user_id = %membership.org_user_id,
                    user_service_id = %org_us.id,
                    "User not in effective service scope for this org membership"
                );
                continue;
            }

            let routing = OrgRouting {
                org_user_id: membership.org_user_id.clone(),
                member_user_id: user_id.to_string(),
                membership_id: membership.id.clone(),
            };
            return Ok(Some(
                finish_resolution(
                    db,
                    encryption_keys,
                    &membership.org_user_id,
                    org_us,
                    Some(routing),
                    pool_selection,
                    credential_resolution,
                )
                .await?,
            ));
        }

        // No org service matched. If at least one was found but blocked by role
        // or scope, surface that as a 403 instead of a generic 404 -- the user
        // gets a clearer error and the audit trail captures the denial.
        if role_denied {
            return Err(AppError::OrgRoleInsufficient(
                "your role in the owning org does not permit using this service".to_string(),
            ));
        }
        Ok(None)
    })
    .await
}

/// Return true when the user has a legacy (pre-migration) personal
/// connection for the given service slug or catalog_service_id.
///
/// "Legacy personal connection" means one of:
///
/// - a row in `user_service_connections` keyed by the corresponding
///   `DownstreamService.id`, OR
/// - a row in `user_provider_tokens` keyed by the service's
///   `provider_config_id` with a non-revoked status.
///
/// Used by the proxy resolver to defer to the legacy path BEFORE running
/// the org fallback. Legacy personal credentials must outrank org-shared
/// ones during migration; otherwise joining an org silently retargets a
/// user's own creds or hits an org scope/role 403.
///
/// Expensive? One indexed lookup in `downstream_services` plus at most one
/// count on each of `user_service_connections` / `user_provider_tokens`.
/// The short-circuits keep the common "no legacy at all" case to ~2 round
/// trips. Users fully migrated to `UserService` never hit this path.
pub(crate) async fn user_has_legacy_personal_connection(
    db: &mongodb::Database,
    user_id: &str,
    slug: Option<&str>,
    catalog_service_id: Option<&str>,
) -> AppResult<bool> {
    // Resolve to a DownstreamService so we can look up the legacy tables.
    let downstream: Option<DownstreamService> = if let Some(csid) = catalog_service_id {
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "_id": csid })
            .await?
    } else if let Some(s) = slug {
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "slug": s, "is_active": true })
            .await?
    } else {
        return Ok(false);
    };

    let Some(downstream) = downstream else {
        return Ok(false);
    };

    // 1. Direct user -> service connection (covers `UserServiceConnection`
    //    credentials in the legacy path).
    let conn_count = db
        .collection::<UserServiceConnection>(USER_SERVICE_CONNECTIONS)
        .count_documents(doc! {
            "user_id": user_id,
            "service_id": &downstream.id,
        })
        .await?;
    if conn_count > 0 {
        return Ok(true);
    }

    // 2. Provider token (covers legacy provider-backed services like the
    //    old OpenAI/Anthropic connections that used UserProviderToken).
    if let Some(provider_config_id) = &downstream.provider_config_id {
        let token_count = db
            .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .count_documents(legacy_personal_provider_token_filter(
                user_id,
                provider_config_id,
            ))
            .await?;
        if token_count > 0 {
            return Ok(true);
        }
    }

    Ok(false)
}

/// Canonical legacy provider-token eligibility used before organization fallback.
pub(crate) fn legacy_personal_provider_token_filter(
    user_id: &str,
    provider_config_id: &str,
) -> mongodb::bson::Document {
    doc! {
        "user_id": user_id,
        "provider_config_id": provider_config_id,
        "status": { "$in": ["active", "expired", "refresh_failed"] },
    }
}

/// Block a viewer from riding the legacy `DownstreamService` fallthrough
/// path into the approval flow for a service their org shares.
///
/// This is called after `resolve_proxy_target_from_user_service` has
/// returned `Ok(None)` (meaning no personal or active org-owned
/// `UserService` matched) but BEFORE we fall back to
/// `resolve_service_by_slug` + `execute_proxy`, which has no org role
/// check and would otherwise enter the approval flow.
///
/// Returns `Err(OrgRoleInsufficient)` when the caller has an active
/// viewer membership in an org that has any presence for this downstream
/// service:
///
/// - a `UserService` on the org user (regardless of `is_active`) that
///   matches by slug OR by `catalog_service_id`, OR
/// - a legacy `UserServiceConnection` on `(org_user_id, downstream_id)`, OR
/// - a legacy `UserProviderToken` on `(org_user_id, provider_config_id)`
///   with non-revoked status.
///
/// Without this guard, issue #375 lets a viewer trigger approval
/// requests (and in grant-mode orgs, mint an org-wide grant) simply by
/// using the bare-slug route instead of `?_nyxid_via=`. See
/// `proxy_request_by_slug` / `proxy_request` / `llm_proxy_request` for
/// the call sites.
///
/// Safety note: the main resolver returns `Ok(None)` only when the
/// caller has no personal `UserService`, no legacy personal connection
/// for the slug, and no usable org-owned `UserService` to route
/// through. Any org presence we detect here is therefore by
/// construction a viewer-blocked case, not a legitimate path the
/// caller could have taken otherwise.
pub async fn guard_slug_against_viewer_orgs(
    db: &mongodb::Database,
    actor_user_id: &str,
    slug: Option<&str>,
    catalog_service_id: Option<&str>,
) -> AppResult<()> {
    // Resolve the DownstreamService so we can check legacy tables by id.
    // If the slug is unknown the normal fallback will 404 anyway -- we
    // have nothing to guard against.
    let downstream: Option<DownstreamService> = if let Some(csid) = catalog_service_id {
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "_id": csid })
            .await?
    } else if let Some(s) = slug {
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "slug": s, "is_active": true })
            .await?
    } else {
        return Ok(());
    };
    let Some(downstream) = downstream else {
        return Ok(());
    };

    // Memberships. Use the timeout-bounded helper so a degraded Mongo
    // can't block the proxy path indefinitely -- consistent with the
    // main resolver. We deliberately swallow `OrgQueryTimeout` here and
    // return `Ok(())` rather than surfacing the timeout, because the
    // caller is about to hit `execute_proxy` which will timeout on its
    // own lookups if Mongo is truly broken. Surfacing here would turn
    // a transient blip into extra 5xx noise.
    let memberships =
        match crate::services::org_service::find_active_memberships_with_timeout(db, actor_user_id)
            .await
        {
            Ok(rows) => rows,
            Err(crate::errors::AppError::OrgQueryTimeout) => return Ok(()),
            Err(crate::errors::AppError::NotFound(_)) => {
                tracing::debug!(
                    actor_user_id = %actor_user_id,
                    "Actor id is not a user; skipping viewer-org guard"
                );
                return Ok(());
            }
            Err(e) => return Err(e),
        };

    for membership in &memberships {
        if membership.role.can_proxy() {
            continue;
        }

        // Look up UserService on the org user that could route to this
        // DownstreamService, WITHOUT the is_active filter. An org
        // UserService counts if:
        //
        //   - its `slug` matches the downstream's canonical slug, OR
        //   - its `slug` matches the route slug the caller used (rare
        //     but legitimate: org admin picked a custom per-user slug
        //     that happens to match the downstream's slug), OR
        //   - its `catalog_service_id` matches the downstream id (the
        //     new-path link between UserService and DownstreamService).
        //
        // Matching any of these means the org has a routable entry for
        // this service; a viewer must not slip through just because
        // admins customized the slug or soft-disabled the row.
        let mut us_or: Vec<mongodb::bson::Document> = Vec::with_capacity(3);
        us_or.push(doc! { "slug": &downstream.slug });
        if let Some(route_slug) = slug
            && route_slug != downstream.slug
        {
            us_or.push(doc! { "slug": route_slug });
        }
        us_or.push(doc! { "catalog_service_id": &downstream.id });
        let us_query = doc! {
            "user_id": &membership.org_user_id,
            "$or": us_or,
        };
        let us_hit = crate::services::service_history::collection::<
            crate::models::user_service::UserService,
        >(db, crate::models::user_service::COLLECTION_NAME)
        .count_documents(us_query)
        .await?;
        if us_hit > 0 {
            return Err(AppError::OrgRoleInsufficient(
                "your role in the owning org does not permit using this service".to_string(),
            ));
        }

        // Legacy UserServiceConnection on the org user.
        let conn_hit = db
            .collection::<UserServiceConnection>(USER_SERVICE_CONNECTIONS)
            .count_documents(doc! {
                "user_id": &membership.org_user_id,
                "service_id": &downstream.id,
            })
            .await?;
        if conn_hit > 0 {
            return Err(AppError::OrgRoleInsufficient(
                "your role in the owning org does not permit using this service".to_string(),
            ));
        }

        // Legacy UserProviderToken on the org user, non-revoked.
        if let Some(provider_config_id) = &downstream.provider_config_id {
            let tok_hit = db
                .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
                .count_documents(doc! {
                    "user_id": &membership.org_user_id,
                    "provider_config_id": provider_config_id,
                    "status": { "$in": ["active", "expired", "refresh_failed"] },
                })
                .await?;
            if tok_hit > 0 {
                return Err(AppError::OrgRoleInsufficient(
                    "your role in the owning org does not permit using this service".to_string(),
                ));
            }
        }
    }

    Ok(())
}

/// Find the effective owner of a `UserService` that matches the given
/// slug or catalog service id, scanning the actor's personal scope first
/// and then any org memberships. Used by callers (e.g. SSH tunnel,
/// channel handlers) that need to know whose approval policy applies
/// without doing the full credential resolution.
///
/// Resolve a proxy target from a specific `UserService` id, bypassing
/// the auto-resolution cascade. Used when the caller passes
/// `?_nyxid_via=<user_service_id>` on the proxy route.
///
/// The caller gets the id from `GET /api/v1/user-services` or
/// `GET /api/v1/keys`, which already list both personal and org-
/// inherited services tagged with `credential_source`. This endpoint
/// lets them explicitly choose which credential to use when both
/// exist for the same slug.
///
/// Access check mirrors what the auto-resolution cascade enforces:
/// - **Direct owner:** always allowed.
/// - **Org admin:** allowed if the effective service scope passes.
/// - **Org member (non-viewer):** allowed if `role.can_proxy()` AND
///   the effective service scope passes.
/// - **Viewer / Forbidden:** denied.
///
/// `expected_slug` and `expected_catalog_service_id` constrain the
/// override to the service named in the route path. Without this check
/// a caller could pass a UserService ID for a *different* service than
/// the one the URL names, silently proxying through an unrelated
/// credential. At least one of the two must be `Some`; the function
/// rejects the resolution when the found UserService doesn't match.
pub async fn resolve_proxy_target_by_user_service_id(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    actor_user_id: &str,
    user_service_id: &str,
    expected_slug: Option<&str>,
    expected_catalog_service_id: Option<&str>,
    execution_context: ProxyExecutionContext<'_>,
) -> AppResult<Option<UserServiceResolution>> {
    resolve_proxy_target_by_user_service_id_with_mode(
        db,
        Some(encryption_keys),
        actor_user_id,
        user_service_id,
        expected_slug,
        expected_catalog_service_id,
        ProxyCredentialResolution::materialize(execution_context),
    )
    .await
}

/// Read-only authority snapshot for approval observation. It follows the same
/// identity and ownership resolver as execution. After policy/ACL admission it
/// authenticates only bounded local default-header values to preserve frozen
/// authority digests. It never refreshes, materializes provider credentials,
/// touches last-used state, or performs an upstream effect.
pub async fn read_proxy_authority_snapshot_by_user_service_id(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    actor_user_id: &str,
    user_service_id: &str,
    expected_slug: Option<&str>,
) -> AppResult<Option<UserServiceResolution>> {
    resolve_proxy_target_by_user_service_id_with_mode(
        db,
        Some(encryption_keys),
        actor_user_id,
        user_service_id,
        expected_slug,
        None,
        ProxyCredentialResolution::read_only_snapshot(),
    )
    .await
}

/// Metadata-only exact shared resolution for pool planning and voice discovery.
pub(crate) async fn read_proxy_authority_snapshot_with_access(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    actor: &str,
    connection: &str,
    expected_slug: Option<&str>,
    access: Option<&super::org_agent_service::RequestAccess>,
) -> AppResult<Option<UserServiceResolution>> {
    resolve_proxy_target_by_user_service_id_with_mode(
        db,
        Some(encryption_keys),
        actor,
        connection,
        expected_slug,
        None,
        ProxyCredentialResolution {
            shared_access: access.and_then(|a| a.shared()),
            ..ProxyCredentialResolution::read_only_snapshot()
        },
    )
    .await
}

async fn resolve_proxy_target_by_user_service_id_with_mode(
    db: &mongodb::Database,
    encryption_keys: Option<&EncryptionKeys>,
    actor_user_id: &str,
    user_service_id: &str,
    expected_slug: Option<&str>,
    expected_catalog_service_id: Option<&str>,
    credential_resolution: ProxyCredentialResolution<'_>,
) -> AppResult<Option<UserServiceResolution>> {
    // Keep catalog/credential resolution state on the heap; callers combine
    // several of these futures when revalidating delegated execution.
    Box::pin(async move {
        let svc = match user_service_service::find_user_service_by_id(db, user_service_id).await? {
            Some(s) => s,
            None => return Ok(None),
        };

        // Access gate: resolve the actor's relationship to the service owner.
        let shared = credential_resolution.shared_access;
        if shared.is_some_and(|a| a.actor() != actor_user_id || !a.allows_resolution(&svc)) {
            return Err(AppError::Forbidden(
                "Shared connection authority mismatch".into(),
            ));
        }
        let access = if shared.is_some() {
            crate::services::org_service::OwnerAccess::Forbidden
        } else {
            crate::services::org_service::resolve_owner_access(db, actor_user_id, &svc.user_id)
                .await?
        };
        let allowed = shared.is_some()
            || match &access {
                crate::services::org_service::OwnerAccess::Direct => true,
                crate::services::org_service::OwnerAccess::AsOrgAdmin { .. } => {
                    access.allows_resource(&svc.id)
                }
                crate::services::org_service::OwnerAccess::AsOrgMember { role, .. } => {
                    role.can_proxy()
                        && admin_only_allows_role(&svc, *role)
                        && access.allows_resource(&svc.id)
                }
                crate::services::org_service::OwnerAccess::Forbidden => false,
            };
        if !allowed {
            if shared.is_none()
                && matches!(access, crate::services::org_service::OwnerAccess::Forbidden)
            {
                return Ok(None);
            }
            return Err(AppError::OrgRoleInsufficient(
                "you do not have proxy access to this service".into(),
            ));
        }

        // Verify the selected UserService matches the route's identity.
        // The slug handler passes expected_slug; the catalog-id handler
        // passes expected_catalog_service_id. Both must match if provided.
        if let Some(slug) = expected_slug
            && svc.slug != slug
        {
            return Err(AppError::BadRequest(format!(
                "_nyxid_via UserService '{user_service_id}' has slug '{}', \
             but the route requested '{slug}'",
                svc.slug
            )));
        }
        if let Some(catalog_id) = expected_catalog_service_id {
            let svc_catalog = svc.catalog_service_id.as_deref().unwrap_or("");
            if svc_catalog != catalog_id {
                return Err(AppError::BadRequest(format!(
                    "_nyxid_via UserService '{user_service_id}' belongs to catalog \
                 service '{svc_catalog}', but the route requested '{catalog_id}'"
                )));
            }
        }

        // Build the org_routing context if the service is org-owned.
        let org_routing = if shared.is_none() && svc.user_id != actor_user_id {
            // The service belongs to an org; build the routing context from
            // the OwnerAccess that we already resolved above. We know the
            // access is at least AsOrgAdmin or AsOrgMember (Viewer was
            // rejected), so we can extract the membership_id.
            let (org_user_id, membership_id) = match &access {
                crate::services::org_service::OwnerAccess::AsOrgAdmin {
                    org_user_id,
                    membership_id,
                    ..
                }
                | crate::services::org_service::OwnerAccess::AsOrgMember {
                    org_user_id,
                    membership_id,
                    ..
                } => (org_user_id.clone(), membership_id.clone()),
                _ => unreachable!("Direct and Forbidden already handled"),
            };
            Some(OrgRouting {
                org_user_id,
                member_user_id: actor_user_id.to_string(),
                membership_id,
            })
        } else {
            None
        };

        let owner_id = svc.user_id.clone();
        Ok(Some(
            finish_resolution(
                db,
                encryption_keys,
                &owner_id,
                svc,
                org_routing,
                None,
                credential_resolution,
            )
            .await?,
        ))
    })
    .await
}

/// Mirrors `resolve_proxy_target_from_user_service` exactly so that the
/// approval policy resolution sees the *same* effective owner the proxy
/// would actually pick at request time. In particular it:
///
/// 1. Returns the actor when there is a personal `UserService`.
/// 2. Returns the actor when the actor has a legacy personal connection
///    (`UserServiceConnection` or `UserProviderToken`) -- those still
///    outrank org-shared credentials during migration.
/// 3. Walks active memberships in `primary_org_id`-priority order
///    (`find_active_memberships_with_timeout`) and applies the same
///    role + scope filters as the proxy resolver.
/// 4. Returns `None` when no UserService is found anywhere; in that
///    case the caller falls back to the actor's own approval policy.
///
/// Does NOT decrypt credentials or load endpoints. Pure ownership lookup.
pub async fn find_effective_service_owner(
    db: &mongodb::Database,
    actor_user_id: &str,
    slug: Option<&str>,
    catalog_service_id: Option<&str>,
) -> AppResult<Option<String>> {
    find_service_owner_inner(db, actor_user_id, slug, catalog_service_id, true).await
}

/// SSH cannot treat a failed membership read as proof that a direct route is safe.
pub(crate) async fn ssh_service_owner(
    db: &mongodb::Database,
    actor: &str,
    catalog: &str,
) -> AppResult<Option<String>> {
    find_service_owner_inner(db, actor, None, Some(catalog), false).await
}

async fn find_service_owner_inner(
    db: &mongodb::Database,
    actor_user_id: &str,
    slug: Option<&str>,
    catalog_service_id: Option<&str>,
    tolerate_membership_timeout: bool,
) -> AppResult<Option<String>> {
    // 1. Personal lookup (short-circuit).
    if let Some(svc) = lookup_user_service(db, actor_user_id, slug, catalog_service_id).await? {
        return Ok(Some(svc.user_id));
    }
    if catalog_service_id.is_none()
        && let Some(slug) = slug
        && let Some(svc) =
            service_pool_service::find_first_viable_member(db, actor_user_id, slug).await?
    {
        return Ok(Some(svc.user_id));
    }

    // 2. Legacy personal guard. Same invariant as the proxy resolver:
    //    pre-migration personal connections outrank org-shared
    //    credentials. Returning the actor here keeps the approval policy
    //    aligned with the legacy path.
    if user_has_legacy_personal_connection(db, actor_user_id, slug, catalog_service_id).await? {
        return Ok(Some(actor_user_id.to_string()));
    }

    // 3. Org fallback in priority order. Use the same timeout-bounded
    //    membership lookup as the proxy resolver so the priority moves
    //    `primary_org_id` to the front. SSH propagates a timeout to the caller.
    let memberships =
        match crate::services::org_service::find_active_memberships_with_timeout(db, actor_user_id)
            .await
        {
            Ok(rows) => rows,
            Err(crate::errors::AppError::OrgQueryTimeout) if tolerate_membership_timeout => {
                return Ok(None);
            }
            Err(crate::errors::AppError::NotFound(_)) => {
                tracing::debug!(
                    actor_user_id = %actor_user_id,
                    "Actor id is not a user; treating approval-owner memberships as empty"
                );
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
    for membership in memberships {
        let org_us =
            lookup_user_service(db, &membership.org_user_id, slug, catalog_service_id).await?;
        let org_us = if let Some(org_us) = org_us {
            org_us
        } else if catalog_service_id.is_none() {
            match slug {
                Some(slug) => match service_pool_service::find_first_viable_member(
                    db,
                    &membership.org_user_id,
                    slug,
                )
                .await?
                {
                    Some(svc) => svc,
                    None => continue,
                },
                None => continue,
            }
        } else {
            continue;
        };
        // Mirror the proxy resolver's role + scope filters.
        if !membership.role.can_proxy() {
            continue;
        }
        if !admin_only_allows_role(&org_us, membership.role) {
            continue;
        }
        let effective_scope =
            crate::services::org_role_scope_service::effective_scope_for_membership(
                db,
                &membership,
            )
            .await?;
        if !crate::services::org_role_scope_service::scope_allows(&effective_scope, &org_us.id) {
            continue;
        }
        return Ok(Some(org_us.user_id));
    }

    Ok(None)
}

#[derive(serde::Deserialize)]
struct ApprovalIdentity {
    #[serde(rename = "_id")]
    id: String,
    user_id: String,
    catalog_service_id: Option<String>,
    source: Option<String>,
}

async fn personal_approval_hint(
    db: &mongodb::Database,
    actor: &str,
    slug: Option<&str>,
    catalog_id: Option<&str>,
) -> AppResult<Option<ApprovalResolutionHint>> {
    let mut filter = doc! { "user_id": actor, "is_active": true };
    if let Some(slug) = slug {
        filter.insert("slug", slug);
    } else if let Some(id) = catalog_id {
        filter.insert("catalog_service_id", id);
    } else {
        return Ok(None);
    }
    let row = super::service_history::collection::<ApprovalIdentity>(
        db,
        crate::models::user_service::COLLECTION_NAME,
    )
    .find_one(filter)
    .projection(doc! { "_id": 1, "user_id": 1, "catalog_service_id": 1, "source": 1 })
    .await?;
    Ok(row.map(|row| ApprovalResolutionHint {
        service_id: row.catalog_service_id.unwrap_or(row.id),
        service_owner_id: row.user_id,
        is_auto_connected: row.source.as_deref() == Some(AUTO_PROVISION_SOURCE),
    }))
}

/// Metadata-only mirror of `resolve_proxy_target_from_user_service` for
/// approval deny preflight. It does not decrypt credentials or load endpoints.
pub async fn find_approval_resolution_hint(
    db: &mongodb::Database,
    actor_user_id: &str,
    slug: Option<&str>,
    catalog_service_id: Option<&str>,
) -> AppResult<Option<ApprovalResolutionHint>> {
    if let Some(hint) = personal_approval_hint(db, actor_user_id, slug, catalog_service_id).await? {
        return Ok(Some(hint));
    }
    if catalog_service_id.is_none()
        && let Some(slug) = slug
        && let Some(svc) =
            service_pool_service::find_first_viable_member(db, actor_user_id, slug).await?
    {
        return Ok(Some(approval_hint_from_user_service(&svc)));
    }

    if user_has_legacy_personal_connection(db, actor_user_id, slug, catalog_service_id).await? {
        return legacy_approval_hint(db, actor_user_id, slug, catalog_service_id).await;
    }

    let memberships =
        match crate::services::org_service::find_active_memberships_with_timeout(db, actor_user_id)
            .await
        {
            Ok(rows) => rows,
            Err(crate::errors::AppError::OrgQueryTimeout) => return Ok(None),
            Err(crate::errors::AppError::NotFound(_)) => return Ok(None),
            Err(e) => return Err(e),
        };

    for membership in memberships {
        let org_us =
            lookup_user_service(db, &membership.org_user_id, slug, catalog_service_id).await?;
        let org_us = if let Some(org_us) = org_us {
            org_us
        } else if catalog_service_id.is_none() {
            match slug {
                Some(slug) => match service_pool_service::find_first_viable_member(
                    db,
                    &membership.org_user_id,
                    slug,
                )
                .await?
                {
                    Some(svc) => svc,
                    None => continue,
                },
                None => continue,
            }
        } else {
            continue;
        };
        if !membership.role.can_proxy() {
            continue;
        }
        if !admin_only_allows_role(&org_us, membership.role) {
            continue;
        }
        let effective_scope =
            crate::services::org_role_scope_service::effective_scope_for_membership(
                db,
                &membership,
            )
            .await?;
        if crate::services::org_role_scope_service::scope_allows(&effective_scope, &org_us.id) {
            return Ok(Some(approval_hint_from_user_service(&org_us)));
        }
    }

    Ok(None)
}

/// Metadata-only mirror of `resolve_proxy_target_by_user_service_id` for
/// approval deny preflight. It validates the same route identity and owner
/// access constraints without decrypting credentials.
pub async fn find_approval_resolution_hint_by_user_service_id(
    db: &mongodb::Database,
    actor_user_id: &str,
    user_service_id: &str,
    expected_slug: Option<&str>,
    expected_catalog_service_id: Option<&str>,
    shared_access: Option<&super::shared_agent_service::RequestAccess>,
) -> AppResult<Option<ApprovalResolutionHint>> {
    // Execution loads the complete live row after preflight. Retain all fields
    // for the separate shared-agent resolution predicate.
    let candidate = if shared_access.is_some() {
        user_service_service::find_user_service_by_id(db, user_service_id).await?
    } else {
        super::service_history::collection::<UserService>(
            db,
            crate::models::user_service::COLLECTION_NAME,
        )
        .find_one(doc! { "_id": user_service_id, "is_active": true })
        .projection(doc! {
            "created_by": 0, "last_change": 0, "icon_url": 0,
            "default_request_headers": 0, "ws_frame_injections": 0,
        })
        .await?
    };
    let Some(svc) = candidate else {
        return Ok(None);
    };

    let allowed = if let Some(shared) = shared_access {
        shared.actor() == actor_user_id && shared.allows_resolution(&svc)
    } else {
        let access =
            crate::services::org_service::resolve_owner_access(db, actor_user_id, &svc.user_id)
                .await?;
        match &access {
            crate::services::org_service::OwnerAccess::Direct => true,
            crate::services::org_service::OwnerAccess::AsOrgAdmin { .. } => {
                access.allows_resource(&svc.id)
            }
            crate::services::org_service::OwnerAccess::AsOrgMember { role, .. } => {
                role.can_proxy()
                    && admin_only_allows_role(&svc, *role)
                    && access.allows_resource(&svc.id)
            }
            crate::services::org_service::OwnerAccess::Forbidden => return Ok(None),
        }
    };
    if !allowed {
        return Err(AppError::OrgRoleInsufficient(
            "you do not have proxy access to this service".into(),
        ));
    }

    if let Some(slug) = expected_slug
        && svc.slug != slug
    {
        return Err(AppError::BadRequest(format!(
            "_nyxid_via UserService '{user_service_id}' has slug '{}', \
             but the route requested '{slug}'",
            svc.slug
        )));
    }
    if let Some(catalog_id) = expected_catalog_service_id {
        let svc_catalog = svc.catalog_service_id.as_deref().unwrap_or("");
        if svc_catalog != catalog_id {
            return Err(AppError::BadRequest(format!(
                "_nyxid_via UserService '{user_service_id}' belongs to catalog \
                 service '{svc_catalog}', but the route requested '{catalog_id}'"
            )));
        }
    }

    Ok(Some(approval_hint_from_user_service(&svc)))
}

async fn legacy_approval_hint(
    db: &mongodb::Database,
    actor_user_id: &str,
    slug: Option<&str>,
    catalog_service_id: Option<&str>,
) -> AppResult<Option<ApprovalResolutionHint>> {
    if let Some(service_id) = catalog_service_id {
        return Ok(Some(ApprovalResolutionHint {
            service_id: service_id.to_string(),
            service_owner_id: actor_user_id.to_string(),
            is_auto_connected: false,
        }));
    }

    if let Some(slug) = slug {
        let service = resolve_service_by_slug(db, slug).await?;
        return Ok(Some(ApprovalResolutionHint {
            service_id: service.id,
            service_owner_id: actor_user_id.to_string(),
            is_auto_connected: false,
        }));
    }

    Ok(None)
}

fn approval_hint_from_user_service(user_service: &UserService) -> ApprovalResolutionHint {
    ApprovalResolutionHint {
        service_id: user_service
            .catalog_service_id
            .clone()
            .unwrap_or_else(|| user_service.id.clone()),
        service_owner_id: user_service.user_id.clone(),
        is_auto_connected: user_service.source.as_deref() == Some(AUTO_PROVISION_SOURCE),
    }
}

/// Look up a `UserService` for the given owner by either slug or catalog
/// service id. Pure data access, no decryption or side effects.
async fn lookup_user_service(
    db: &mongodb::Database,
    owner_id: &str,
    slug: Option<&str>,
    catalog_service_id: Option<&str>,
) -> AppResult<Option<crate::models::user_service::UserService>> {
    if let Some(slug) = slug {
        user_service_service::find_by_slug(db, owner_id, slug).await
    } else if let Some(csid) = catalog_service_id {
        user_service_service::find_by_catalog_service_id(db, owner_id, csid).await
    } else {
        Ok(None)
    }
}

fn is_public_internal_master_credential_service(service: &DownstreamService) -> bool {
    super::platform_key_service::legacy_public_master(service)
}

fn is_auto_provisionable_catalog_service(
    service: &DownstreamService,
    has_any_provider_requirement: bool,
    has_required_provider_requirement: bool,
) -> bool {
    if super::retired_service_service::is_retired(service) {
        return false;
    }
    let is_truly_no_auth = service.is_active
        && service.auth_method == "none"
        && !service.requires_user_credential
        && (service.service_category == "connection" || service.service_category == "internal")
        && service.service_type == "http"
        && !has_required_provider_requirement;

    is_truly_no_auth
        || (!has_any_provider_requirement && is_public_internal_master_credential_service(service))
}

fn auto_provision_auth_snapshot(service: &DownstreamService) -> (&str, &str) {
    if is_public_internal_master_credential_service(service) {
        (service.auth_method.as_str(), service.auth_key_name.as_str())
    } else {
        ("none", "")
    }
}

/// Verify that an auto-provisioned UserService is still eligible.
///
/// Called at proxy time for services with `source == "auto_provision"`.
/// Rechecks the full auto-provision predicate on the catalog entry and, for
/// private services, verifies the user still has a valid consent for one of
/// its `developer_app_ids`.
///
/// Returns `Ok(())` if the service is still eligible or is not auto-provisioned.
/// Returns `Err(NotFound)` if the service should no longer be accessible.
pub(crate) async fn verify_auto_provision_eligibility(
    db: &mongodb::Database,
    user_service: &crate::models::user_service::UserService,
    effective_owner_id: &str,
) -> AppResult<()> {
    eligible_auto_catalog(db, user_service, effective_owner_id)
        .await
        .map(|_| ())
}

async fn eligible_auto_catalog(
    db: &mongodb::Database,
    user_service: &crate::models::user_service::UserService,
    effective_owner_id: &str,
) -> AppResult<Option<DownstreamService>> {
    use crate::models::service_provider_requirement::{
        COLLECTION_NAME as SERVICE_PROVIDER_REQUIREMENTS, ServiceProviderRequirement,
    };

    // Only check auto-provisioned services
    if user_service.source.as_deref() != Some(AUTO_PROVISION_SOURCE) {
        return Ok(None);
    }

    let catalog_id = match user_service.catalog_service_id.as_deref() {
        Some(id) => id,
        None => {
            // Auto-provisioned services must always have a catalog link.
            // A missing one is a data integrity issue -- reject rather than
            // silently allowing a malformed row through.
            return Err(AppError::NotFound(
                "Service is no longer available".to_string(),
            ));
        }
    };

    // Load the catalog entry
    let ds = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "_id": catalog_id })
        .await?;

    let ds = match ds {
        Some(ds) => ds,
        None => {
            return Err(AppError::NotFound(
                "Service is no longer available".to_string(),
            ));
        }
    };

    if ds.platform_key.is_some() && super::platform_key_service::binding(user_service) == "platform"
    {
        super::platform_key_service::require(db, &ds, effective_owner_id).await?;
        return Ok(Some(ds));
    }

    // Deserialize all rows before checking required flags. Missing or malformed
    // policy must fail closed, matching provisioning and reconciliation.
    let requirements: Vec<ServiceProviderRequirement> = db
        .collection::<ServiceProviderRequirement>(SERVICE_PROVIDER_REQUIREMENTS)
        .find(doc! { "service_id": catalog_id })
        .await?
        .try_collect()
        .await?;
    if !is_auto_provisionable_catalog_service(
        &ds,
        !requirements.is_empty(),
        requirements.iter().any(|r| r.required),
    ) {
        return Err(AppError::NotFound(
            "Service is no longer available".to_string(),
        ));
    }

    let (auth_method, auth_key_name) = auto_provision_auth_snapshot(&ds);
    if user_service.auth_method != auth_method || user_service.auth_key_name != auth_key_name {
        return Err(AppError::NotFound(
            "Service is no longer available".to_string(),
        ));
    }

    // Check visibility/consent rules
    if ds.visibility == "private" {
        match ds.developer_app_ids.as_ref() {
            Some(app_ids) if !app_ids.is_empty() => {
                let app_id_refs: Vec<&str> = app_ids.iter().map(|s| s.as_str()).collect();
                let consented = crate::services::unified_key_service::load_valid_app_consents(
                    db,
                    effective_owner_id,
                    &app_id_refs,
                )
                .await?;
                if !app_ids.iter().any(|id| consented.contains(id.as_str())) {
                    return Err(AppError::NotFound(
                        "Service is no longer available".to_string(),
                    ));
                }
            }
            _ => {
                return Err(AppError::NotFound(
                    "Service is no longer available".to_string(),
                ));
            }
        }
    }

    Ok(Some(ds))
}

// Construct each large future outside its caller's poll frame. Catalog and
// credential branches must not reserve one another's temporaries while nested
// assistant authorization is polling a database operation.
fn box_resolution_future<F: std::future::Future>(
    make: impl FnOnce() -> F,
) -> std::pin::Pin<Box<F>> {
    Box::pin(make())
}

/// Keep the common platform route's catalog, endpoint and absence of
/// provider overrides in one fresh read. An explicit requirement still goes
/// through primary_requirement_filter, including its selection semantics.
#[derive(serde::Deserialize)]
struct PlatformRoute {
    catalog: DownstreamService,
    endpoint: UserEndpoint,
}

async fn platform_route(
    db: &mongodb::Database,
    service: &UserService,
    owner: &str,
) -> AppResult<Option<PlatformRoute>> {
    let Some(id) = service.catalog_service_id.as_deref() else {
        return Ok(None);
    };
    if super::platform_key_service::binding(service) != "platform"
        || service.source.as_deref() != Some(AUTO_PROVISION_SOURCE)
    {
        return Ok(None);
    }
    let pipeline = [
        doc! {"$match":{"_id":id,"platform_key":{"$ne":null}}},
        doc! {"$replaceWith":{"catalog":"$$ROOT"}},
        doc! {"$lookup":{"from":crate::models::service_provider_requirement::COLLECTION_NAME,
        "pipeline":[{"$match":{"service_id":id}},{"$limit":1},{"$project":{"_id":1}}],"as":"requirements"}},
        doc! {"$match":{"requirements.0":{"$exists":false}}},
        doc! {"$lookup":{"from":USER_ENDPOINTS,"pipeline":[{"$match":{"_id":&service.endpoint_id}}],"as":"endpoint"}},
        doc! {"$unwind":"$endpoint"},
        doc! {"$match":{"$expr":{"$lt":[{"$bsonSize":"$$ROOT"},16*1024*1024]}}},
    ];
    let route = db
        .collection::<mongodb::bson::Document>(DOWNSTREAM_SERVICES)
        .aggregate(pipeline)
        .with_type::<PlatformRoute>()
        .await?
        .try_next()
        .await?;
    if let Some(row) = &route {
        // Same eligibility as eligible_auto_catalog. The later actor checks
        // and credential materialization still run for this exact revision.
        super::platform_key_service::require(db, &row.catalog, owner).await?;
    }
    Ok(route)
}

async fn finish_resolution(
    db: &mongodb::Database,
    encryption_keys: Option<&EncryptionKeys>,
    effective_owner_id: &str,
    user_service: crate::models::user_service::UserService,
    org_routing: Option<OrgRouting>,
    pool_selection: Option<service_pool_service::PoolSelection>,
    credential_resolution: ProxyCredentialResolution<'_>,
) -> AppResult<UserServiceResolution> {
    // Keep catalog/credential resolution state on the heap; callers combine
    // several of these futures when revalidating delegated execution.
    let resolve_header_values = credential_resolution.resolve_header_values;
    let header_source = user_service.default_request_headers.clone();
    let platform_binding = super::platform_key_service::binding(&user_service) == "platform";
    let header_record = user_service.id.clone();
    let header_owner = user_service.user_id.clone();
    let defer_org = if let Some(chat) = credential_resolution.assistant_chat {
        super::assistant_service_execution::instruction::covered(db, chat, &user_service).await?
    } else {
        false
    };
    // Use the exact catalog revision that passed auto-provision checks.
    // Each revalidation loads it anew, before any credential materialization.
    // Keep eligibility refusals ahead of endpoint errors.
    let (catalog, mut endpoint, no_requirement) = if let Some(route) =
        Box::pin(platform_route(db, &user_service, effective_owner_id)).await?
    {
        (Some(route.catalog), route.endpoint, true)
    } else {
        let catalog = async {
            match eligible_auto_catalog(db, &user_service, effective_owner_id).await? {
                Some(catalog) => Ok(Some(catalog)),
                None => load_linked_catalog(db, &user_service).await,
            }
        };
        let endpoint = async {
            crate::services::service_history::collection::<UserEndpoint>(db, USER_ENDPOINTS)
                .find_one(doc! { "_id": &user_service.endpoint_id })
                .await?
                .ok_or_else(|| {
                    tracing::error!(
                        endpoint_id = %user_service.endpoint_id,
                        "UserService references missing endpoint"
                    );
                    AppError::Internal("Data integrity error: endpoint not found".to_string())
                })
        };
        let (catalog, endpoint) = tokio::join!(Box::pin(catalog), endpoint);
        (catalog?, endpoint?, false)
    };
    let apex_catalog = catalog.as_ref();
    let mut resolution = box_resolution_future(|| async move {
    let materialize_credentials = credential_resolution.materialize_credentials && !defer_org;
    let connection_expiry_notifier = credential_resolution.connection_expiry_notifier;
    let platform_user_rate_limit = credential_resolution.platform_user_rate_limit;

    // Resolve default request headers from the catalog DownstreamService
    // once up-front; all branches below need them. Empty when the
    // UserService is a custom endpoint (no catalog link) or the catalog
    // entry has no defaults set.
    // Decode header values only after every local policy/ACL/credential branch
    // below has admitted this request. Read-only authority mode performs only
    // this bounded local decode and never provider credential effects.
    let catalog_default_headers = CatalogHeaders::default();
    let catalog_proxy_authorization =
        box_resolution_future(|| catalog_proxy_authorization(db, &user_service, Some(&endpoint), apex_catalog)).await?;
    if let Some((catalog_id, url, spec)) = &catalog_proxy_authorization.managed_target {
        super::catalog_endpoint_service::apply_live_target(&user_service, &mut endpoint, catalog_id, url, spec);
    }
    let catalog_billing = catalog_proxy_authorization.billing.clone();
    let catalog_service_slug = catalog_proxy_authorization.catalog_slug.clone();
    let effective_ws_frame_injections = if user_service.ws_frame_injections.is_empty() {
        apex_catalog.map(|catalog| catalog.ws_frame_injections.clone()).unwrap_or_default()
    } else {
        user_service.ws_frame_injections.clone()
    };
    let user_service_default_headers: Vec<DefaultRequestHeader> = Vec::new();

    let catalog_provider = if let Some(provider_id) = apex_catalog.and_then(|c| c.provider_config_id.as_deref()) {
        db.collection::<crate::models::provider_config::ProviderConfig>(crate::models::provider_config::COLLECTION_NAME)
            .find_one(doc!{"_id":provider_id}).await?.map(Box::new)
    } else {
        None
    };
    if let Some(catalog)=apex_catalog
        && let Some(provider)=catalog_provider.as_deref()
        && provider.apex_profile.is_some() {
            if pool_selection.is_some() || credential_resolution.pool { return Err(super::apex_oauth_service::pool_refused()); }
            super::apex_oauth_service::validate_catalog(provider,catalog)?;
            if user_service.node_id.is_some() || user_service.credential_binding.as_deref()==Some("platform") { return Err(super::apex_oauth_service::reconnect()); }
    }
    if uses_catalog_platform_target(&user_service,
        catalog_proxy_authorization.platform_key_configured,
        catalog_proxy_authorization.no_auth_platform_service)
    {
        let catalog_service = apex_catalog.ok_or_else(|| {
            AppError::Internal("Data integrity error: catalog service missing".to_string())
        })?;
        let no_auth = super::platform_key_service::no_auth_platform_service(catalog_service);
        if !no_auth && !super::platform_key_service::has_platform_key(catalog_service) {
            return Err(AppError::NotFound(
                "Service is no longer available".to_string(),
            ));
        }

        if user_service.node_id.is_some() {
            return Err(AppError::ValidationError(
                "Platform keys cannot be routed through a node".to_string(),
            ));
        }
        let (auth_method, auth_key_name) = if no_auth {
            ("none".into(), String::new())
        } else if no_requirement {
                super::platform_key_service::auth_from_requirement(catalog_service,None)?
            } else {
                box_resolution_future(|| super::platform_key_service::effective_auth(db, catalog_service)).await?
        };
        // Catalog material belongs to the exact connection owner. Sharing adds
        // the recipient's audience ceiling; neither principal can lend the
        // other eligibility. Usage/rate limits still belong to the recipient.
        let platform_actor = credential_resolution
            .shared_access
            .map_or(effective_owner_id, |a| a.actor());
        let credential_actor = effective_owner_id;
        let actor = EffectiveActor::from_user_id(credential_actor);
        if credential_resolution.shared_access.is_some() && platform_actor != credential_actor {
            if no_auth {
                box_resolution_future(|| super::platform_key_service::require(db, catalog_service, platform_actor)).await?;
            } else {
                let recipient = EffectiveActor::from_user_id(platform_actor);
                box_resolution_future(|| authorize_master_credential(db, catalog_service,
                    &recipient)).await?;
            }
        }
        let authorized = if no_auth {
            box_resolution_future(|| {
                super::platform_key_service::require(db, catalog_service, credential_actor)
            })
            .await?;
            None
        } else {
            Some(box_resolution_future(|| authorize_master_credential(db, catalog_service, &actor)).await?)
        };
        let credential = if let Some(authorized) = authorized.filter(|_| materialize_credentials) {
            use crate::mw::request_trace::{Phase, PhaseTimer};
            let _timer = PhaseTimer::start(Phase::CredentialLoad);
            crate::mw::rate_limit::enforce_platform_user_limit(
                db,
                platform_user_rate_limit,
                &catalog_service.id,
                platform_actor,
            )
            .await?;
            decrypt_master_credential_string(encryption_keys.ok_or_else(||AppError::Internal("Credential materialization requires encryption keys".into()))?, &authorized).await?
        } else {
            Zeroizing::default()
        };
        let now = chrono::Utc::now();
        let mut minimal_service = build_minimal_downstream_service(
            &user_service,
            &endpoint,
            now,
            None,
            catalog_billing.clone(),
        );
        apply_catalog_proxy_authorization(&mut minimal_service, &catalog_proxy_authorization);
        minimal_service.base_url = catalog_service.base_url.clone();
        minimal_service.auth_method = auth_method.clone();
        minimal_service.auth_key_name = auth_key_name.clone();
        minimal_service.token_exchange_config = catalog_service.token_exchange_config.clone();
        minimal_service.inference = catalog_service.inference.clone();

        let uses_master_credential = !no_auth;
        let master_credential_revision = if !uses_master_credential { None } else {
            use sha2::{Digest, Sha256};
            let mut hasher = Sha256::new();
            hasher.update(&catalog_service.credential_encrypted);
            Some(format!("master:{}", hex::encode(hasher.finalize())))
        };
        return Ok(UserServiceResolution {
            target: ProxyTarget {
            platform_binding,
            apex_binding: None,
            catalog_is_public: catalog_proxy_authorization.catalog_is_public,
            catalog_slug: catalog_service_slug.clone(),
            execution_request: None,
            execution_permission: None,
            credential_deferred: !materialize_credentials,
                base_url: catalog_service.base_url.clone(),
                workspace_destinations_pending: catalog_proxy_authorization
                    .workspace_destinations_pending,
                target_id: None,
                auth_method,
                auth_key_name,
                credential,
                service: minimal_service,
                catalog_default_headers: catalog_default_headers.clone(),
                user_service_default_headers: user_service_default_headers.clone(),
                ws_frame_injections: effective_ws_frame_injections.clone(),
                connection_id: None,
            },
            catalog_service_slug: catalog_service_slug.clone(),
            node_id: None,
            user_service_id: user_service.id.clone(),
            has_server_credential: uses_master_credential,
            api_key_id: None,
            credential_epoch: 1,
            master_credential_revision,
            master_credential: uses_master_credential,
            credential_source: None,
            org_routing,
            pool_selection,
            is_auto_connected: user_service.source.as_deref() == Some(AUTO_PROVISION_SOURCE),
        });
    }

    // Handle no-auth services (may have no api_key_id)
    if user_service.auth_method == "none" {
        let now = chrono::Utc::now();
        let token_exchange_config =
            load_token_exchange_config_for_user_service(db, &user_service).await?;
        let mut minimal_service = build_minimal_downstream_service(
            &user_service,
            &endpoint,
            now,
            token_exchange_config,
            catalog_billing.clone(),
        );
        apply_catalog_proxy_authorization(&mut minimal_service, &catalog_proxy_authorization);

        return Ok(UserServiceResolution {
            target: ProxyTarget {
            platform_binding,
            apex_binding: None,
            catalog_is_public: catalog_proxy_authorization.catalog_is_public,
            catalog_slug: catalog_service_slug.clone(),
            execution_request: None,
            execution_permission: None,
            credential_deferred: !materialize_credentials,
                workspace_destinations_pending: catalog_proxy_authorization
                    .workspace_destinations_pending,
                target_id: None,
                base_url: endpoint.url.clone(),
                auth_method: user_service.auth_method.clone(),
                auth_key_name: user_service.auth_key_name.clone(),
                credential: Default::default(),
                service: minimal_service,
                catalog_default_headers: catalog_default_headers.clone(),
                user_service_default_headers: user_service_default_headers.clone(),
                ws_frame_injections: effective_ws_frame_injections.clone(),
                // No-auth services have no api_key and therefore no
                // multi-connection scope; the connection_id concept
                // doesn't apply.
                connection_id: None,
            },
            catalog_service_slug: catalog_service_slug.clone(),
            node_id: user_service.node_id.clone(),
            user_service_id: user_service.id.clone(),
            has_server_credential: true,
            api_key_id: None,
            credential_epoch: 1,
            master_credential_revision: None,
            master_credential: false,
            credential_source: None,
            org_routing,
            pool_selection,
            is_auto_connected: user_service.source.as_deref() == Some(AUTO_PROVISION_SOURCE),
        });
    }

    // Load the api key (required for auth services)
    let ak_id = user_service.api_key_id.as_deref().ok_or_else(|| {
        tracing::error!(
            user_service_id = %user_service.id,
            "Non-none auth service missing api_key_id"
        );
        AppError::Internal("Data integrity error: api_key_id missing".to_string())
    })?;

    let api_key = crate::services::service_history::collection::<UserApiKey>(db, USER_API_KEYS)
        .find_one(doc! { "_id": ak_id })
        .await?
        .ok_or_else(|| {
            tracing::error!(
                api_key_id = %ak_id,
                "UserService references missing API key"
            );
            AppError::Internal("Data integrity error: API key not found".to_string())
        })?;

    if pool_selection.is_some() || credential_resolution.pool {
        box_resolution_future(|| super::apex_oauth_service::refuse_pool_service_with_rows(db, &user_service, apex_catalog, Some(&api_key))).await?;
    }
    // Reuse the live catalog provider only for a key linked to that same row.
    let linked_provider = catalog_provider.as_deref().filter(|provider|
        api_key.provider_config_id.as_deref() == Some(provider.id.as_str())
    );
    let apex_binding = if let (Some(catalog), Some(provider)) = (apex_catalog, linked_provider) {
        box_resolution_future(|| super::apex_oauth_service::resource_binding_for_provider(
            db, if materialize_credentials { encryption_keys } else { None },
            &api_key, &user_service, catalog, &endpoint.url, provider,
        )).await?
    } else if let Some(catalog)=apex_catalog {
        box_resolution_future(|| super::apex_oauth_service::resource_binding(db, if materialize_credentials {encryption_keys} else {None}, &api_key,&user_service,catalog,&endpoint.url)).await?
    } else {
        if api_key.oauth_app_observation.as_ref().and_then(|o|o.issuing_app.as_ref()).is_some() {return Err(super::apex_oauth_service::reconnect());}
        if let Some(provider_id)=&api_key.provider_config_id
            && super::apex_oauth_service::provider_is_managed(db,provider_id).await? {return Err(super::apex_oauth_service::reconnect());}
        None
    };
    if let Some(provider) = linked_provider {
        if provider.slug == super::ifttt_oauth_service::PROVIDER_SLUG {
            super::ifttt_oauth_service::validate_ifttt_route(
                &user_service.auth_method, &endpoint.url, user_service.node_id.as_deref(),
            )?;
        }
    } else {
        box_resolution_future(|| super::ifttt_oauth_service::validate_credential_route(
            db, api_key.provider_config_id.as_deref(), &user_service.auth_method,
            &endpoint.url, user_service.node_id.as_deref(),
        )).await?;
    }
    let api_key = if materialize_credentials {
        let keys = encryption_keys.ok_or_else(||AppError::Internal("Credential materialization requires encryption keys".into()))?;
        box_resolution_future(|| maybe_refresh_provider_backed_api_key(
            db,
            keys,
            effective_owner_id,
            api_key,
            connection_expiry_notifier,
        ))
        .await?
    } else {
        api_key
    };

    // Node-routed services: resolve what we can but don't block on API key status
    // since the node agent handles credential injection locally.
    if user_service.node_id.is_some() {
        let credential = if materialize_credentials {
            match resolve_user_api_key_credential(&api_key, encryption_keys.ok_or_else(||AppError::Internal("Credential materialization requires encryption keys".into()))?).await {
                Ok(cred) => cred,
                Err(e) => {
                    tracing::debug!(
                        api_key_id = %api_key.id,
                        error = %e,
                        "Could not resolve server credential for node-routed service (non-fatal)"
                    );
                    None
                }
            }
        } else {
            credential_is_materializable(db, &api_key)
                .await?
                .then(Zeroizing::default)
        };
        let has_server_credential = credential.is_some();

        let now = chrono::Utc::now();
        let token_exchange_config =
            load_token_exchange_config_for_user_service(db, &user_service).await?;
        let mut minimal_service = build_minimal_downstream_service(
            &user_service,
            &endpoint,
            now,
            token_exchange_config,
            catalog_billing.clone(),
        );
        apply_catalog_proxy_authorization(&mut minimal_service, &catalog_proxy_authorization);

        return Ok(UserServiceResolution {
            target: ProxyTarget {
            platform_binding,
            apex_binding: None,
            catalog_is_public: catalog_proxy_authorization.catalog_is_public,
            catalog_slug: catalog_service_slug.clone(),
            execution_request: None,
            execution_permission: None,
            credential_deferred: !materialize_credentials,
                workspace_destinations_pending: catalog_proxy_authorization
                    .workspace_destinations_pending,
                target_id: None,
                base_url: endpoint.url.clone(),
                auth_method: user_service.auth_method.clone(),
                auth_key_name: user_service.auth_key_name.clone(),
                credential: credential.unwrap_or_default(),
                service: minimal_service,
                catalog_default_headers: catalog_default_headers.clone(),
                user_service_default_headers: user_service_default_headers.clone(),
                ws_frame_injections: effective_ws_frame_injections.clone(),
                connection_id: api_key.connection_id.clone(),
            },
            catalog_service_slug: catalog_service_slug.clone(),
            node_id: user_service.node_id.clone(),
            user_service_id: user_service.id.clone(),
            has_server_credential,
            api_key_id: Some(api_key.id.clone()),
            credential_epoch: api_key.credential_epoch,
            master_credential_revision: None,
            master_credential: false,
            credential_source: api_key.credential_source.clone(),
            org_routing,
            pool_selection,
            is_auto_connected: user_service.source.as_deref() == Some(AUTO_PROVISION_SOURCE),
        });
    }

    if api_key.status != "active" {
        return Err(AppError::CredentialUnavailable(format!(
            "API key is {}",
            api_key.status
        )));
    }

    let credential = if materialize_credentials {
        let credential = resolve_user_api_key_credential_admitted(&api_key, encryption_keys.ok_or_else(||AppError::Internal("Credential materialization requires encryption keys".into()))?, apex_binding.is_some()).await?;
        let credential =
            credential.ok_or_else(|| missing_user_api_key_credential_error(&api_key))?;

        // Fire-and-forget: update last_used_at only for execution materialization.
        let db_clone = db.clone();
        let key_id = api_key.id.clone();
        crate::services::shutdown::process().spawn(async move {
            user_api_key_service::touch_last_used(&db_clone, &key_id).await;
        });
        credential
    } else if credential_is_materializable(db, &api_key).await? {
        Zeroizing::default()
    } else {
        return Err(missing_user_api_key_credential_error(&api_key));
    };

    let now = chrono::Utc::now();
    let token_exchange_config =
        load_token_exchange_config_for_user_service(db, &user_service).await?;
    let mut minimal_service = build_minimal_downstream_service(
        &user_service,
        &endpoint,
        now,
        token_exchange_config,
        catalog_billing,
    );
    apply_catalog_proxy_authorization(&mut minimal_service, &catalog_proxy_authorization);

    Ok(UserServiceResolution {
        target: ProxyTarget {
            platform_binding,
            apex_binding,
            catalog_is_public: catalog_proxy_authorization.catalog_is_public,
            catalog_slug: catalog_service_slug.clone(),
            execution_request: None,
            execution_permission: None,
            credential_deferred: !materialize_credentials,
            workspace_destinations_pending: catalog_proxy_authorization
                .workspace_destinations_pending,
            target_id: None,
            base_url: endpoint.url.clone(),
            auth_method: user_service.auth_method.clone(),
            auth_key_name: user_service.auth_key_name.clone(),
            credential,
            service: minimal_service,
            catalog_default_headers,
            user_service_default_headers,
            ws_frame_injections: effective_ws_frame_injections,
            connection_id: api_key.connection_id.clone(),
        },
        catalog_service_slug,
        node_id: user_service.node_id.clone(),
        user_service_id: user_service.id.clone(),
        has_server_credential: true,
        api_key_id: Some(api_key.id.clone()),
        credential_epoch: api_key.credential_epoch,
        master_credential_revision: None,
        master_credential: false,
        credential_source: api_key.credential_source.clone(),
        org_routing,
        pool_selection,
        is_auto_connected: user_service.source.as_deref() == Some(AUTO_PROVISION_SOURCE),
    })

    }).await?;
    // Use the already resolved catalog snapshot. A private endpoint override
    // may keep its own audience, but cannot opt itself into caller identifiers.
    let recipient = catalog
        .as_ref()
        .filter(|service| same_header_destination(&service.base_url, &resolution.target.base_url));
    resolution.target.service.identity_include_principal =
        recipient.is_some_and(|service| service.identity_include_principal);
    resolution.target.service.identity_include_client =
        recipient.is_some_and(|service| service.identity_include_client);
    super::credential_verification::require_resolution(&resolution)?;
    if !resolve_header_values {
        return Ok(resolution);
    }
    if let Some(service) = &catalog {
        resolution.target.catalog_default_headers =
            CatalogHeaders::load(encryption_keys, service).await?;
    }
    resolution.target.user_service_default_headers = super::default_header_service::decode(
        encryption_keys,
        crate::models::user_service::COLLECTION_NAME,
        &header_record,
        &header_owner,
        header_source.as_deref(),
    )
    .await?;
    Ok(resolution)
}

#[derive(Clone, Default)]
struct CatalogProxyAuthorization {
    identity_token_issuer: Option<String>,
    approved_private_base_url: Option<String>,
    managed_target: Option<(String, String, Option<String>)>,
    catalog_id: Option<String>,
    catalog_slug: Option<String>,
    catalog_is_public: bool,
    billing: Option<crate::models::service_billing::ServiceBilling>,
    auth_scheme: Option<String>,
    platform_key: Option<crate::models::downstream_service::PlatformKeyConfig>,
    platform_key_configured: bool,
    no_auth_platform_service: bool,
    offering_kind: crate::models::downstream_service::OfferingKind,
    concurrency_policy: Option<crate::models::service_concurrency::ServiceConcurrencyPolicy>,
    inference: Option<crate::models::downstream_service::ServiceInference>,
    workspace_destinations_pending: bool,
    destination_targets: std::collections::BTreeMap<String, String>,
    policy: Option<ProxyOperationPolicy>,
    service_category: Option<String>,
    requires_user_credential: Option<bool>,
}

fn uses_catalog_platform_target(
    connection: &UserService,
    platform_key_configured: bool,
    no_auth_platform_service: bool,
) -> bool {
    (super::platform_key_service::binding(connection) == "platform"
        && (connection.auth_method != "none"
            || connection.credential_binding.as_deref() == Some("platform")
            || platform_key_configured))
        || (no_auth_platform_service && platform_key_configured)
}

#[cfg(test)]
async fn load_catalog_proxy_authorization_for_user_service(
    db: &mongodb::Database,
    user_service: &crate::models::user_service::UserService,
    endpoint: Option<&UserEndpoint>,
) -> AppResult<CatalogProxyAuthorization> {
    let service = load_linked_catalog(db, user_service).await?;
    catalog_proxy_authorization(db, user_service, endpoint, service.as_ref()).await
}

async fn catalog_proxy_authorization(
    db: &mongodb::Database,
    user_service: &UserService,
    endpoint: Option<&UserEndpoint>,
    service: Option<&DownstreamService>,
) -> AppResult<CatalogProxyAuthorization> {
    let Some(service) = service else {
        return Ok(CatalogProxyAuthorization::default());
    };
    super::catalog_service::require_connection_access(db, &user_service.user_id, service).await?;
    super::destination_routing::validate_credential_source(service)?;
    super::platform_key_service::require_ordinary_use(service)?;
    super::retired_service_service::require_available(service)?;
    // Matching snapshots add no reads. Platform-key resolution already takes
    // the live catalog target and performs its own provider checks below;
    // never duplicate those checks for that branch, even on a mismatch.
    let platform_target = uses_catalog_platform_target(
        user_service,
        service.platform_key.is_some(),
        super::platform_key_service::no_auth_platform_service(service),
    );
    let managed_target = if endpoint.is_some_and(|endpoint| {
        endpoint.url != service.base_url || endpoint.openapi_spec_url != service.openapi_spec_url
    }) && !platform_target
        && super::catalog_endpoint_service::owned(user_service)
        && super::catalog_endpoint_service::catalog_owns_url(db, service).await?
    {
        Some((
            service.id.clone(),
            service.base_url.clone(),
            service.openapi_spec_url.clone(),
        ))
    } else {
        None
    };
    let approved_private_base_url = if service.owner_user_id.is_none()
        && service.approved_private_base_url.as_ref() == Some(&service.base_url)
        && (platform_target
            || endpoint.is_some_and(|endpoint| {
                super::catalog_endpoint_service::linked(user_service, endpoint, service)
            }))
        && super::catalog_endpoint_service::catalog_owns_url(db, service).await?
    {
        service.approved_private_base_url.clone()
    } else {
        None
    };
    Ok(CatalogProxyAuthorization {
        identity_token_issuer: service.identity_token_issuer.clone(),
        approved_private_base_url,
        managed_target,
        catalog_id: Some(service.id.clone()),
        catalog_slug: Some(service.slug.clone()),
        catalog_is_public: super::catalog_service::is_public_unowned_discovery_entry(service),
        billing: service.billing.clone(),
        auth_scheme: service.auth_scheme.clone(),
        platform_key: service.platform_key.clone(),
        platform_key_configured: service.platform_key.is_some(),
        no_auth_platform_service: super::platform_key_service::no_auth_platform_service(service),
        offering_kind: service.offering_kind,
        concurrency_policy: service.concurrency_policy.clone(),
        inference: service.inference.clone(),
        workspace_destinations_pending: super::destination_routing::workspace_destinations_pending(
            service,
        ),
        destination_targets: service.destination_targets.clone(),
        policy: service.proxy_operation_policy.clone(),
        service_category: Some(service.service_category.clone()),
        requires_user_credential: Some(service.requires_user_credential),
    })
}

fn apply_catalog_proxy_authorization(
    service: &mut DownstreamService,
    authorization: &CatalogProxyAuthorization,
) {
    if let Some(id) = &authorization.catalog_id {
        service.id = id.clone();
    }
    service
        .approved_private_base_url
        .clone_from(&authorization.approved_private_base_url);
    service
        .identity_token_issuer
        .clone_from(&authorization.identity_token_issuer);
    service.offering_kind = authorization.offering_kind;
    service.auth_scheme = authorization.auth_scheme.clone();
    service.platform_key = authorization.platform_key.clone();
    service.concurrency_policy = authorization.concurrency_policy.clone();
    service.inference = authorization.inference.clone();
    service.proxy_operation_policy = authorization.policy.clone();
    service.destination_targets = authorization.destination_targets.clone();
    if let Some(service_category) = authorization.service_category.as_ref() {
        service.service_category = service_category.clone();
    }
    if let Some(requires_user_credential) = authorization.requires_user_credential {
        service.requires_user_credential = requires_user_credential;
    }
}

async fn load_linked_catalog(
    db: &mongodb::Database,
    user_service: &crate::models::user_service::UserService,
) -> AppResult<Option<DownstreamService>> {
    let Some(catalog_id) = user_service.catalog_service_id.as_deref() else {
        return Ok(None);
    };
    let service = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! {"_id":catalog_id})
        .await?
        .ok_or_else(|| AppError::Conflict("Catalog service is unavailable".into()))?;
    Ok(Some(service))
}

/// Resolve a per-agent credential override for the given API key + service.
///
/// If an `AgentServiceBinding` exists that maps this agent (API key) to a
/// different `UserApiKey` for the given service, loads and decrypts that
/// credential. Returns `None` if no override exists.
pub async fn resolve_agent_credential_override(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    api_key_id: &str,
    user_service_id: &str,
    target: &ProxyTarget,
    connection_expiry_notifier: Option<&ConnectionExpiryNotifier>,
) -> AppResult<Option<Zeroizing<String>>> {
    Ok(resolve_agent_credential_override_identity(
        db,
        encryption_keys,
        user_id,
        api_key_id,
        user_service_id,
        target,
        connection_expiry_notifier,
    )
    .await?
    .map(|resolved| resolved.credential))
}

pub struct AgentCredentialOverride {
    pub credential: Zeroizing<String>,
    pub api_key_id: String,
    pub credential_epoch: i64,
}

pub struct AgentCredentialOverrideIdentity {
    pub api_key_id: String,
    pub credential_epoch: i64,
}

/// Resolve only the producer-owned identity of an agent credential override.
/// This path performs no refresh, decryption, last-used touch, or outbound I/O.
pub async fn read_agent_credential_override_identity(
    db: &mongodb::Database,
    user_id: &str,
    api_key_id: &str,
    user_service_id: &str,
    target: &ProxyTarget,
) -> AppResult<Option<AgentCredentialOverrideIdentity>> {
    let Some(override_key_id) = agent_binding_service::resolve_credential_override(
        db,
        api_key_id,
        user_service_id,
        user_id,
    )
    .await?
    else {
        return Ok(None);
    };
    let api_key = crate::services::service_history::collection::<UserApiKey>(db, USER_API_KEYS)
        .find_one(doc! { "_id": &override_key_id, "user_id": user_id })
        .await?
        .ok_or_else(|| AppError::Internal("Bound credential not found".to_string()))?;
    super::ifttt_oauth_service::validate_credential_route(
        db,
        api_key.provider_config_id.as_deref(),
        &target.auth_method,
        &target.base_url,
        None,
    )
    .await?;
    if api_key.status != "active" || !credential_is_materializable(db, &api_key).await? {
        return Err(AppError::CredentialUnavailable(
            "Bound credential is not executable".to_string(),
        ));
    }
    Ok(Some(AgentCredentialOverrideIdentity {
        api_key_id: api_key.id,
        credential_epoch: api_key.credential_epoch,
    }))
}

pub async fn resolve_agent_credential_override_identity(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    api_key_id: &str,
    user_service_id: &str,
    target: &ProxyTarget,
    connection_expiry_notifier: Option<&ConnectionExpiryNotifier>,
) -> AppResult<Option<AgentCredentialOverride>> {
    let override_key_id = agent_binding_service::resolve_credential_override(
        db,
        api_key_id,
        user_service_id,
        user_id,
    )
    .await?;

    let Some(override_key_id) = override_key_id else {
        return Ok(None);
    };

    let api_key = crate::services::service_history::collection::<UserApiKey>(db, USER_API_KEYS)
        .find_one(doc! { "_id": &override_key_id, "user_id": user_id })
        .await?
        .ok_or_else(|| {
            tracing::error!(
                override_key_id = %override_key_id,
                "Agent binding references missing UserApiKey"
            );
            AppError::Internal("Bound credential not found".to_string())
        })?;

    super::ifttt_oauth_service::validate_credential_route(
        db,
        api_key.provider_config_id.as_deref(),
        &target.auth_method,
        &target.base_url,
        None,
    )
    .await?;
    if target.apex_binding.is_some()
        || api_key
            .oauth_app_observation
            .as_ref()
            .and_then(|o| o.issuing_app.as_ref())
            .is_some()
    {
        return Err(super::apex_oauth_service::reconnect());
    }
    let api_key = maybe_refresh_provider_backed_api_key(
        db,
        encryption_keys,
        user_id,
        api_key,
        connection_expiry_notifier,
    )
    .await?;

    if api_key.status != "active" {
        return Err(AppError::CredentialUnavailable(format!(
            "Override credential is {}",
            api_key.status
        )));
    }

    let credential = resolve_user_api_key_credential(&api_key, encryption_keys).await?;

    // Fire-and-forget: update last_used_at on the override key
    if credential.is_some() {
        let db_clone = db.clone();
        let key_id = api_key.id.clone();
        crate::services::shutdown::process().spawn(async move {
            user_api_key_service::touch_last_used(&db_clone, &key_id).await;
        });
    }

    Ok(credential.map(|credential| AgentCredentialOverride {
        credential,
        api_key_id: api_key.id,
        credential_epoch: api_key.credential_epoch,
    }))
}

async fn maybe_refresh_provider_backed_api_key(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    user_id: &str,
    api_key: UserApiKey,
    connection_expiry_notifier: Option<&ConnectionExpiryNotifier>,
) -> AppResult<UserApiKey> {
    // GCP service account: mint a fresh Google access token from the
    // stored SA key when the cached token is missing or within the
    // 5-minute buffer. Unlike user OAuth, this never hits `invalid_rapt`
    // — service-account tokens carry no session/reauth policy and renew
    // indefinitely with no human in the loop, so this is the durable
    // alternative to the (impossible) unattended user-OAuth refresh for
    // BigQuery / Cloud Billing.
    if api_key.credential_type == "gcp_service_account" {
        if api_key.status != "active" {
            // A terminally-failed key short-circuits: the status check
            // downstream surfaces it without a wasted mint attempt.
            return Ok(api_key);
        }
        let needs_mint = api_key.access_token_encrypted.is_none()
            || api_key
                .expires_at
                .is_some_and(|exp| exp <= chrono::Utc::now() + chrono::Duration::minutes(5));
        if !needs_mint {
            return Ok(api_key);
        }
        return match gcp_sa_service::mint_and_store(db, encryption_keys, &api_key).await {
            Ok(refreshed) => Ok(refreshed),
            // Transient mint failures (5xx / 429 / network) leave the row
            // active so the proxy can fall back on any still-valid cached
            // token and a later request retries; terminal failures are
            // already persisted as `status: "failed"` by `mint_and_store`.
            Err(AppError::Internal(_)) => Ok(api_key),
            Err(error) => Err(error),
        };
    }

    let oauth_provider = if api_key.credential_type == "oauth2"
        && let Some(id) = &api_key.provider_config_id
    {
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .find_one(doc! {"_id":id})
            .await?
    } else {
        None
    };
    if let Some(provider) = &oauth_provider
        && let Some(profile) = &provider.apex_profile
    {
        super::apex_oauth_service::validate_token(db, Some(encryption_keys), provider, &api_key)
            .await?;
        if !profile.refresh_supported || api_key.refresh_token_encrypted.is_none() {
            return Ok(api_key);
        }
        let needs_refresh = api_key.access_token_encrypted.is_none()
            || api_key
                .expires_at
                .is_none_or(|exp| exp <= chrono::Utc::now() + chrono::Duration::minutes(5));
        if needs_refresh {
            return user_token_service::refresh_user_api_key_in_place(
                db,
                encryption_keys,
                &api_key,
                connection_expiry_notifier,
            )
            .await;
        }
        return Ok(api_key);
    }
    // Existing device grants may lack expires_at when the issuer only
    // returned exp inside the access token. Keep the stored revision intact.
    let expires_at = if api_key.expires_at.is_none()
        && api_key.connection_id.is_some()
        && api_key.refresh_token_encrypted.is_some()
        && oauth_provider
            .as_ref()
            .is_some_and(|p| p.slug == "openai-codex")
    {
        resolve_user_api_key_credential(&api_key, encryption_keys)
            .await?
            .and_then(|token| super::chatgpt_translator::access_expiry(&token))
    } else {
        api_key.expires_at
    };
    let needs_refresh = api_key.credential_type == "oauth2"
        && (api_key.access_token_encrypted.is_none()
            || expires_at
                .is_some_and(|exp| exp <= chrono::Utc::now() + chrono::Duration::minutes(5)));

    if !needs_refresh {
        return Ok(api_key);
    }

    let provider_config_id = match api_key.provider_config_id.as_deref() {
        Some(provider_config_id) => provider_config_id,
        None => return Ok(api_key),
    };

    // Multi-connection keys carry their own tokens directly on the
    // UserApiKey row (no `user_provider_tokens` shadow). Refresh in
    // place so a per-key revocation / expiry never disturbs sibling
    // connections under the same `(user, provider)` pair.
    //
    // A per-key Mongo lease serializes refreshes across replicas. A contender
    // waits for the credential revision or lease outcome and returns the
    // winner's row. If the wait bound expires while the lease remains held,
    // the conflict propagates instead of falling back to this stale row.
    if api_key.connection_id.is_some() {
        return match user_token_service::refresh_user_api_key_in_place(
            db,
            encryption_keys,
            &api_key,
            connection_expiry_notifier,
        )
        .await
        {
            Ok(refreshed) => Ok(refreshed),
            // Refresh attempt failed. Mirror the legacy branch's
            // "fall back on the existing key" semantics so the proxy
            // can still attempt the request with the (about-to-expire)
            // access token; the downstream provider will surface the
            // real auth error to the client. Note: for the
            // provider-side rejection path the helper has already
            // persisted `status: "failed"` on the row, so subsequent
            // proxy hits will see the terminal state and stop
            // retrying. Infrastructure-level errors (missing
            // provider config, DB, encryption) are caught here too —
            // a TODO for a future refactor would split these into a
            // distinct error variant so infra failures bubble up
            // instead of silently falling back.
            Err(AppError::Internal(_)) => Ok(api_key),
            Err(error) => Err(error),
        };
    }

    // Legacy single-tenant path: refresh runs against
    // `user_provider_tokens`, then `sync_provider_token_to_api_keys`
    // fans the new token out to all legacy keys for `(user, provider)`.
    match user_token_service::get_active_token(
        db,
        encryption_keys,
        user_id,
        provider_config_id,
        connection_expiry_notifier,
    )
    .await
    {
        Ok(_) => {
            user_api_key_service::sync_refreshed_provider_token_to_api_keys(
                db,
                encryption_keys,
                user_id,
                provider_config_id,
            )
            .await?;

            crate::services::service_history::collection::<UserApiKey>(db, USER_API_KEYS)
                .find_one(doc! { "_id": &api_key.id })
                .await?
                .ok_or_else(|| {
                    AppError::Internal("API key disappeared after provider sync".to_string())
                })
        }
        Err(AppError::NotFound(_)) => Ok(api_key),
        Err(error) => Err(error),
    }
}

async fn resolve_user_api_key_credential(
    api_key: &UserApiKey,
    encryption_keys: &EncryptionKeys,
) -> AppResult<Option<Zeroizing<String>>> {
    resolve_user_api_key_credential_admitted(api_key, encryption_keys, false).await
}

async fn resolve_user_api_key_credential_admitted(
    api_key: &UserApiKey,
    encryption_keys: &EncryptionKeys,
    apex_admitted: bool,
) -> AppResult<Option<Zeroizing<String>>> {
    let encrypted = match api_key.credential_type.as_str() {
        // Both inject a minted/refreshed access token (kept in
        // `access_token_encrypted`), not the durable seed credential.
        "oauth2" | "gcp_service_account" => api_key.access_token_encrypted.as_ref(),
        "node_managed" | "ssh_certificate" => None,
        _ => api_key.credential_encrypted.as_ref(),
    };

    let Some(encrypted) = encrypted else {
        return Ok(None);
    };

    let field = if matches!(
        api_key.credential_type.as_str(),
        "oauth2" | "gcp_service_account"
    ) {
        "access_token_encrypted"
    } else {
        "credential_encrypted"
    };
    let credential = (if apex_admitted {
        super::credential_record_service::CredentialRecord::key_with_apex_admission(api_key)
    } else {
        super::credential_record_service::CredentialRecord::key(api_key)
    })
    .text(encryption_keys, field, encrypted)
    .await?;

    if credential.is_empty() {
        Ok(None)
    } else {
        Ok(Some(credential))
    }
}

fn encrypted_material_present(material: Option<&Vec<u8>>) -> bool {
    material.is_some_and(|bytes| !bytes.is_empty())
}

/// Read-only mirror of credential materialization eligibility. It checks only
/// durable encrypted seeds and cached material; it never decrypts, refreshes,
/// mints, touches usage timestamps, or performs provider I/O.
pub(crate) async fn credential_is_materializable(
    db: &mongodb::Database,
    api_key: &UserApiKey,
) -> AppResult<bool> {
    let access_present = encrypted_material_present(api_key.access_token_encrypted.as_ref());
    match api_key.credential_type.as_str() {
        "oauth2" => {
            if access_present {
                return Ok(true);
            }
            if api_key.status != "active" {
                return Ok(false);
            }
            if encrypted_material_present(api_key.refresh_token_encrypted.as_ref()) {
                return Ok(true);
            }
            if api_key.connection_id.is_some() {
                return Ok(false);
            }
            let Some(provider_config_id) = api_key.provider_config_id.as_deref() else {
                return Ok(false);
            };
            let provider_token = db
                .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
                .find_one(doc! {
                    "user_id": &api_key.user_id,
                    "provider_config_id": provider_config_id,
                    "status": { "$in": ["active", "expired"] },
                })
                .await?;
            Ok(provider_token.is_some_and(|token| {
                encrypted_material_present(token.access_token_encrypted.as_ref())
                    || encrypted_material_present(token.refresh_token_encrypted.as_ref())
            }))
        }
        "gcp_service_account" => Ok(access_present
            || (api_key.status == "active"
                && encrypted_material_present(api_key.credential_encrypted.as_ref()))),
        "node_managed" | "ssh_certificate" => Ok(false),
        _ => Ok(encrypted_material_present(
            api_key.credential_encrypted.as_ref(),
        )),
    }
}

fn missing_user_api_key_credential_error(api_key: &UserApiKey) -> AppError {
    match api_key.credential_type.as_str() {
        "oauth2" if api_key.provider_config_id.is_some() => AppError::CredentialUnavailable(
            "OAuth connection is not complete. Connect your account first.".to_string(),
        ),
        "oauth2" => {
            AppError::CredentialUnavailable("OAuth token has no credential stored".to_string())
        }
        _ => AppError::CredentialUnavailable(
            "No credential stored. Add a credential or route through a node.".to_string(),
        ),
    }
}

/// Load the catalog `token_exchange_config` for a user service, if one is
/// required. Returns `Ok(None)` for auth methods that don't use a token
/// exchange config. Fails loudly if the user service is configured for
/// `token_exchange` but the catalog link is missing or the catalog row
/// lacks the config.
///
/// Extracted as its own function so the DB fetch has a single home and
/// the pure struct-assembly logic in `build_minimal_downstream_service`
/// stays unit-testable.
async fn load_token_exchange_config_for_user_service(
    db: &mongodb::Database,
    user_service: &crate::models::user_service::UserService,
) -> AppResult<Option<crate::models::downstream_service::TokenExchangeConfig>> {
    if user_service.auth_method != "token_exchange" {
        return Ok(None);
    }
    let catalog_id = user_service.catalog_service_id.as_deref().ok_or_else(|| {
        AppError::BadRequest(
            "token_exchange services must be linked to a catalog entry".to_string(),
        )
    })?;
    let svc = db
        .collection::<DownstreamService>(crate::models::downstream_service::COLLECTION_NAME)
        .find_one(doc! { "_id": catalog_id })
        .await?
        .ok_or_else(|| {
            tracing::error!(
                user_service_id = %user_service.id,
                catalog_service_id = %catalog_id,
                "UserService references missing catalog DownstreamService"
            );
            AppError::Internal(
                "Data integrity error: catalog service not found for token_exchange".to_string(),
            )
        })?;
    // A catalog entry with auth_method=token_exchange MUST have a config.
    // If it doesn't, surface the integrity error here rather than 500ing
    // in the proxy's forward_request.
    if svc.token_exchange_config.is_none() {
        return Err(AppError::Internal(format!(
            "Catalog service '{}' is missing token_exchange_config",
            svc.slug
        )));
    }
    Ok(svc.token_exchange_config)
}

/// Build a minimal DownstreamService struct for backward compatibility
/// with existing proxy pipeline code that expects a `ProxyTarget.service`.
///
/// Pure function - the caller is responsible for fetching any catalog
/// `token_exchange_config` via `load_token_exchange_config_for_user_service`
/// and passing it in. This keeps the function unit-testable without a
/// live MongoDB connection.
fn build_minimal_downstream_service(
    user_service: &crate::models::user_service::UserService,
    endpoint: &UserEndpoint,
    now: chrono::DateTime<chrono::Utc>,
    token_exchange_config: Option<crate::models::downstream_service::TokenExchangeConfig>,
    billing: Option<crate::models::service_billing::ServiceBilling>,
) -> DownstreamService {
    let platform_managed_catalog_service = super::platform_key_service::binding(user_service)
        == "platform"
        && user_service.auth_method != "none"
        && user_service.catalog_service_id.is_some();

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
        id: user_service
            .catalog_service_id
            .clone()
            .unwrap_or_else(|| user_service.id.clone()),
        name: endpoint.label.clone(),
        slug: user_service.slug.clone(),
        description: None,
        base_url: endpoint.url.clone(),
        service_type: "http".to_string(),
        visibility: "public".to_string(),
        auth_method: user_service.auth_method.clone(),
        auth_key_name: user_service.auth_key_name.clone(),
        credential_encrypted: vec![],
        platform_key: None,
        auth_type: None,
        auth_scheme: None,
        openapi_spec_url: None,
        asyncapi_spec_url: None,
        streaming_supported: true,
        ssh_config: None,
        oauth_client_id: None,
        service_category: if platform_managed_catalog_service {
            "internal".to_string()
        } else {
            "connection".to_string()
        },
        requires_user_credential: !platform_managed_catalog_service,
        is_active: true,
        deactivation_cleanup_pending_at: None,
        created_by: "system".to_string(),
        caller_token_approved_destinations: Default::default(),
        approved_private_base_url: None,
        catalog_manager_created: false,
        tools_manager_created: false,
        icon_url: None,
        tools_credential_frozen: false,
        identity_propagation_mode: user_service.identity_propagation_mode.clone(),
        identity_include_user_id: user_service.identity_include_user_id,
        identity_include_email: user_service.identity_include_email,
        identity_include_name: user_service.identity_include_name,
        identity_include_principal: false,
        identity_include_client: false,
        identity_jwt_audience: user_service.identity_jwt_audience.clone(),
        identity_token_issuer: None,
        forward_access_token: user_service.forward_access_token,
        inject_delegation_token: user_service.inject_delegation_token,
        delegation_token_scope: user_service.delegation_token_scope.clone(),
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
        billing,
        auth_notes: None,
        known_limitations: None,
        required_permissions: None,
        examples_url: None,
        recommended_skills: None,
        custom_user_agent: user_service.custom_user_agent.clone(),
        default_request_headers: None,
        ws_frame_injections: user_service.ws_frame_injections.clone(),
        developer_app_ids: None,
        introspection_client_ids: None,
        token_exchange_config,
        anonymous_endpoints: Vec::new(),
        proxy_operation_policy: None,
        created_at: now,
        updated_at: now,
    }
}

/// For services linked to a provider with `requires_gateway_url`, look up the
/// user's provider token and return their per-user gateway URL.
///
/// Returns `Ok(None)` for providers that don't require a gateway URL.
/// Returns `Err` if the provider requires a gateway URL but the user hasn't
/// connected one -- this prevents fallback to the placeholder base_url.
/// Resolve the per-user gateway URL for self-hosted providers (e.g.
/// OpenClaw) on the LEGACY proxy path.
///
/// LEGACY-PATH ONLY — multi-connection invariant.
/// This reads `UserProviderToken.gateway_url` keyed by
/// `(user_id, provider_config_id)`. It is only ever called from
/// `resolve_proxy_target` / `resolve_proxy_target_lenient`, which
/// operate on a legacy `DownstreamService`. The new-path
/// `UserService` resolution (`finish_resolution`) takes the gateway
/// URL straight off `UserEndpoint.url` — which is already
/// per-connection, since every `UserService` add provisions its own
/// `UserEndpoint`. A multi-connection `UserApiKey` therefore never
/// reaches this function; its gateway URL lives on its endpoint row.
/// (This is why the multi-connection design needs no `gateway_url`
/// field on `UserApiKey`.)
async fn resolve_gateway_url_override(
    db: &mongodb::Database,
    user_id: &str,
    service: &mut DownstreamService,
) -> AppResult<Option<String>> {
    let provider_config_id = match &service.provider_config_id {
        Some(id) => id,
        None => return Ok(None),
    };

    let provider = db
        .collection::<ProviderConfig>(PROVIDER_CONFIGS)
        .find_one(doc! { "_id": provider_config_id })
        .await?;

    let provider = match provider {
        Some(p) if p.requires_gateway_url => p,
        _ => return Ok(None),
    };

    service.approved_private_base_url = None;
    let user_token = db
        .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
        .find_one(doc! {
            "user_id": user_id,
            "provider_config_id": &provider.id,
            "status": "active",
        })
        .await?;

    match user_token.and_then(|t| t.gateway_url) {
        Some(url) if !url.is_empty() => {
            // A personal gateway is not the destination the administrator chose.
            if !same_header_destination(&service.base_url, &url) {
                service.identity_include_principal = false;
                service.identity_include_client = false;
            }
            Ok(Some(url))
        }
        _ => Err(AppError::BadRequest(format!(
            "Connect your {} instance first (provide your gateway URL in Providers)",
            provider.name
        ))),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Redirects {
    SameOrigin,
    /// A later hop cannot disprove dispatch of the original tool change.
    SameOriginChange,
    Return,
}

/// Forward a request to the downstream service with credential injection,
/// identity propagation headers, and delegated provider credentials.
///
/// Uses an allowlist for headers to prevent leaking sensitive data.
/// Preserves the original HTTP method for all auth methods including query auth.
#[allow(clippy::too_many_arguments)]
pub async fn forward_request(
    redirects: Redirects,
    target: &ProxyTarget,
    method: reqwest::Method,
    path: &str,
    query: Option<&str>,
    headers: reqwest::header::HeaderMap,
    body: ProxyBody,
    identity_headers: SecretHeaders,
    delegated_credentials: Vec<DelegatedCredential>,
    // The caller's raw NyxID access token, used when auth_method is "nyxid_token".
    caller_token: Option<&str>,
    // Shared generic token exchange cache (used by `token_exchange`).
    token_exchange_cache: &TokenExchangeCache,
    // In-memory response cache for cloud-billing auth methods (NyxID#716).
    cloud_response_cache: &CloudResponseCache,
    _billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
) -> AppResult<reqwest::Response> {
    forward_request_with_extra_outbound_headers(
        redirects,
        target,
        method,
        path,
        query,
        headers,
        body,
        identity_headers,
        delegated_credentials,
        caller_token,
        token_exchange_cache,
        cloud_response_cache,
        Vec::new().into(),
        _billing_egress_permit,
    )
    .await
    .map_err(ForwardRequestError::into_app_error)
}

pub(crate) enum ForwardRequestError {
    // Application also covers permit completion and cache writes after send.
    Application(AppError),
    // These used to be application errors. Preserve their ordinary public
    // and billing paths separately from an egress guard's rejection.
    Preparation(AppError),
    TokenExchangeRejected(AppError),
    PreDispatchRejected(AppError),
    Transport(reqwest::Error),
    OutcomeUnknown,
}

impl std::fmt::Debug for ForwardRequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(error) => f
                .debug_struct("Transport")
                .field("timeout", &error.is_timeout())
                .field("connect", &error.is_connect())
                .finish_non_exhaustive(),
            Self::Preparation(_) => f.write_str("Preparation"),
            Self::TokenExchangeRejected(_) => f.write_str("TokenExchangeRejected"),
            Self::Application(error) => f.debug_tuple("Application").field(error).finish(),
            Self::PreDispatchRejected(error) => {
                f.debug_tuple("PreDispatchRejected").field(error).finish()
            }
            Self::OutcomeUnknown => f.write_str("OutcomeUnknown"),
        }
    }
}

// Only log fixed codes. Error messages in the source chain can contain credentials.
fn transport_cause(error: &(dyn std::error::Error + 'static)) -> &'static str {
    use std::io::ErrorKind;

    let mut source = Some(error);
    while let Some(cause) = source {
        if let Some(http) = cause.downcast_ref::<hyper::Error>() {
            if http.is_incomplete_message() {
                return "incomplete_message";
            }
            if http.is_closed() {
                return "closed";
            }
            if http.is_canceled() {
                return "canceled";
            }
            if http.is_parse() {
                return "parse";
            }
        }
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            match io.kind() {
                ErrorKind::ConnectionReset => return "connection_reset",
                ErrorKind::BrokenPipe => return "broken_pipe",
                ErrorKind::UnexpectedEof => return "unexpected_eof",
                ErrorKind::ConnectionAborted => return "connection_aborted",
                ErrorKind::ConnectionRefused => return "connection_refused",
                ErrorKind::TimedOut => return "timed_out",
                _ => {}
            }
        }
        source = cause.source();
    }
    "other"
}

impl ForwardRequestError {
    pub(crate) fn into_app_error(self) -> AppError {
        match self {
            Self::Application(error)
            | Self::Preparation(error)
            | Self::TokenExchangeRejected(error)
            | Self::PreDispatchRejected(error) => error,
            Self::OutcomeUnknown => AppError::Conflict(
                "Provider outcome is unknown; check the provider before retrying".into(),
            ),
            Self::Transport(error) => {
                tracing::error!(
                    timeout = error.is_timeout(),
                    connect = error.is_connect(),
                    request = error.is_request(),
                    body = error.is_body(),
                    decode = error.is_decode(),
                    cause = transport_cause(&error),
                    "Downstream proxy transport failed"
                );
                AppError::Internal("Proxy request failed".to_string())
            }
        }
    }
}

impl From<AppError> for ForwardRequestError {
    fn from(error: AppError) -> Self {
        Self::Application(error)
    }
}

impl From<reqwest::Error> for ForwardRequestError {
    fn from(error: reqwest::Error) -> Self {
        Self::Transport(error.without_url())
    }
}

#[cfg(test)]
tokio::task_local! { pub(crate) static TARGET_HTTP_CLIENT_BUILDER: std::sync::Arc<dyn Fn() -> reqwest::ClientBuilder + Send + Sync>; }

/// Pool attempts, operation-scoped and permission-bound requests authorize one
/// exact URL, so a redirect must come back to the caller instead of being
/// followed to a route nobody evaluated.
pub fn no_redirect_http_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::LazyLock<reqwest::Client> = std::sync::LazyLock::new(|| {
        let builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
        // Tests share this process-wide client while starting and dropping many
        // local mock servers whose ports the OS reuses. A pooled idle socket to
        // a dropped server would then fail after dispatch and look like an
        // upstream transport error, so tests never keep idle connections.
        #[cfg(test)]
        let builder = builder.pool_max_idle_per_host(0);
        builder.build().expect("no-redirect HTTP client")
    });
    &CLIENT
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn forward_request_with_extra_outbound_headers<'a>(
    redirects: Redirects,
    target: &'a ProxyTarget,
    method: reqwest::Method,
    path: &'a str,
    query: Option<&'a str>,
    headers: reqwest::header::HeaderMap,
    body: ProxyBody,
    identity_headers: SecretHeaders,
    delegated_credentials: Vec<DelegatedCredential>,
    caller_token: Option<&'a str>,
    token_exchange_cache: &'a TokenExchangeCache,
    cloud_response_cache: &'a CloudResponseCache,
    extra_outbound_headers: SecretHeaders,
    _billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
) -> futures::future::BoxFuture<'a, Result<reqwest::Response, ForwardRequestError>> {
    forward_request_with_egress_guard(
        redirects,
        target,
        method,
        path,
        query,
        headers,
        body,
        identity_headers,
        delegated_credentials,
        caller_token,
        token_exchange_cache,
        cloud_response_cache,
        extra_outbound_headers,
        _billing_egress_permit,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn forward_request_with_egress_guard<'a>(
    redirects: Redirects,
    target: &'a ProxyTarget,
    method: reqwest::Method,
    path: &'a str,
    query: Option<&'a str>,
    headers: reqwest::header::HeaderMap,
    body: ProxyBody,
    identity_headers: SecretHeaders,
    delegated_credentials: Vec<DelegatedCredential>,
    caller_token: Option<&'a str>,
    token_exchange_cache: &'a TokenExchangeCache,
    cloud_response_cache: &'a CloudResponseCache,
    extra_outbound_headers: SecretHeaders,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    egress_guard: Option<&'a super::assistant_service_execution::HttpEgressGuard<'a>>,
) -> futures::future::BoxFuture<'a, Result<reqwest::Response, ForwardRequestError>> {
    forward_request_with_resource_proof(
        redirects,
        target,
        method,
        path,
        query,
        headers,
        body,
        identity_headers,
        delegated_credentials,
        caller_token,
        token_exchange_cache,
        cloud_response_cache,
        extra_outbound_headers,
        billing_egress_permit,
        egress_guard,
        None,
        None,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn forward_request_with_resource_proof<'a>(
    redirects: Redirects,
    target: &'a ProxyTarget,
    method: reqwest::Method,
    path: &'a str,
    query: Option<&'a str>,
    headers: reqwest::header::HeaderMap,
    body: ProxyBody,
    identity_headers: SecretHeaders,
    delegated_credentials: Vec<DelegatedCredential>,
    caller_token: Option<&'a str>,
    token_exchange_cache: &'a TokenExchangeCache,
    cloud_response_cache: &'a CloudResponseCache,
    extra_outbound_headers: SecretHeaders,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    egress_guard: Option<&'a super::assistant_service_execution::HttpEgressGuard<'a>>,
    resource_proof: Option<&'a super::resource_request_proof::ReadProofIssuer<'a>>,
    admission: Option<&'a super::service_dispatch_registry::DispatchAdmission>,
    dispatch_caller: Option<&'a super::service_dispatch_registry::DispatchCaller<'a>>,
    catalog_route: Option<&'a super::lark_attachment_tool::routing::BotRoute>,
) -> futures::future::BoxFuture<'a, Result<reqwest::Response, ForwardRequestError>> {
    Box::pin(forward_request_with_egress_guard_inner(
        redirects,
        target,
        method,
        path,
        query,
        headers,
        body,
        identity_headers,
        delegated_credentials,
        caller_token,
        token_exchange_cache,
        cloud_response_cache,
        extra_outbound_headers,
        billing_egress_permit,
        egress_guard,
        resource_proof,
        admission,
        dispatch_caller,
        catalog_route,
    ))
}

/// Relative references followed before the response was returned to the proxy.
#[derive(Clone)]
pub(crate) struct FollowedLocations(pub Vec<reqwest::header::HeaderValue>);

/// A final error after following a redirect does not establish that the
/// original request failed. Carry only that fact into the raw proxy response.
#[derive(Clone, Copy)]
pub(crate) struct RedirectedFailure;

impl RedirectedFailure {
    pub(crate) fn from_response(response: &reqwest::Response) -> Option<Self> {
        (!response.status().is_success()
            && response.extensions().get::<FollowedLocations>().is_some())
        .then_some(Self)
    }
}

async fn return_or_follow_same_origin(
    target: &ProxyTarget,
    mut client: Client,
    mut request: reqwest::Request,
    path: &str,
    egress_guard: Option<&super::assistant_service_execution::HttpEgressGuard<'_>>,
    change: bool,
) -> Result<reqwest::Response, ForwardRequestError> {
    use reqwest::header::{
        CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, LOCATION, TRANSFER_ENCODING,
    };
    let redirect_error = |error| {
        if change {
            ForwardRequestError::OutcomeUnknown
        } else {
            ForwardRequestError::Application(error)
        }
    };
    let mut followed = Vec::new();
    let mut response = loop {
        let replay = request.try_clone();
        let method = request.method().clone();
        let response = {
            super::assistant_nyxagent_runtime::upstream_dispatched();
            SendPhase::Http.measure(async { client.execute(request).await })
        }
        .await
        .map_err(|error| {
            if followed.is_empty() {
                return ForwardRequestError::from(error);
            }
            // Even a connect failure here follows a dispatched request.
            if let Some(failure) = super::proxy_destination::http::connection_failure(&error) {
                failure.log(&target.service, method.as_str(), path, true);
                return redirect_error(failure.into());
            }
            if change || error.is_connect() || error.is_builder() {
                ForwardRequestError::OutcomeUnknown
            } else {
                ForwardRequestError::from(error)
            }
        })?;
        let status = response.status();
        if followed.len() == 5 || !matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            break response;
        }
        let Some(mut next) = replay else {
            break response;
        };
        let Some(location) = response.headers().get(LOCATION) else {
            break response;
        };
        let Some(url) = location
            .to_str()
            .ok()
            .and_then(|location| next.url().join(location).ok())
        else {
            break response;
        };
        if next.url().origin() != url.origin()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            break response;
        }
        followed.push(location.clone());
        *next.url_mut() = url;
        next.url_mut().set_fragment(None);
        if status.as_u16() == 303
            || (matches!(status.as_u16(), 301 | 302) && next.method() == reqwest::Method::POST)
        {
            *next.method_mut() = reqwest::Method::GET;
            *next.body_mut() = None;
            for name in [
                CONTENT_LENGTH,
                CONTENT_TYPE,
                CONTENT_ENCODING,
                TRANSFER_ENCODING,
            ] {
                next.headers_mut().remove(name);
            }
        }
        client = target
            .http_clients(next.url(), next.method().as_str(), path, true)
            .and_then(|clients| clients.ordinary())
            .map_err(redirect_error)?;
        if let Some(guard) = egress_guard {
            SendPhase::Validation
                .measure(Box::pin(guard.revalidate()))
                .await
                .map_err(redirect_error)?;
        }
        request = next;
    };
    if !followed.is_empty() {
        response
            .extensions_mut()
            .insert(FollowedLocations(followed));
    }
    Ok(response)
}

async fn begin_fixed_transfer_dispatch(
    guard: Option<&super::assistant_service_execution::HttpEgressGuard<'_>>,
) -> Result<(), ForwardRequestError> {
    if let Some(guard) = guard {
        guard
            .begin_zoho_lark_dispatch()
            .await
            .map_err(ForwardRequestError::PreDispatchRejected)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn forward_request_with_egress_guard_inner(
    redirects: Redirects,
    target: &ProxyTarget,
    method: reqwest::Method,
    path: &str,
    query: Option<&str>,
    headers: reqwest::header::HeaderMap,
    body: ProxyBody,
    identity_headers: SecretHeaders,
    delegated_credentials: Vec<DelegatedCredential>,
    caller_token: Option<&str>,
    token_exchange_cache: &TokenExchangeCache,
    cloud_response_cache: &CloudResponseCache,
    extra_outbound_headers: SecretHeaders,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    egress_guard: Option<&super::assistant_service_execution::HttpEgressGuard<'_>>,
    resource_proof: Option<&super::resource_request_proof::ReadProofIssuer<'_>>,
    admission: Option<&super::service_dispatch_registry::DispatchAdmission>,
    dispatch_caller: Option<&super::service_dispatch_registry::DispatchCaller<'_>>,
    catalog_route: Option<&super::lark_attachment_tool::routing::BotRoute>,
) -> Result<reqwest::Response, ForwardRequestError> {
    let fixed_upload = egress_guard.is_some_and(|guard| guard.is_zoho_lark_upload());
    let redirects = if fixed_upload {
        Redirects::Return
    } else {
        redirects
    };
    let mut operation = crate::turn_trace::Operation::start(
        crate::turn_trace::TurnContext::current(),
        crate::turn_trace::Stage::ProxyHeaders,
    );
    let result: Result<reqwest::Response, ForwardRequestError> = crate::turn_trace::scope(operation.context(), async {
    super::credential_verification::require_target(target,&method,path).await.map_err(ForwardRequestError::PreDispatchRejected)?;
    target.require_credential_materialized().map_err(ForwardRequestError::Preparation)?;
    let dispatch_guard =
        super::service_dispatch_registry::verify(admission, target, dispatch_caller)
            .map_err(ForwardRequestError::PreDispatchRejected)?;
    if dispatch_guard.is_some() && !matches!(&body, ProxyBody::Buffered(_)) {
        return Err(ForwardRequestError::PreDispatchRejected(
            AppError::Forbidden("Protected services require a buffered HTTP request".into()),
        ));
    }
    if let Some(permit) = &target.execution_permission {
        let ProxyBody::Buffered(bytes) = &body else {
            return Err(ForwardRequestError::PreDispatchRejected(
                AppError::Forbidden("Execution coverage requires a bounded HTTP request".into()),
            ));
        };
        permit
            .validate_effect(
                target,
                method.as_str(),
                path,
                query,
                bytes.as_deref().unwrap_or_default(),
                &headers,
            )
            .map_err(ForwardRequestError::PreDispatchRejected)?;
    }
    super::lark_attachment_tool::refuse_reserved_path(path).map_err(ForwardRequestError::Preparation)?;
    if protocol::managed_executor(target).is_some() {
        let proof = billing_egress_permit.managed_proof().ok_or_else(|| {
            AppError::BillingProviderUnavailable(
                "Managed services require funded execution admission".into(),
            )
        }).map_err(ForwardRequestError::Preparation)?;
        proof.validate(target, method.as_str(), path, query, &body).map_err(ForwardRequestError::Preparation)?;
    }
    super::destination_routing::validate_outbound_destination(
        target,
        method.as_str(),
        path,
        &delegated_credentials,
    ).map_err(ForwardRequestError::Preparation)?;
    let adapter = protocol::Adapter::select(target);
    if let Some(adapter) = adapter {
        adapter.validate_configuration(target).map_err(ForwardRequestError::Preparation)?;
    }
    validate_protocol_delegation(target, &delegated_credentials).map_err(ForwardRequestError::Preparation)?;
    let mut all_delegated = delegated_credentials;
    extend_with_path_credential(&mut all_delegated, target);
    let prepared = prepare_delegated_request(path, query, &all_delegated).map_err(ForwardRequestError::Preparation)?;

    // Scope/permission/admission identities retain the existing logical path.
    // This capability only changes the wire prefix for two trusted bot calls;
    // it independently verifies the final destination policy and exact path.
    let wire_path = match catalog_route {
        Some(route) => route.forwarding_path(target, method.as_str(), path, &prepared.path)
            .map_err(ForwardRequestError::PreDispatchRejected)?,
        None => prepared.path.as_str(),
    };
    let base = target.base_url.trim_end_matches('/');
    let url = match prepared.query.as_deref() {
        Some(q) => SecretText::concat(&[base, "/", wire_path, "?", q]),
        None => SecretText::concat(&[base, "/", wire_path]),
    };

    let url = reqwest::Url::parse(&url).map_err(|_| {
        let failure = super::proxy_destination::Failure::UrlShape;
        failure.log(&target.service, method.as_str(), path, false);
        ForwardRequestError::PreDispatchRejected(failure.into())
    })?;
    let clients = target.http_clients(&url, method.as_str(), path, false).map_err(ForwardRequestError::PreDispatchRejected)?;
    let capacity_retry = target.service.slug == super::assistant_nyxagent::SERVICE_SLUG
        && method == reqwest::Method::POST && path == "v1/responses"
        && super::assistant_nyxagent_runtime::CAPACITY_RETRY.try_with(|retry| *retry).unwrap_or(false);
    let client = if capacity_retry || fixed_upload || dispatch_guard.is_some_and(|guard| guard.requires_single_attempt()) {
        clients.single_attempt().map_err(ForwardRequestError::Preparation)?
    } else if super::credential_verification::checking() {
        clients.verification().map_err(ForwardRequestError::Preparation)?
    } else {
        clients.ordinary().map_err(ForwardRequestError::Preparation)?
    };
    let mut request = client.request(method.clone(), url.clone());

    // Build the final outbound header list up front so reqwest's
    // append-by-default `RequestBuilder::header()` doesn't produce
    // duplicate entries when defaults collide with caller headers.
    //
    // Order of precedence (low -> high, per NyxID#356, NyxID#514):
    //   1. Default UA fallback (`NyxID-Proxy/{version}`) — only when no UA otherwise
    //   2. Caller-supplied headers (filtered by the forward allowlist)
    //   3. Service `custom_user_agent` override (User-Agent only)
    //   4. Identity propagation headers
    //   5. `DownstreamService.default_request_headers` (admin catalog)
    //   6. `UserService.default_request_headers`       (per-user override)
    //   7. Delegated provider credential headers (`prepared.delegated_headers`)
    //   8. Server-owned extra headers
    //
    // The shared builder applies this exact sequence for both direct and
    // node-routed HTTP requests.
    let outbound_headers = collect_forward_headers_with_defaults(
        &headers,
        &[
            target.catalog_headers(),
            target.user_service_default_headers.as_slice(),
        ],
    );
    let mut outbound_headers = build_effective_outbound_headers(
        target,
        outbound_headers,
        &identity_headers,
        &prepared.delegated_headers,
        &extra_outbound_headers,
    );

    crate::turn_trace::inject_secret_egress(&mut outbound_headers);

    if let Some(adapter) = adapter {
        return adapter.forward(
            &clients, target, &method, path, query, body, &outbound_headers, egress_guard,
        ).await;
    }
    request = apply_outbound_headers(request, &outbound_headers).map_err(ForwardRequestError::Preparation)?;

    // Body injection for `body` auth method must happen before the body is
    // attached to the request. We mutate `body` in place; the actual attach
    // happens further down in the existing `match body { ... }` block.
    //
    // Injection is skipped for methods that cannot carry a request body
    // (GET/HEAD/DELETE/OPTIONS). Injecting into those would produce malformed
    // requests that stricter downstreams (e.g. Cloudflare-fronted APIs) reject
    // with 400 Bad Request. Callers misusing body auth on such methods will
    // simply see the downstream's own auth-missing error.
    let body = if target.auth_method == "body" && method_can_have_body(&method) {
        if target.auth_key_name.is_empty() {
            return Err(ForwardRequestError::Preparation(AppError::Internal(
                "Body auth method requires a non-empty auth_key_name".to_string(),
            )));
        }
        let existing = body.buffered().map_err(ForwardRequestError::Preparation)?;
        let merged = inject_credential_into_json_body(
            existing.as_deref(),
            &target.auth_key_name,
            &target.credential,
        ).map_err(ForwardRequestError::Preparation)?;
        ProxyBody::Buffered(Some(merged))
    } else {
        body
    };

    // Pre-flight cache lookup for billing-API auth methods (NyxID#716).
    // Done after the body has been finalized but before signing or
    // sending — a cache hit saves the SigV4 HMAC chain + the outbound
    // network call. The key is scoped per (auth_method, credential
    // fingerprint, base_url, method, path+query, response-affecting
    // headers, body), so two users hitting the same catalog endpoint
    // with different credentials get different entries (Codex review
    // BLOCKER 1) and two AWS JSON-RPC operations with the same body
    // but different `x-amz-target` headers don't replay each other
    // (BLOCKER 2).
    let cache_key: Option<SecretText> =
        if !cloud_response_cache.ttl().is_zero()
            && cloud_response_cache::is_cacheable_auth_method(&target.auth_method)
        {
            let body_bytes_for_key: &[u8] = match &body {
                ProxyBody::Buffered(Some(b)) => b.as_ref(),
                ProxyBody::Buffered(None) => &[][..],
                ProxyBody::Streaming(_) => {
                    return Err(ForwardRequestError::Preparation(AppError::BadRequest(
                        "Signed body authentication requires a bounded structured body".into(),
                    )));
                }
            };
            let path_and_query = match prepared.query.as_deref() {
                Some(q) => SecretText::concat(&[&prepared.path, "?", q]),
                None => prepared.path.clone(),
            };
            // Headers that have actually been attached to the outgoing
            // request feed the cache key's header digest.
            let key_headers = &outbound_headers;
            let fingerprint = CloudResponseCache::credential_fingerprint(&target.credential);
            let key = CloudResponseCache::key(
                &target.auth_method,
                &fingerprint,
                &target.base_url,
                method.as_str(),
                &path_and_query,
                key_headers,
                body_bytes_for_key,
            );
            if let Some(cached) = cloud_response_cache.get(&key) {
                tracing::debug!(
                    auth_method = %target.auth_method,
                    host = %crate::services::url_validation::url_host_for_logs(&target.base_url),
                    "cloud_response_cache hit"
                );
                if let Some(guard) = egress_guard {
                    SendPhase::Validation.measure(Box::pin(guard.revalidate()))
                        .await
                        .map_err(ForwardRequestError::PreDispatchRejected)?;
                }
                return Ok(cached);
            }
            Some(key)
        } else {
            None
        };

    // Inject credentials based on auth method
    match target.auth_method.as_str() {
        "none" => {
            // No credential injection
        }
        "header" => {
            request = request.header(
                &target.auth_key_name,
                sensitive_header_value(&target.credential).map_err(ForwardRequestError::Preparation)?,
            );
        }
        "bearer" => {
            let value = Zeroizing::new(super::catalog_auth_scheme::header_value(
                target.service.auth_scheme.as_deref(),
                &target.credential,
            ).map_err(ForwardRequestError::Preparation)?);
            request = request.header(
                reqwest::header::AUTHORIZATION,
                sensitive_header_value(value.as_str()).map_err(ForwardRequestError::Preparation)?,
            );
        }
        "bot_bearer" => {
            // Discord bot tokens use `Authorization: Bot <token>` instead of
            // the standard `Bearer` scheme. Sets the literal header value.
            let value = zeroize::Zeroizing::new(format!("Bot {}", target.credential.as_str()));
            request = request.header("Authorization", sensitive_header_value(value.as_str()).map_err(ForwardRequestError::Preparation)?);
        }
        "query" => {
            // Use the request builder's query method to properly URL-encode parameters.
            // This preserves the original HTTP method, headers, and body.
            request = request.query(&[(&target.auth_key_name, target.credential.as_str())]);
        }
        "github_git" => {
            request = request.basic_auth(&target.auth_key_name, Some(target.credential.as_str()));
        }
        "basic" => {
            // credential format: "username:password"
            let parts: Vec<&str> = target.credential.splitn(2, ':').collect();
            if parts.len() == 2 {
                request = request.basic_auth(parts[0], Some(parts[1]));
            } else {
                return Err(ForwardRequestError::Preparation(AppError::Internal(
                    "Basic auth credential must be in 'username:password' format".to_string(),
                )));
            }
        }
        "body" => {
            // Body injection already happened above; nothing to add to headers.
        }
        "path" => {
            // Path injection already handled above via synthesized
            // DelegatedCredential + build_forward_path.
        }
        "token_exchange" => {
            // Declarative server-side token exchange. The service's
            // `TokenExchangeConfig` describes how to POST the stored
            // credential JSON, extract a token from the response, cache
            // it, and inject it on outbound requests. Covers Lark/Feishu
            // tenant tokens, OAuth 2.0 client_credentials, and similar
            // provider flows without per-provider code.
            let exchange_config =
                target
                    .service
                    .token_exchange_config
                    .as_ref()
                    .ok_or_else(|| {
                        AppError::Internal(
                        "token_exchange auth method requires token_exchange_config on the service"
                            .to_string(),
                    )
                    }).map_err(ForwardRequestError::Preparation)?;
            let credential_map = provider_token_exchange_service::parse_credential(
                &target.credential,
                &exchange_config.credential_fields,
            ).map_err(ForwardRequestError::Preparation)?;
            let cache_key = provider_token_exchange_service::cache_key(&target.base_url, &target.credential, exchange_config);
            let token = token_exchange_cache.get_or_fetch(&cache_key, || async {
                let exchange_url = provider_token_exchange_service::resolve_endpoint(&exchange_config.endpoint, &target.base_url);
                let url = reqwest::Url::parse(&exchange_url).map_err(|_| super::proxy_destination::refused())?;
                let client = target.http_clients(&url, "POST", "/{token_exchange}", false)?.ordinary()?;
                provider_token_exchange_service::fetch_exchange_token(&client, &target.base_url, exchange_config, &credential_map).await
            }).await.map_err(|error| {
                if matches!(error, AppError::PoolAttemptTransport(crate::errors::PoolAttemptTransportKind::ResolutionUnavailable)) {
                    super::proxy_destination::Failure::ResolutionUnavailable.log(&target.service, "POST", "/{token_exchange}", false);
                    ForwardRequestError::PreDispatchRejected(error)
                } else {
                    ForwardRequestError::TokenExchangeRejected(error)
                }
            })?;
            request = provider_token_exchange_service::apply_injection(
                request,
                &exchange_config.injection,
                &token,
            ).map_err(ForwardRequestError::Preparation)?;
        }
        "aws_sigv4" => {
            request = protocol::sign_request(request, target, &method, &url, &outbound_headers, &body).map_err(ForwardRequestError::Preparation)?;
        }
        _ => {
            return Err(
                ForwardRequestError::Preparation(AppError::Internal(format!("Unknown auth method: {}", target.auth_method))),
            );
        }
    }

    // Forward the caller's NyxID access token when the service is configured for it.
    // This is used by platform apps that trust NyxID JWTs directly.
    if let Some(token) = forwarded_caller_token(target, caller_token, &extra_outbound_headers) {
        request = request.bearer_auth(token);
    }

    // Delegated provider credential headers (`prepared.delegated_headers`)
    // were already folded into `outbound_headers` and attached above, so
    // non-overridable service defaults correctly replace them when names
    // collide. Do NOT re-apply them here — that would double-emit.

    match body {
        ProxyBody::Buffered(Some(body_bytes)) => {
            request = request.body(body_bytes);
        }
        ProxyBody::Buffered(None) => {}
        ProxyBody::Streaming(body) => {
            request = request.body(reqwest::Body::wrap_stream(body.into_data_stream()));
        }
    }

    if let Some(guard) = egress_guard {
        SendPhase::Validation.measure(Box::pin(guard.revalidate()))
            .await
            .map_err(ForwardRequestError::PreDispatchRejected)?;
    }
    if let Some(context) = &target.execution_request {
        context
            .check_drain()
            .await
            .map_err(ForwardRequestError::PreDispatchRejected)?;
    }
    // Finish local preparation before any one-use dispatch barrier. A refused
    // supervisor occurrence cannot mark another permit or request as dispatched.
    let mut request = request.build()?;
    let guest_guard = egress_guard.filter(|guard| guard.has_guest_data());
    if let Some(guard) = guest_guard {
        if dispatch_guard.is_some() || resource_proof.is_some()
            || target.execution_permission.is_some() || target.execution_request.is_some()
        {
            return Err(ForwardRequestError::PreDispatchRejected(
                super::channel_guest_access::policy::denied(),
            ));
        }
        guard.authorize_guest_request(&request).await
            .map_err(ForwardRequestError::PreDispatchRejected)?;
    } else if let Some(proof) = resource_proof {
        proof.attach(&mut request).await.map_err(ForwardRequestError::PreDispatchRejected)?;
    }
    if let Some(origin) = target.execution_request.as_ref().and_then(|c| c.supervisor())
        && egress_guard.and_then(|g|g.supervisor_occurrence()) != Some(origin.marked.operation_id.as_str())
    {
        return Err(ForwardRequestError::PreDispatchRejected(AppError::Forbidden(
            "The independent original-chat write decision is required".into()
        )));
    }
    if let Some(guard) = egress_guard {
        guard.claim_supervisor(&request).await.map_err(ForwardRequestError::PreDispatchRejected)?;
    }
    if let Some(guard) = dispatch_guard.as_ref() {
        guard.prepare_request(&mut request).await.map_err(ForwardRequestError::PreDispatchRejected)?;
    }
    if let Some(permit) = &target.execution_permission {
        SendPhase::Permit.measure(permit.before_send(target)).await.map_err(ForwardRequestError::PreDispatchRejected)?;
    }
    if let Some(context) = &target.execution_request {
        context.native_dispatched();
    }
    begin_fixed_transfer_dispatch(egress_guard).await?;
    let follow = guest_guard.is_none() && dispatch_guard.is_none() && resource_proof.is_none()
        && target.execution_permission.is_none()
        && !egress_guard.is_some_and(|g| g.has_supervisor()) && matches!(redirects, Redirects::SameOrigin | Redirects::SameOriginChange)
        && target.target_id.is_none() && target.auth_method != "github_git"
        && target.service.offering_kind != crate::models::downstream_service::OfferingKind::Tool
        && !super::telegram_new_api::original_bot_api_request(request.url());
    let result = if follow {
        return_or_follow_same_origin(target, client, request, path, egress_guard,
            redirects == Redirects::SameOriginChange).await
    } else {
        super::assistant_nyxagent_runtime::upstream_dispatched();
        SendPhase::Http.measure(async { client.execute(request).await }).await.map_err(ForwardRequestError::from)

    };
    if let Some(permit) = &target.execution_permission {
        permit.complete(result.is_ok()).await.map_err(ForwardRequestError::Application)?;
    }
    let response = result?;
    let response = if let Some(guard) = dispatch_guard {
        guard.observe_response(response).await.map_err(|_| ForwardRequestError::OutcomeUnknown)?
    } else { response };

    if super::credential_verification::checking() {
        return super::credential_verification::observe(response).await.map_err(ForwardRequestError::Application);
    }
    // Cache successful billing-API responses so a follow-up request
    // with the same body replays from memory. Non-2xx responses are
    // passed through unchanged by `insert_and_replay`.
    if let Some(key) = cache_key {
        let replayed = cloud_response_cache
            .insert_and_replay(key, response)
            .await?;
        return Ok(replayed);
    }

    Ok(response)

    }).await;
    let result = result.map_err(|error| {
        if let ForwardRequestError::Transport(transport) = &error
            && let Some(failure) = super::proxy_destination::http::connection_failure(transport)
        {
            failure.log(&target.service, method.as_str(), path, false);
            if failure == super::proxy_destination::Failure::ResolutionUnavailable {
                super::credential_verification::record("not_verified", "check_unavailable");
            }
            ForwardRequestError::PreDispatchRejected(failure.into())
        } else {
            error
        }
    });
    if let Err(ForwardRequestError::Transport(error)) = &result {
        super::credential_verification::record(
            "not_verified",
            if error.is_timeout() {
                "check_timeout"
            } else {
                "check_unavailable"
            },
        );
    }
    match &result {
        Ok(response) => operation.finish(
            if response.status().is_success() {
                crate::turn_trace::Outcome::Completed
            } else {
                crate::turn_trace::Outcome::Failed
            },
            Some(response.status().as_u16()),
            None,
        ),
        Err(_) => operation.finish(crate::turn_trace::Outcome::Failed, None, None),
    }
    result
}

/// Whether an HTTP method semantically supports a request body.
///
/// Used to guard body-auth credential injection: injecting a JSON body on
/// GET/HEAD/DELETE produces malformed requests that Cloudflare-fronted APIs
/// (notably Lark) reject at the edge with 400 Bad Request before reaching
/// the origin server.
fn method_can_have_body(method: &reqwest::Method) -> bool {
    matches!(
        *method,
        reqwest::Method::POST | reqwest::Method::PUT | reqwest::Method::PATCH
    )
}

/// Merge a credential into the top level of a JSON request body.
///
/// Used by the `body` auth method (e.g. Lark/Feishu `tenant_access_token`
/// exchange where `app_secret` must be in the request body). The credential
/// is added under `key`. If the body is empty, a new JSON object is created.
/// If the caller already set the same key, the caller's value wins -- this
/// lets clients override the injected secret in test scenarios without
/// silent overwrite.
fn inject_credential_into_json_body(
    existing: Option<&[u8]>,
    key: &str,
    credential: &str,
) -> Result<bytes::Bytes, AppError> {
    use nyxid_service_adapters::secret_json::WireJson;
    let mut value: WireJson = match existing {
        Some(bytes) if !bytes.is_empty() => serde_json::from_slice(bytes).map_err(|e| {
            AppError::BadRequest(format!(
                "Body auth method requires a JSON request body: {e}"
            ))
        })?,
        _ => serde_json::Value::Object(serde_json::Map::new()).into(),
    };

    let obj = value.0.as_object_mut().ok_or_else(|| {
        AppError::BadRequest(
            "Body auth method requires a JSON object as the request body".to_string(),
        )
    })?;

    // Caller's value wins. Only inject if the key is missing.
    if !obj.contains_key(key) {
        obj.insert(
            key.to_string(),
            serde_json::Value::String(credential.to_string()),
        );
    }

    let bytes = crate::crypto::secret_json::to_secret_string(&value).map_err(|e| {
        AppError::Internal(format!("Failed to re-serialize body after injection: {e}"))
    })?;

    Ok(bytes::Bytes::from_owner(bytes))
}

/// The owner-route lookup already selected an active direct connection.
/// Keep the normal catalog, readiness, audience, and credential checks.
pub(super) async fn direct_route_metadata(
    db: &mongodb::Database,
    actor: &str,
    service: UserService,
) -> AppResult<UserServiceResolution> {
    if service.user_id != actor
        || !service.is_active
        || !matches!(
            super::org_service::resolve_owner_access(db, actor, &service.user_id).await?,
            super::org_service::OwnerAccess::Direct
        )
    {
        return Err(AppError::GuestModelRouteRequired);
    }
    Box::pin(finish_resolution(
        db,
        None,
        actor,
        service,
        None,
        None,
        ProxyCredentialResolution {
            resolve_header_values: false,
            ..ProxyCredentialResolution::read_only_snapshot()
        },
    ))
    .await
}

/// Reuse the exact execution resolver's live ACL, destination and credential
/// identity checks without keys or refresh. This metadata-only result omits
/// default-header values and must never be used to compute approval digests.
pub(crate) async fn read_connection_authority(
    db: &mongodb::Database,
    actor: &str,
    id: &str,
) -> AppResult<Option<UserServiceResolution>> {
    resolve_proxy_target_by_user_service_id_with_mode(
        db,
        None,
        actor,
        id,
        None,
        None,
        ProxyCredentialResolution {
            resolve_header_values: false,
            ..ProxyCredentialResolution::read_only_snapshot()
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use crate::services::credential_record_service::fixtures;
    mod pooled_http {
        include!("proxy_pool_tests.rs");
    }
    use super::*;
    use crate::models::downstream_service::test_helpers::dummy_service;
    use crate::models::org_membership::{
        COLLECTION_NAME as ORG_MEMBERSHIPS, MemberScopeSource, OrgMembership, OrgRole,
    };
    use crate::models::user::{COLLECTION_NAME as USERS, User, UserType};
    use crate::models::user_service::COLLECTION_NAME as USER_SERVICES;
    use crate::test_utils::{
        connect_test_database, test_encryption_keys, test_membership, test_user,
        test_user_endpoint, test_user_service,
    };
    use axum::{
        Json, Router,
        body::Bytes,
        extract::{Path, State},
        http::{HeaderMap, StatusCode, Uri},
        response::{IntoResponse, Response},
        routing::{get, post},
    };
    use chrono::Utc;
    use std::{
        collections::HashMap,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
    };
    use tokio::{net::TcpListener, sync::mpsc};

    #[tokio::test]
    async fn caller_identifiers_stay_with_the_catalog_destination() {
        let db = connect_test_database("gateway_caller_identity")
            .await
            .unwrap();
        let (owner, now) = (uuid::Uuid::new_v4().to_string(), bson::DateTime::now());
        db.collection::<bson::Document>(PROVIDER_CONFIGS)
            .insert_one(doc! {
                "_id": "gateway", "slug": "gateway", "name": "Gateway", "provider_type": "api_key",
                "is_active": true, "requires_gateway_url": true,
                "created_by": &owner, "created_at": now, "updated_at": now,
            })
            .await
            .unwrap();
        let mut catalog = dummy_service();
        catalog.provider_config_id = Some("gateway".into());
        catalog.base_url = "https://service.example.com".into();
        catalog.identity_include_principal = true;
        catalog.identity_include_client = true;
        for (gateway, same) in [
            ("https://service.example.com/", true),
            ("https://personal.example.net", false),
        ] {
            let tokens = db.collection::<bson::Document>(USER_PROVIDER_TOKENS);
            tokens
                .replace_one(
                    doc! {"_id": "token"},
                    doc! {
                        "_id": "token", "user_id": &owner, "provider_config_id": "gateway",
                        "token_type": "api_key", "status": "active", "gateway_url": gateway,
                        "created_at": now, "updated_at": now,
                    },
                )
                .upsert(true)
                .await
                .unwrap();
            let mut service = catalog.clone();
            let url = resolve_gateway_url_override(&db, &owner, &mut service)
                .await
                .unwrap();
            assert_eq!(url.as_deref(), Some(gateway));
            assert_eq!(service.identity_include_principal, same, "{gateway}");
            assert_eq!(service.identity_include_client, same, "{gateway}");
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn foreign_explicit_selector_cannot_reveal_slug_or_catalog_mismatch() {
        let db =
            crate::test_utils::connect_transaction_test_database("selector_foreign_diagnostic")
                .await;
        let owner = uuid::Uuid::new_v4().to_string();
        let stranger = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_many([
                test_user(&owner, UserType::Person),
                test_user(&stranger, UserType::Person),
            ])
            .await
            .unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        db.collection::<crate::models::user_service::UserService>(USER_SERVICES)
            .insert_one(test_user_service(
                &id,
                &owner,
                "PRIVATE_SLUG",
                "endpoint",
                Some("PRIVATE_CATALOG"),
                None,
            ))
            .await
            .unwrap();
        for selected in [&id, &uuid::Uuid::new_v4().to_string()] {
            assert!(
                resolve_proxy_target_by_user_service_id(
                    &db,
                    &test_encryption_keys(),
                    &stranger,
                    selected,
                    Some("wrong-slug"),
                    None,
                    test_execution_context()
                )
                .await
                .unwrap()
                .is_none()
            );
            assert!(
                find_approval_resolution_hint_by_user_service_id(
                    &db,
                    &stranger,
                    selected,
                    Some("wrong-slug"),
                    Some("WRONG_CATALOG"),
                    None
                )
                .await
                .unwrap()
                .is_none()
            );
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn linked_catalog_frame_rules_fail_closed_before_transport_on_missing_or_unreadable_config()
     {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};
        let upstream = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&upstream)
            .await;
        let db =
            crate::test_utils::connect_transaction_test_database("catalog_frame_read_closed").await;
        let owner = uuid::Uuid::new_v4().to_string();
        let endpoint_id = uuid::Uuid::new_v4().to_string();
        let instance_id = uuid::Uuid::new_v4().to_string();
        let catalog_id = uuid::Uuid::new_v4().to_string();
        db.collection::<crate::models::user_endpoint::UserEndpoint>(
            crate::models::user_endpoint::COLLECTION_NAME,
        )
        .insert_one(test_user_endpoint(
            &endpoint_id,
            &owner,
            "WS target",
            &upstream.uri(),
            None,
            Some(&catalog_id),
        ))
        .await
        .unwrap();
        let instance = test_user_service(
            &instance_id,
            &owner,
            "catalog-frame-target",
            &endpoint_id,
            Some(&catalog_id),
            None,
        );
        db.collection::<crate::models::user_service::UserService>(USER_SERVICES)
            .insert_one(&instance)
            .await
            .unwrap();
        let keys = test_encryption_keys();
        assert!(load_linked_catalog(&db, &instance).await.is_err());
        assert!(
            resolve_proxy_target_by_user_service_id(
                &db,
                &keys,
                &owner,
                &instance_id,
                Some("catalog-frame-target"),
                Some(&catalog_id),
                ProxyExecutionContext::new(None, disabled_platform_rate_limit()),
            )
            .await
            .is_err()
        );
        // A transient DB failure in this specific read must not be translated
        // to an empty rule set even if a subsequent independent read succeeds.
        let unreachable = mongodb::Client::with_uri_str(
            "mongodb://127.0.0.1:1/?directConnection=true&serverSelectionTimeoutMS=50",
        )
        .await
        .unwrap()
        .database(db.name());
        assert!(matches!(
            load_linked_catalog(&unreachable, &instance).await,
            Err(AppError::DatabaseError(_))
        ));
        let mut catalog = dummy_service();
        catalog.id = catalog_id;
        catalog.ws_frame_injections = vec![serde_json::from_value(serde_json::json!({"trigger":"first_frame_from_downstream","template":"${credential}"})).unwrap()];
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();
        assert_eq!(
            load_linked_catalog(&db, &instance)
                .await
                .unwrap()
                .unwrap()
                .ws_frame_injections
                .len(),
            1
        );
        let mut custom = instance;
        custom.catalog_service_id = None;
        assert!(
            load_linked_catalog(&unreachable, &custom)
                .await
                .unwrap()
                .is_none()
        );
        assert!(upstream.received_requests().await.unwrap().is_empty());
        db.drop().await.unwrap();
    }

    #[test]
    fn ifttt_protocol_selection_restricts_upgrades_only_for_structured_routes() {
        let mut target = make_proxy_target("https://example.test".into());
        target.auth_method = "bearer".into();
        assert!(protocol::validate_upgrade(&target).is_ok());
        assert!(protocol::managed_executor(&target).is_none());
        for (auth, expected) in [
            (
                nyxid_service_adapters::ifttt::AUTH_METHOD,
                nyxid_service_adapters::ifttt::Error::Method.to_string(),
            ),
            (
                nyxid_service_adapters::ifttt_mcp::AUTH_METHOD,
                "IFTTT OAuth does not support WebSocket upgrades".into(),
            ),
        ] {
            target.auth_method = auth.into();
            assert!(
                matches!(protocol::validate_upgrade(&target), Err(AppError::BadRequest(message)) if message == expected)
            );
        }
    }

    #[test]
    fn guarded_identity_headers_keep_direct_duplicates_and_node_bearer_bytes() {
        let dummy = "nyx1955-dummy-proxy-identity";
        let mut target = make_proxy_target("https://example.test".into());
        target.auth_method = "none".into();
        target.service.forward_access_token = true;
        let identity = SecretHeaders::from(vec![
            ("X-NyxID-Identity-Token".into(), "first".into()),
            ("x-nyxid-identity-token".into(), dummy.into()),
        ]);
        let direct = build_effective_outbound_headers(&target, vec![], &identity, &[], &[]);
        let request = apply_outbound_headers(Client::new().get("https://example.test"), &direct)
            .unwrap()
            .build()
            .unwrap();
        let values: Vec<_> = request
            .headers()
            .get_all("x-nyxid-identity-token")
            .iter()
            .collect();
        assert_eq!(
            values
                .iter()
                .map(|value| value.to_str().unwrap())
                .collect::<Vec<_>>(),
            ["first", dummy]
        );
        assert!(values.iter().all(|value| value.is_sensitive()));
        assert!(!format!("{request:?}").contains(dummy));
        let node = prepare_node_request(
            &target,
            "/operation",
            None,
            SecretHeaders::default(),
            &identity,
            &[],
            Some(dummy),
            &[],
        )
        .unwrap();
        assert_eq!(
            node.headers
                .iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case("x-nyxid-identity-token"))
                .map(|(_, value)| value.as_str())
                .collect::<Vec<_>>(),
            ["first", dummy]
        );
        assert_eq!(
            node.headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
                .unwrap()
                .1,
            "Bearer nyx1955-dummy-proxy-identity"
        );
        assert!(!format!("{:?}", node.headers).contains(dummy));
    }

    #[test]
    fn actual_http_request_debug_redacts_injected_defaults_and_custom_credentials() {
        let secret = "distinctive-injected-header-6ac3";
        let mut target = make_proxy_target("https://example.invalid".into());
        target.catalog_default_headers = crate::services::proxy_service::CatalogHeaders::for_base(
            &target.base_url,
            vec![DefaultRequestHeader {
                name: "x-private-default".into(),
                value: secret.to_owned().into(),
                overridable: false,
                sensitive: true,
            }],
        );
        let headers = build_effective_outbound_headers(
            &target,
            vec![],
            &[],
            &[("x-custom-provider".into(), secret.into())],
            &[],
        );
        let request =
            apply_outbound_headers(Client::new().get("https://example.invalid"), &headers)
                .unwrap()
                .build()
                .unwrap();
        for name in ["x-private-default", "x-custom-provider"] {
            assert_eq!(request.headers()[name].to_str().unwrap(), secret);
            assert!(request.headers()[name].is_sensitive());
        }
        assert!(!format!("{request:?}").contains(secret));
        assert!(!format!("{headers:?}").contains(secret));
    }

    #[test]
    fn transport_cause_uses_fixed_codes_for_io_errors() {
        use std::io::ErrorKind;

        for (kind, code) in [
            (ErrorKind::ConnectionReset, "connection_reset"),
            (ErrorKind::BrokenPipe, "broken_pipe"),
            (ErrorKind::UnexpectedEof, "unexpected_eof"),
            (ErrorKind::ConnectionAborted, "connection_aborted"),
            (ErrorKind::ConnectionRefused, "connection_refused"),
            (ErrorKind::TimedOut, "timed_out"),
            (ErrorKind::Other, "other"),
        ] {
            let error = std::io::Error::new(kind, "private request details");
            assert_eq!(transport_cause(&error), code);
        }
    }

    #[tokio::test]
    async fn transport_cause_identifies_close_before_headers_on_reused_connection() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let peer = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            drop(listener);
            let mut stream = BufReader::new(stream);
            for request in 1..=2 {
                let mut line = String::new();
                loop {
                    line.clear();
                    assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                if request == 1 {
                    stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                        .await
                        .unwrap();
                }
            }
        });

        let client = make_proxy_target(url.clone())
            .http_clients(&url.parse().unwrap(), "GET", "/", false)
            .unwrap()
            .ordinary()
            .unwrap();
        let get = || {
            client
                .get(&url)
                .timeout(std::time::Duration::from_secs(5))
                .send()
        };
        assert_eq!(get().await.unwrap().status(), 200);
        let error = get().await.unwrap_err().without_url();
        peer.await.unwrap();
        assert!(error.is_request() && !error.is_connect() && !error.is_timeout());
        assert_eq!(transport_cause(&error), "incomplete_message");
    }

    #[tokio::test]
    async fn query_and_path_transport_errors_never_retain_secret_urls() {
        let secret = "distinctive-query-path-transport-secret-73b2";
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        for auth_method in ["query", "path"] {
            let mut target = make_proxy_target(format!("http://{addr}"));
            target.auth_method = auth_method.into();
            target.auth_key_name = if auth_method == "path" {
                "bot".into()
            } else {
                "api_key".into()
            };
            target.credential = secret.to_owned().into();
            let failure = super::forward_request_with_extra_outbound_headers(
                super::Redirects::Return,
                &target,
                reqwest::Method::GET,
                "/operation",
                None,
                HeaderMap::new(),
                ProxyBody::Buffered(None),
                vec![].into(),
                vec![],
                None,
                &empty_token_cache(),
                &empty_response_cache(),
                vec![].into(),
                crate::services::billing::route_inventory::enforce_billing_egress_classification(
                    Some(
                        crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                            crate::services::billing::BillingIngress::Proxy,
                        ),
                    ),
                    crate::services::billing::BillingIngress::Proxy,
                )
                .unwrap(),
            )
            .await
            .unwrap_err();
            match &failure {
                ForwardRequestError::Transport(error) => {
                    assert!(error.url().is_none());
                    assert!(error.is_connect());
                }
                _ => panic!("expected transport failure"),
            }
            assert!(!format!("{failure:?}").contains(secret));
            let error = failure.into_app_error();
            assert!(!format!("{error}").contains(secret));
            assert!(!format!("{error:?}").contains(secret));
            let response = error.into_response();
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            assert!(!String::from_utf8_lossy(&body).contains(secret));
        }
    }

    #[test]
    fn legacy_provider_token_filter_matches_proxy_precedence() {
        assert_eq!(
            legacy_personal_provider_token_filter("user-id", "provider-id"),
            doc! {
                "user_id": "user-id",
                "provider_config_id": "provider-id",
                "status": { "$in": ["active", "expired", "refresh_failed"] },
            }
        );
    }

    fn assert_service_not_found<T>(result: AppResult<T>, context: &str) {
        match result {
            Err(AppError::NotFound(message)) => {
                assert_eq!(message, "Service not found", "{context}")
            }
            Err(error) => panic!("{context}: expected NotFound, got {error:?}"),
            Ok(_) => panic!("{context}: expected authorization denial"),
        }
    }

    fn disabled_platform_rate_limit() -> crate::mw::rate_limit::PlatformUserRateLimitPolicy {
        crate::mw::rate_limit::PlatformUserRateLimitPolicy::disabled()
    }

    fn test_execution_context() -> ProxyExecutionContext<'static> {
        ProxyExecutionContext::new(None, disabled_platform_rate_limit())
    }

    #[tokio::test]
    async fn server_chosen_master_credential_requires_public_valid_row() {
        let db = connect_test_database("proxy_master_credential_server_chosen").await;
        let Some(db) = db else {
            eprintln!("skipping server-chosen master credential test: no local MongoDB available");
            return;
        };

        let mut service = dummy_service();
        service.visibility = "private".to_string();
        service.service_category = "internal".to_string();
        service.auth_method = "bearer".to_string();
        service.requires_user_credential = false;
        service.credential_encrypted = vec![1, 2, 3];
        assert_service_not_found(
            authorize_master_credential_server_chosen(&db, &service).await,
            "private server-chosen rows must be rejected",
        );

        service.visibility = "public".to_string();
        service.proxy_operation_policy = Some(ProxyOperationPolicy { rules: vec![] });
        assert!(
            authorize_master_credential_server_chosen(&db, &service)
                .await
                .is_ok()
        );

        service.service_category = "connection".to_string();
        assert_service_not_found(
            authorize_master_credential_server_chosen(&db, &service).await,
            "server-chosen user-credential rows must be hidden",
        );
    }

    fn valid_master_service(policy: Option<ProxyOperationPolicy>) -> DownstreamService {
        let mut service = dummy_service();
        service.visibility = "public".to_string();
        service.service_category = "internal".to_string();
        service.auth_method = "bearer".to_string();
        service.requires_user_credential = false;
        service.credential_encrypted = vec![1, 2, 3];
        service.proxy_operation_policy = policy;
        service
    }

    #[tokio::test]
    async fn master_credential_without_policy_is_server_chosen_only() {
        let Some(db) = connect_test_database("proxy_master_credential_missing_policy").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let service = valid_master_service(None);
        let actor = EffectiveActor::from_user_id(uuid::Uuid::new_v4().to_string());

        assert!(
            authorize_master_credential_server_chosen(&db, &service)
                .await
                .is_ok(),
            "server-chosen rows without a policy must keep resolving"
        );
        // The actor-addressed deny ships disabled, so deploying changes no existing
        // behaviour: with the flag off a policy-less row still resolves.
        assert!(
            authorize_master_credential(&db, &service, &actor)
                .await
                .is_ok(),
            "with the flag unset, actor-addressed rows keep resolving"
        );
    }

    /// Both flag states, exercised on the pure form so no process-global env is
    /// mutated (cargo runs tests as threads; `set_var` would leak into others).
    #[test]
    fn actor_addressed_policy_gate_denies_only_when_required() {
        let service = valid_master_service(None);

        assert!(
            validate_actor_addressed_master_credential_policy_with(&service, false).is_ok(),
            "flag off: a policy-less row must resolve, so deploy is a no-op"
        );
        assert_service_not_found(
            validate_actor_addressed_master_credential_policy_with(&service, true),
            "flag on: a policy-less row must be refused on the actor path",
        );

        let policed = valid_master_service(Some(ProxyOperationPolicy { rules: vec![] }));
        assert!(
            validate_actor_addressed_master_credential_policy_with(&policed, true).is_ok(),
            "flag on: a row carrying a policy resolves here; empty rules deny at the operation layer"
        );
    }

    #[tokio::test]
    async fn master_credential_with_empty_policy_resolves() {
        let Some(db) = connect_test_database("proxy_master_credential_empty_policy").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let service = valid_master_service(Some(ProxyOperationPolicy { rules: vec![] }));
        let actor = EffectiveActor::from_user_id(uuid::Uuid::new_v4().to_string());

        assert!(
            authorize_master_credential(&db, &service, &actor)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn master_credential_with_policy_resolves() {
        let Some(db) = connect_test_database("proxy_master_credential_policy").await else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let service = valid_master_service(Some(ProxyOperationPolicy {
            rules: vec![crate::models::downstream_service::ProxyOperationRule {
                method: "GET".to_string(),
                path_template: "/health".to_string(),
                ..Default::default()
            }],
        }));
        let actor = EffectiveActor::from_user_id(uuid::Uuid::new_v4().to_string());

        assert!(
            authorize_master_credential(&db, &service, &actor)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn master_credential_authorization_covers_visibility_and_consent() {
        let Some(db) = connect_test_database("proxy_master_credential_authorization").await else {
            panic!("MongoDB is required for master credential authorization tests");
        };

        let actor_id = uuid::Uuid::new_v4().to_string();
        let app_id = uuid::Uuid::new_v4().to_string();
        let now = chrono::Utc::now();
        let oauth_client = crate::models::oauth_client::OauthClient {
            token_issuer: None,
            id: app_id.clone(),
            client_name: "master credential test app".to_string(),
            client_secret_hash: "hash".to_string(),
            redirect_uris: vec!["https://example.test/callback".to_string()],
            allowed_scopes: "openid".to_string(),
            scope_provenance: Default::default(),
            grant_types: "authorization_code".to_string(),
            client_type: "confidential".to_string(),
            is_active: true,
            delegation_scopes: String::new(),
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
            revocation_webhook_secret_encrypted: None,
            connection_webhook_url: None,
            connection_webhook_secret_encrypted: None,
            connection_webhook_key_id: None,
            secret_context_versions: Default::default(),
            connection_webhook_enabled: false,
            created_by: Some(actor_id.clone()),
            created_at: now,
            updated_at: now,
        };
        db.collection::<crate::models::oauth_client::OauthClient>(
            crate::models::oauth_client::COLLECTION_NAME,
        )
        .insert_one(&oauth_client)
        .await
        .expect("insert active OAuth client");

        let mut service = dummy_service();
        service.service_category = "internal".to_string();
        service.auth_method = "bearer".to_string();
        service.credential_encrypted = vec![1, 2, 3];
        let actor = EffectiveActor::from_user_id(actor_id.clone());

        assert!(
            authorize_master_credential(&db, &service, &actor)
                .await
                .is_ok(),
            "public credentialed row should be allowed"
        );

        service.visibility = "private".to_string();
        service.developer_app_ids = Some(vec![app_id.clone()]);
        assert_service_not_found(
            authorize_master_credential(&db, &service, &actor).await,
            "private row without consent must be denied",
        );

        let consent = crate::models::consent::Consent {
            revision: None,
            write_version: None,
            reviewed_redirect_hash: None,
            issuance_fence: None,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: actor_id.clone(),
            client_id: app_id.clone(),
            scopes: "openid".to_string(),
            allow_all_services: true,
            allowed_service_ids: None,
            granted_at: now,
            expires_at: None,
        };
        db.collection::<crate::models::consent::Consent>(crate::models::consent::COLLECTION_NAME)
            .insert_one(&consent)
            .await
            .expect("insert valid consent");
        assert!(
            authorize_master_credential(&db, &service, &actor)
                .await
                .is_ok(),
            "private row with valid consent should be allowed"
        );

        db.collection::<crate::models::consent::Consent>(crate::models::consent::COLLECTION_NAME)
            .update_one(
                doc! { "_id": &consent.id },
                doc! { "$set": { "expires_at": bson::DateTime::from_chrono(now - chrono::Duration::minutes(1)) } },
            )
            .await
            .expect("expire consent");
        assert_service_not_found(
            authorize_master_credential(&db, &service, &actor).await,
            "expired consent must be denied",
        );

        db.collection::<crate::models::consent::Consent>(crate::models::consent::COLLECTION_NAME)
            .delete_one(doc! { "_id": &consent.id })
            .await
            .expect("revoke consent");
        assert_service_not_found(
            authorize_master_credential(&db, &service, &actor).await,
            "revoked consent must be denied",
        );

        service.developer_app_ids = None;
        assert_service_not_found(
            authorize_master_credential(&db, &service, &actor).await,
            "private row without app ids must be denied",
        );
        service.developer_app_ids = Some(Vec::new());
        assert_service_not_found(
            authorize_master_credential(&db, &service, &actor).await,
            "private row with empty app ids must be denied",
        );
    }

    #[tokio::test]
    async fn master_credential_authorization_is_independent_of_limiter() {
        let Some(db) = connect_test_database("proxy_master_credential_uninitialized_limiter").await
        else {
            eprintln!("skipping: no MongoDB");
            return;
        };
        let service = valid_master_service(Some(ProxyOperationPolicy { rules: vec![] }));
        let actor = EffectiveActor::from_user_id(uuid::Uuid::new_v4().to_string());

        for _ in 0..3 {
            assert!(
                authorize_master_credential(&db, &service, &actor)
                    .await
                    .is_ok()
            );
        }
    }

    #[tokio::test]
    async fn assistant_shaped_server_target_without_credential_resolves() {
        let Some(db) = connect_test_database("proxy_assistant_no_master_credential").await else {
            panic!("MongoDB is required for assistant target regression test");
        };
        let mut service = dummy_service();
        service.service_category = "internal".to_string();
        service.auth_method = "none".to_string();
        service.visibility = "private".to_string();
        service.inject_delegation_token = true;
        service.credential_encrypted = Vec::new();

        assert!(
            !master_credential_required(&service),
            "no-auth assistant rows must not require a catalog credential"
        );

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .expect("insert assistant-shaped service");
        let target = resolve_admin_proxy_target(&db, &test_encryption_keys(), &service.id)
            .await
            .expect("delegation-only assistant row should resolve");
        assert!(target.credential.is_empty());
        assert!(target.service.inject_delegation_token);

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .update_one(
                doc! { "_id": &service.id },
                doc! { "$set": { "auth_method": "bearer" } },
            )
            .await
            .expect("make assistant row credential-bearing");
        let rejected = resolve_admin_proxy_target(&db, &test_encryption_keys(), &service.id).await;
        assert!(
            rejected.is_err(),
            "credential-bearing assistant rows without a credential must reach the gate"
        );
    }

    #[tokio::test]
    async fn catalog_headers_follow_the_resolved_connection_destination() {
        let db = connect_test_database("catalog_header_destination")
            .await
            .unwrap();
        let mut catalog = dummy_service();
        catalog.base_url = "https://catalog.example.test/v1".into();
        catalog.default_request_headers = Some(
            serde_json::from_value(serde_json::json!([
                {"name":"X-Catalog", "value":"catalog"}
            ]))
            .unwrap(),
        );
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();
        let owner = uuid::Uuid::new_v4().to_string();
        let keys = test_encryption_keys();
        let nodes = Arc::new(NodeWsManager::new(30, 100));
        for (idx, (url, expected)) in [
            (catalog.base_url.as_str(), true),
            ("https://endpoint.example.test/v1", false),
            ("https://catalog.example.test/another-service", false),
        ]
        .into_iter()
        .enumerate()
        {
            for node in [None, Some("node")] {
                let id = format!("instance-{idx}-{}", node.unwrap_or("direct"));
                let endpoint = test_user_endpoint(&id, &owner, &id, url, None, Some(&catalog.id));
                let mut instance =
                    test_user_service(&id, &owner, &id, &id, Some(&catalog.id), node);
                instance.default_request_headers = Some(
                    serde_json::from_value(serde_json::json!([
                        {"name":"X-Instance", "value":"instance"}
                    ]))
                    .unwrap(),
                );
                db.collection::<UserEndpoint>(USER_ENDPOINTS)
                    .insert_one(endpoint)
                    .await
                    .unwrap();
                db.collection::<UserService>(USER_SERVICES)
                    .insert_one(instance)
                    .await
                    .unwrap();
                let target = Box::pin(resolve_proxy_target_from_user_service(
                    &db,
                    &keys,
                    &nodes,
                    &owner,
                    Some(&id),
                    None,
                    test_execution_context(),
                ))
                .await
                .unwrap()
                .unwrap()
                .target;
                assert_eq!(target.base_url, url);
                let headers = build_effective_outbound_headers(&target, vec![], &[], &[], &[]);
                assert_eq!(
                    headers
                        .iter()
                        .any(|(name, _)| name.eq_ignore_ascii_case("X-Catalog")),
                    expected
                );
                assert!(
                    headers
                        .iter()
                        .any(|(name, _)| name.eq_ignore_ascii_case("X-Instance"))
                );
                let handshake = crate::handlers::proxy::build_downstream_ws_request(
                    &url.replacen("https:", "wss:", 1),
                    &target,
                    &[],
                    &[],
                    &[],
                    None,
                )
                .unwrap();
                assert_eq!(handshake.headers().contains_key("x-catalog"), expected);
                assert!(handshake.headers().contains_key("x-instance"));
                assert_eq!(target.user_service_default_headers[0].name, "X-Instance");
            }
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn catalog_defaults_follow_authorized_operation_targets() {
        let mut service = dummy_service();
        service.base_url = "https://catalog.example.test".into();
        service
            .destination_targets
            .insert("editor".into(), "https://editor.example.test".into());
        service.default_request_headers = Some(
            serde_json::from_value(serde_json::json!([
                {"name":"X-Catalog","value":"version"}
            ]))
            .unwrap(),
        );
        let mut target = make_proxy_target("https://endpoint.example.test".into());
        target.catalog_default_headers =
            CatalogHeaders::load(Some(&test_encryption_keys()), &service)
                .await
                .unwrap();
        assert!(target.catalog_headers().is_empty());
        target.target_id = Some("editor".into());
        assert!(target.catalog_headers().is_empty());
        target.base_url = service.destination_targets["editor"].clone();
        assert_eq!(target.catalog_headers().len(), 1);
        target.target_id = None;
        assert!(target.catalog_headers().is_empty());
    }

    #[tokio::test]
    async fn delegated_identity_does_not_suppress_master_credential_across_resolvers() {
        let Some(db) = connect_test_database("proxy_master_credential_with_delegation").await
        else {
            panic!("MongoDB is required for master credential resolver regression test");
        };

        let user_id = uuid::Uuid::new_v4().to_string();
        let mut service = dummy_service();
        service.id = uuid::Uuid::new_v4().to_string();
        service.slug = format!("master-credential-{}", service.id);
        service.service_category = "internal".to_string();
        service.auth_method = "bearer".to_string();
        service.auth_key_name = "Authorization".to_string();
        service.requires_user_credential = false;
        service.inject_delegation_token = true;
        service.visibility = "public".to_string();
        service.provider_config_id = None;
        service.credential_encrypted = crate::services::catalog_credential_record_service::encrypt(
            &fixtures::staged_keys(),
            &service.id,
            crate::services::catalog_credential_record_service::owner(&service).unwrap(),
            b"catalog-secret",
        )
        .await
        .unwrap();

        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .expect("insert delegated master-credential service");

        assert!(master_credential_required(&service));

        let keys = test_encryption_keys();
        let server_target = resolve_admin_proxy_target(&db, &keys, &service.id)
            .await
            .expect("server-chosen resolver should retain the master credential");
        assert_eq!(server_target.credential.as_str(), "catalog-secret");
        assert!(server_target.service.inject_delegation_token);

        let strict_target = resolve_proxy_target(
            &db,
            &keys,
            &user_id,
            &service.id,
            disabled_platform_rate_limit(),
        )
        .await
        .expect("strict resolver should retain the master credential");
        assert_eq!(strict_target.credential.as_str(), "catalog-secret");
        assert!(strict_target.service.inject_delegation_token);

        let (lenient_target, has_credential) = resolve_proxy_target_lenient(
            &db,
            &keys,
            &user_id,
            &service.id,
            disabled_platform_rate_limit(),
        )
        .await
        .expect("lenient resolver should retain the master credential");
        assert!(has_credential);
        assert_eq!(lenient_target.credential.as_str(), "catalog-secret");
        assert!(lenient_target.service.inject_delegation_token);

        let endpoint_id = uuid::Uuid::new_v4().to_string();
        let user_service_id = uuid::Uuid::new_v4().to_string();
        let endpoint = test_user_endpoint(
            &endpoint_id,
            &user_id,
            "Delegated master endpoint",
            &service.base_url,
            None,
            Some(&service.id),
        );
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(endpoint)
            .await
            .expect("insert auto-provision endpoint");

        let mut user_service = test_user_service(
            &user_service_id,
            &user_id,
            &service.slug,
            &endpoint_id,
            Some(&service.id),
            None,
        );
        user_service.auth_method = service.auth_method.clone();
        user_service.auth_key_name = service.auth_key_name.clone();
        user_service.inject_delegation_token = true;
        user_service.source = Some(AUTO_PROVISION_SOURCE.to_string());
        user_service.source_id = Some(format!("test:{user_service_id}"));
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(user_service)
            .await
            .expect("insert auto-provision user service");

        let auto_resolution = resolve_proxy_target_from_user_service(
            &db,
            &keys,
            &Arc::new(NodeWsManager::new(30, 100)),
            &user_id,
            Some(&service.slug),
            None,
            test_execution_context(),
        )
        .await
        .expect("auto-provision resolver should succeed")
        .expect("auto-provision user service should resolve");
        assert_eq!(auto_resolution.target.credential.as_str(), "catalog-secret");
        assert!(auto_resolution.target.service.inject_delegation_token);
        assert!(auto_resolution.master_credential);
    }

    #[allow(clippy::too_many_arguments)]
    async fn forward_request(
        _client: &Client,
        target: &ProxyTarget,
        method: reqwest::Method,
        path: &str,
        query: Option<&str>,
        headers: reqwest::header::HeaderMap,
        body: ProxyBody,
        identity_headers: Vec<(String, String)>,
        delegated_credentials: Vec<DelegatedCredential>,
        caller_token: Option<&str>,
        token_exchange_cache: &TokenExchangeCache,
        cloud_response_cache: &CloudResponseCache,
    ) -> AppResult<reqwest::Response> {
        super::forward_request(
            super::Redirects::SameOrigin,
            target,
            method,
            path,
            query,
            headers,
            body,
            identity_headers.into(),
            delegated_credentials,
            caller_token,
            token_exchange_cache,
            cloud_response_cache,
            crate::services::billing::route_inventory::enforce_billing_egress_classification(
                Some(
                    crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                        crate::services::billing::BillingIngress::Proxy,
                    ),
                ),
                crate::services::billing::BillingIngress::Proxy,
            )
            .expect("test forwarding policy must be valid"),
        )
        .await
    }

    #[tokio::test]
    async fn catalog_endpoint_matching_proxy_snapshots_add_zero_commands() {
        use mongodb::event::{EventHandler, command::CommandEvent};
        let commands = Arc::new(Mutex::new(Vec::new()));
        let observed = commands.clone();
        let handler = EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event {
                let collection = event.command.get_str(&event.command_name).unwrap_or("");
                observed
                    .lock()
                    .unwrap()
                    .push((event.command_name.clone(), collection.to_owned()));
            }
        });
        let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
            "catalog_endpoint_proxy_budget",
            handler,
        )
        .await;
        let mut catalog = crate::test_utils::test_auto_connected_catalog_service();
        catalog.provider_config_id = Some("not-loaded-for-matching-snapshots".into());
        catalog.openapi_spec_url = Some("https://example.com/openapi.json".into());
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();
        let mut connection = test_user_service(
            "connection",
            "owner",
            "alias",
            "endpoint",
            Some(&catalog.id),
            None,
        );
        connection.source = Some(AUTO_PROVISION_SOURCE.into());
        let endpoint = test_user_endpoint(
            "endpoint",
            "owner",
            "Catalog",
            &catalog.base_url,
            catalog.openapi_spec_url.as_deref(),
            Some(&catalog.id),
        );
        // The legacy projection performs one catalog read. Compare every
        // command, including potential writes, with the real matching path.
        commands.lock().unwrap().clear();
        load_catalog_proxy_authorization_for_user_service(&db, &connection, None)
            .await
            .unwrap();
        let baseline = commands.lock().unwrap().clone();
        assert_eq!(baseline, vec![("find".into(), DOWNSTREAM_SERVICES.into())]);
        commands.lock().unwrap().clear();
        load_catalog_proxy_authorization_for_user_service(&db, &connection, Some(&endpoint))
            .await
            .unwrap();
        assert_eq!(
            *commands.lock().unwrap(),
            baseline,
            "matching auto connection adds zero commands"
        );
        for spec_only in [false, true] {
            let mut changed = endpoint.clone();
            if spec_only {
                changed.openapi_spec_url = None;
            } else {
                changed.url = "https://old.example".into();
            }
            commands.lock().unwrap().clear();
            load_catalog_proxy_authorization_for_user_service(&db, &connection, Some(&changed))
                .await
                .unwrap();
            assert_eq!(
                *commands.lock().unwrap(),
                vec![
                    ("find".into(), DOWNSTREAM_SERVICES.into()),
                    ("find".into(), PROVIDER_CONFIGS.into())
                ]
            );
        }
        // LLM/platform-key resolution already uses the live catalog and owns
        // provider authorization. Neither matching nor stale snapshots add a
        // second provider lookup at this projection seam.
        connection.auth_method = "bearer".into();
        for matching in [true, false] {
            let mut endpoint = endpoint.clone();
            if !matching {
                endpoint.url = "https://old.example".into();
            }
            commands.lock().unwrap().clear();
            let result = load_catalog_proxy_authorization_for_user_service(
                &db,
                &connection,
                Some(&endpoint),
            )
            .await
            .unwrap();
            assert!(result.managed_target.is_none());
            assert_eq!(*commands.lock().unwrap(), baseline);
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn catalog_metering_keeps_protocol_identity_for_renamed_user_service() {
        let Some(db) = connect_test_database("proxy_catalog_protocol_identity").await else {
            eprintln!("skipping catalog protocol identity test: no local MongoDB available");
            return;
        };

        let catalog_id = uuid::Uuid::new_v4().to_string();
        let mut catalog_service = dummy_service();
        catalog_service.id = catalog_id.clone();
        catalog_service.slug = "llm-openai".to_string();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(catalog_service)
            .await
            .unwrap();

        let user_service = test_user_service(
            &uuid::Uuid::new_v4().to_string(),
            &uuid::Uuid::new_v4().to_string(),
            "llm-openai-2",
            &uuid::Uuid::new_v4().to_string(),
            Some(&catalog_id),
            None,
        );
        let catalog_service_slug =
            load_catalog_proxy_authorization_for_user_service(&db, &user_service, None)
                .await
                .unwrap()
                .catalog_slug;

        assert_eq!(catalog_service_slug.as_deref(), Some("llm-openai"));
        assert_ne!(user_service.slug, catalog_service_slug.unwrap());
    }

    #[tokio::test]
    async fn catalog_dispatch_resolution_distinguishes_custom_alias_missing_and_unreadable_catalogs()
     {
        let db =
            crate::test_utils::connect_transaction_test_database("catalog_dispatch_resolution")
                .await;
        let keys = crate::test_utils::test_encryption_keys();
        let nodes = Arc::new(NodeWsManager::new(30, 100));
        let owner = uuid::Uuid::new_v4().to_string();
        db.collection(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &owner,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let vendor = wiremock::MockServer::start().await;
        let id = uuid::Uuid::new_v4().to_string();
        let endpoint_id = uuid::Uuid::new_v4().to_string();
        let endpoint =
            test_user_endpoint(&endpoint_id, &owner, "Custom", &vendor.uri(), None, None);
        db.collection(USER_ENDPOINTS)
            .insert_one(endpoint)
            .await
            .unwrap();
        let connection = test_user_service(&id, &owner, "my-worker", &endpoint_id, None, None);
        db.collection(USER_SERVICES)
            .insert_one(connection)
            .await
            .unwrap();
        let resolve = || {
            resolve_proxy_target_from_user_service(
                &db,
                &keys,
                &nodes,
                &owner,
                Some("my-worker"),
                None,
                test_execution_context(),
            )
        };
        let custom = resolve().await.unwrap().unwrap();
        assert!(custom.target.catalog_slug.is_none());
        assert!(custom.catalog_service_slug.is_none());
        let mut catalog = dummy_service();
        catalog.slug = "cma".into();
        catalog.base_url = vendor.uri();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();
        db.collection::<mongodb::bson::Document>(USER_SERVICES)
            .update_one(
                doc! {"_id":&id},
                doc! {"$set":{"catalog_service_id":&catalog.id}},
            )
            .await
            .unwrap();
        let resolved = resolve().await.unwrap().unwrap();
        assert_eq!(resolved.target.service.slug, "my-worker");
        assert_eq!(resolved.target.service.id, catalog.id);
        assert_eq!(resolved.target.catalog_slug.as_deref(), Some("cma"));
        assert_eq!(resolved.catalog_service_slug, resolved.target.catalog_slug);
        assert!(matches!(
            forward_request(
                &Client::new(),
                &resolved.target,
                reqwest::Method::GET,
                "/status",
                None,
                reqwest::header::HeaderMap::new(),
                ProxyBody::Buffered(None),
                vec![],
                vec![],
                None,
                &empty_token_cache(),
                &empty_response_cache()
            )
            .await,
            Err(AppError::Forbidden(_))
        ));
        // Only the catalog record becomes unreadable; owner/connection/endpoint
        // lookups continue to work. Deserialization failure must not downgrade.
        db.collection::<mongodb::bson::Document>(DOWNSTREAM_SERVICES)
            .update_one(doc! {"_id":&catalog.id}, doc! {"$set":{"slug":42}})
            .await
            .unwrap();
        assert!(resolve().await.is_err());
        assert!(
            db.collection::<mongodb::bson::Document>(USER_SERVICES)
                .find_one(doc! {"_id":&id})
                .await
                .unwrap()
                .is_some()
        );
        db.collection::<mongodb::bson::Document>(DOWNSTREAM_SERVICES)
            .delete_one(doc! {"_id":&catalog.id})
            .await
            .unwrap();
        assert!(resolve().await.is_err());
        assert!(vendor.received_requests().await.unwrap().is_empty());
        db.drop().await.unwrap();
    }

    // ---- forward header allowlist tests (NyxID#161) ----

    #[test]
    fn overridable_defaults_admit_caller_headers_without_opening_reserved_names() {
        let mut headers = http::HeaderMap::new();
        for name in [
            "acme-version",
            "custom-version",
            "locked-version",
            "unconfigured-version",
            "authorization",
            "host",
            "x-nyxid-user-id",
            "connection",
        ] {
            headers.insert(
                http::HeaderName::from_static(name),
                "caller".parse().unwrap(),
            );
        }
        let make_default = |name: &str, overridable| DefaultRequestHeader {
            name: name.into(),
            value: "default".to_owned().into(),
            overridable,
            sensitive: false,
        };
        let catalog = vec![
            make_default("Acme-Version", true),
            make_default("locked-version", false),
            make_default("Authorization", true),
            make_default("Host", true),
            make_default("X-NyxID-User-Id", true),
            make_default("Connection", true),
        ];
        let user = vec![make_default("Custom-Version", true)];
        let forwarded = collect_forward_headers_with_defaults(&headers, &[&catalog, &user]);
        assert_eq!(forwarded.len(), 2);
        for name in ["acme-version", "custom-version"] {
            assert!(forwarded.contains(&(name.into(), "caller".into())));
        }
        assert!(collect_forward_headers(&headers).is_empty());
    }

    #[test]
    fn forward_allowlist_accepts_explicit_entries() {
        assert!(is_allowed_forward_header("content-type"));
        assert!(is_allowed_forward_header("user-agent"));
        assert!(is_allowed_forward_header("range"));
        assert!(is_allowed_forward_header("idempotency-key"));
        assert!(is_allowed_forward_header("x-trace-id"));
        assert!(is_allowed_forward_header("traceparent"));
        assert!(is_allowed_forward_header("tracestate"));
        assert!(is_allowed_forward_header("last-event-id"));
        assert!(is_allowed_forward_header("prefer"));
    }

    #[test]
    fn linkedin_version_headers_are_forwarded() {
        let mut headers = http::HeaderMap::new();
        headers.insert("LinkedIn-Version", "202609".parse().unwrap());
        headers.insert("X-Restli-Protocol-Version", "2.0.0".parse().unwrap());

        let forwarded = collect_forward_headers(&headers);
        for (name, value) in [
            ("linkedin-version", "202609"),
            ("x-restli-protocol-version", "2.0.0"),
        ] {
            assert!(forwarded.iter().any(|(actual_name, actual_value)| {
                actual_name.eq_ignore_ascii_case(name) && actual_value == value
            }));
        }
    }

    #[test]
    fn valid_w3c_trace_context_and_async_metadata_are_forwarded_unchanged() {
        let mut headers = http::HeaderMap::new();
        headers.insert(
            "traceparent",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
                .parse()
                .unwrap(),
        );
        headers.insert("tracestate", "vendor=value,other=one".parse().unwrap());
        headers.insert("idempotency-key", "opaque-recovery-key".parse().unwrap());
        headers.insert("last-event-id", "event-42".parse().unwrap());
        headers.insert("prefer", "respond-async".parse().unwrap());
        headers.insert("baggage", "secret=value".parse().unwrap());

        let forwarded = collect_forward_headers(&headers);
        for (name, value) in [
            (
                "traceparent",
                "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            ),
            ("tracestate", "vendor=value,other=one"),
            ("idempotency-key", "opaque-recovery-key"),
            ("last-event-id", "event-42"),
            ("prefer", "respond-async"),
        ] {
            assert!(forwarded.iter().any(|(actual_name, actual_value)| {
                actual_name.eq_ignore_ascii_case(name) && actual_value == value
            }));
        }
        assert!(
            !forwarded
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("baggage"))
        );
    }

    #[test]
    fn invalid_traceparent_drops_the_complete_w3c_context_only() {
        let mut headers = http::HeaderMap::new();
        headers.insert(
            "traceparent",
            "00-00000000000000000000000000000000-00f067aa0ba902b7-01"
                .parse()
                .unwrap(),
        );
        headers.insert("tracestate", "vendor=value".parse().unwrap());
        headers.insert("idempotency-key", "still-forwarded".parse().unwrap());

        let forwarded = collect_forward_headers(&headers);
        assert!(!forwarded.iter().any(|(name, _)| {
            name.eq_ignore_ascii_case("traceparent") || name.eq_ignore_ascii_case("tracestate")
        }));
        assert!(forwarded.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("idempotency-key") && value == "still-forwarded"
        }));
    }

    #[test]
    fn invalid_tracestate_is_dropped_without_discarding_valid_traceparent() {
        let mut headers = http::HeaderMap::new();
        headers.insert(
            "traceparent",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
                .parse()
                .unwrap(),
        );
        headers.insert(
            "tracestate",
            "vendor=value,vendor=duplicate".parse().unwrap(),
        );

        let forwarded = collect_forward_headers(&headers);
        assert!(
            forwarded
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("traceparent"))
        );
        assert!(
            !forwarded
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("tracestate"))
        );
    }

    #[test]
    fn w3c_future_versions_and_numeric_tenant_keys_follow_the_standard_grammar() {
        let mut headers = http::HeaderMap::new();
        headers.insert(
            "traceparent",
            "01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-a0-b"
                .parse()
                .unwrap(),
        );
        headers.insert("tracestate", "1tenant@vendor=value".parse().unwrap());

        let forwarded = collect_forward_headers(&headers);
        assert!(
            forwarded
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("traceparent"))
        );
        assert!(
            forwarded
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("tracestate"))
        );

        headers.insert(
            "traceparent",
            "01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01ZZ"
                .parse()
                .unwrap(),
        );
        let forwarded = collect_forward_headers(&headers);
        assert!(!forwarded.iter().any(|(name, _)| {
            name.eq_ignore_ascii_case("traceparent") || name.eq_ignore_ascii_case("tracestate")
        }));
    }

    #[test]
    fn non_ascii_tracestate_member_drops_the_complete_tracestate() {
        let mut headers = http::HeaderMap::new();
        headers.insert(
            "traceparent",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
                .parse()
                .unwrap(),
        );
        headers.append("tracestate", "vendor=value".parse().unwrap());
        headers.append(
            "tracestate",
            http::HeaderValue::from_bytes(&[0x80]).unwrap(),
        );

        let forwarded = collect_forward_headers(&headers);
        assert!(
            forwarded
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("traceparent"))
        );
        assert!(
            !forwarded
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("tracestate"))
        );
    }

    #[test]
    fn forward_allowlist_accepts_postgrest_request_headers() {
        for header in ["prefer", "accept-profile", "content-profile", "range-unit"] {
            assert!(
                is_allowed_forward_header(header),
                "PostgREST request header must be forwarded: {header}"
            );
        }
    }

    #[test]
    fn forward_allowlist_accepts_work_lease_headers() {
        for header in ["acting-as", "acting-run", "fencing-token"] {
            assert!(is_allowed_forward_header(header), "{header}");
        }
    }

    #[test]
    fn forward_allowlist_accepts_openclaw_scopes_header() {
        // NyxID#161: the raw header name was dropped by the proxy because
        // the allowlist did not include it.
        assert!(
            is_allowed_forward_header("x-openclaw-scopes"),
            "x-openclaw-scopes must pass the direct-proxy allowlist (NyxID#161)",
        );
    }

    #[test]
    fn forward_allowlist_accepts_future_openclaw_prefixed_headers() {
        assert!(is_allowed_forward_header("x-openclaw-tenant"));
        assert!(is_allowed_forward_header("x-openclaw-trace-id"));
        assert!(is_allowed_forward_header("x-openclaw-"));
    }

    #[test]
    fn forward_allowlist_accepts_openrouter_attribution_headers() {
        // A client that attributes itself to OpenRouter must keep its own
        // ranking credit; the seeded llm-openrouter defaults only fill the
        // gap (they are overridable).
        assert!(is_allowed_forward_header("http-referer"));
        assert!(is_allowed_forward_header("x-title"));
        assert!(is_allowed_forward_header("x-openrouter-title"));
        assert!(is_allowed_forward_header("x-openrouter-categories"));
    }

    #[test]
    fn forward_allowlist_rejects_sensitive_and_unrelated_headers() {
        // Guard: the prefix rule must not broaden leakage of NyxID or
        // infrastructure headers.
        assert!(!is_allowed_forward_header("authorization"));
        assert!(!is_allowed_forward_header("cookie"));
        assert!(!is_allowed_forward_header("x-nyxid-internal"));
        assert!(!is_allowed_forward_header("x-forwarded-for"));
        assert!(!is_allowed_forward_header("host"));
        assert!(!is_allowed_forward_header("content-length"));
        assert!(!is_allowed_forward_header("connection"));
        // Standard browser `Referer` stays blocked — only OpenRouter's
        // deliberate `HTTP-Referer` spelling passes.
        assert!(!is_allowed_forward_header("referer"));
    }

    #[derive(Debug)]
    struct CapturedRequest {
        path: String,
        query: Option<String>,
        content_type: Option<String>,
        authorization: Option<String>,
        idempotency_key: Option<String>,
        trace_id: Option<String>,
        traceparent: Option<String>,
        tracestate: Option<String>,
        last_event_id: Option<String>,
        prefer: Option<String>,
        user_agent: Option<String>,
        body: Vec<u8>,
    }

    #[derive(Clone, Default)]
    struct FakeAsyncService {
        operations: Arc<Mutex<HashMap<String, String>>>,
        submit_count: Arc<AtomicUsize>,
        complete: Arc<AtomicBool>,
    }

    async fn fake_async_submit(
        State(state): State<FakeAsyncService>,
        headers: HeaderMap,
    ) -> Response {
        state.submit_count.fetch_add(1, Ordering::Relaxed);
        let key = headers
            .get("idempotency-key")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("missing");
        let operation_id = {
            let mut operations = state.operations.lock().expect("operation lock");
            let next_id = format!("op-{}", operations.len() + 1);
            operations.entry(key.to_string()).or_insert(next_id).clone()
        };
        let mut response = (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({ "operation_id": operation_id })),
        )
            .into_response();
        response.headers_mut().insert(
            "location",
            format!("executions/{operation_id}").parse().unwrap(),
        );
        response
            .headers_mut()
            .insert("retry-after", "1".parse().unwrap());
        response
    }

    async fn fake_async_status(
        State(state): State<FakeAsyncService>,
        Path(operation_id): Path<String>,
    ) -> Response {
        let exists = state
            .operations
            .lock()
            .expect("operation lock")
            .values()
            .any(|stored| stored == &operation_id);
        if !exists {
            return StatusCode::NOT_FOUND.into_response();
        }
        Json(serde_json::json!({
            "operation_id": operation_id,
            "status": if state.complete.load(Ordering::Relaxed) {
                "completed"
            } else {
                "running"
            }
        }))
        .into_response()
    }

    async fn fake_async_result(
        State(state): State<FakeAsyncService>,
        Path(operation_id): Path<String>,
    ) -> Response {
        if !state.complete.load(Ordering::Relaxed) {
            return StatusCode::CONFLICT.into_response();
        }
        Json(serde_json::json!({
            "operation_id": operation_id,
            "result": "done"
        }))
        .into_response()
    }

    async fn call_fake_async_service(
        base_url: &str,
        method: reqwest::Method,
        path: &str,
        headers: reqwest::header::HeaderMap,
    ) -> reqwest::Response {
        forward_request(
            &Client::new(),
            &make_proxy_target(base_url.to_string()),
            method,
            path,
            None,
            headers,
            ProxyBody::Buffered(Some(Bytes::from_static(b"{}"))),
            vec![],
            vec![],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .expect("fake async exchange should succeed")
    }

    async fn capture_request(
        State(sender): State<mpsc::UnboundedSender<CapturedRequest>>,
        uri: Uri,
        headers: HeaderMap,
        body: Bytes,
    ) -> StatusCode {
        let _ = sender.send(CapturedRequest {
            path: uri.path().to_string(),
            query: uri.query().map(ToString::to_string),
            content_type: headers
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(ToString::to_string),
            authorization: headers
                .get(reqwest::header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .map(ToString::to_string),
            idempotency_key: headers
                .get("idempotency-key")
                .and_then(|value| value.to_str().ok())
                .map(ToString::to_string),
            trace_id: headers
                .get("x-trace-id")
                .and_then(|value| value.to_str().ok())
                .map(ToString::to_string),
            traceparent: headers
                .get("traceparent")
                .and_then(|value| value.to_str().ok())
                .map(ToString::to_string),
            tracestate: headers
                .get("tracestate")
                .and_then(|value| value.to_str().ok())
                .map(ToString::to_string),
            last_event_id: headers
                .get("last-event-id")
                .and_then(|value| value.to_str().ok())
                .map(ToString::to_string),
            prefer: headers
                .get("prefer")
                .and_then(|value| value.to_str().ok())
                .map(ToString::to_string),
            user_agent: headers
                .get(reqwest::header::USER_AGENT)
                .and_then(|value| value.to_str().ok())
                .map(ToString::to_string),
            body: body.to_vec(),
        });

        StatusCode::OK
    }

    /// Fresh empty token exchange cache for tests that don't exercise
    /// `token_exchange`. Dedicated tests for the cache itself live in
    /// `provider_token_exchange_service::tests`.
    fn empty_token_cache() -> TokenExchangeCache {
        TokenExchangeCache::new()
    }

    fn empty_response_cache() -> CloudResponseCache {
        // TTL=0 disables storage; tests covering cacheable paths
        // construct a separate instance with a real TTL.
        CloudResponseCache::new(0)
    }

    #[tokio::test]
    async fn caller_bearer_authority_follows_destination_ownership() {
        let db =
            crate::test_utils::connect_transaction_test_database("caller_bearer_authority").await;
        let person = uuid::Uuid::new_v4().to_string();
        let org = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_many([
                test_user(&person, UserType::Person),
                test_user(&org, UserType::Org),
            ])
            .await
            .unwrap();
        db.collection::<OrgMembership>(ORG_MEMBERSHIPS)
            .insert_one(test_membership(&org, &person, OrgRole::Member, None))
            .await
            .unwrap();
        let endpoint = test_user_endpoint(
            "endpoint",
            &org,
            "Service",
            "https://service.example.test",
            None,
            None,
        );
        let mut service =
            test_user_service("connection", &org, "service", &endpoint.id, None, None);
        service.forward_access_token = true;
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(endpoint)
            .await
            .unwrap();
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(&service)
            .await
            .unwrap();
        for (actor, expected) in [(&org, true), (&person, false)] {
            let resolution = resolve_proxy_target_by_user_service_id(
                &db,
                &test_encryption_keys(),
                actor,
                &service.id,
                None,
                None,
                test_execution_context(),
            )
            .await
            .unwrap()
            .unwrap();
            let authority = admit_caller_bearer(
                &db,
                actor,
                Some(&service.id),
                &resolution.target,
                None,
                Some("fixture"),
                &[],
            )
            .await;
            if !expected {
                assert!(matches!(authority, Err(AppError::Forbidden(_))));
                continue;
            }
            let admitted = authority.unwrap();
            let route = super::super::node_routing_service::NodeRoute {
                node_id: "primary".into(),
                fallback_node_ids: vec!["fallback".into()],
            };
            let nodes =
                db.collection::<mongodb::bson::Document>(crate::models::node::COLLECTION_NAME);
            nodes
                .insert_many([
                    doc! {"_id": "primary", "user_id": actor, "is_active": true},
                    doc! {"_id": "fallback", "user_id": &person, "is_active": true},
                ])
                .await
                .unwrap();
            assert!(matches!(
                admit_caller_bearer(
                    &db,
                    actor,
                    Some(&service.id),
                    &resolution.target,
                    Some(&route),
                    Some("fixture"),
                    &[]
                )
                .await,
                Err(AppError::Forbidden(_))
            ));
            nodes
                .update_one(doc! {"_id": "fallback"}, doc! {"$set": {"user_id": actor}})
                .await
                .unwrap();
            assert_eq!(
                admit_caller_bearer(
                    &db,
                    actor,
                    Some(&service.id),
                    &resolution.target,
                    Some(&route),
                    Some("fixture"),
                    &[]
                )
                .await
                .unwrap(),
                admitted
            );
            let ws = crate::handlers::proxy::build_downstream_ws_request(
                "wss://service.example.test/",
                &resolution.target,
                &[],
                &[],
                &[],
                admitted,
            )
            .unwrap();
            assert_eq!(ws.headers().contains_key("authorization"), expected);
            let node = prepare_node_request(
                &resolution.target,
                "/",
                None,
                vec![],
                &[],
                &[],
                admitted,
                &[],
            )
            .unwrap();
            assert_eq!(
                node.headers
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case("authorization")),
                expected
            );
        }
    }

    #[tokio::test]
    async fn chrono_sandbox_personal_connection_retains_owner_forwarding() {
        let db =
            crate::test_utils::connect_transaction_test_database("personal_sandbox_forward").await;
        let owner = uuid::Uuid::new_v4().to_string();
        let mut catalog = dummy_service();
        catalog.slug = "chrono-sandbox".into();
        catalog.auth_method = "none".into();
        catalog.requires_user_credential = false;
        catalog.forward_access_token = false;
        let endpoint = test_user_endpoint(
            "endpoint",
            &owner,
            "Sandbox",
            &catalog.base_url,
            None,
            Some(&catalog.id),
        );
        let mut service = test_user_service(
            "connection",
            &owner,
            &catalog.slug,
            &endpoint.id,
            Some(&catalog.id),
            None,
        );
        service.forward_access_token = true;
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(catalog)
            .await
            .unwrap();
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(endpoint)
            .await
            .unwrap();
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(&service)
            .await
            .unwrap();
        let target = read_connection_authority(&db, &owner, &service.id)
            .await
            .unwrap()
            .unwrap()
            .target;
        assert_eq!(
            admit_caller_bearer(
                &db,
                &owner,
                Some(&service.id),
                &target,
                None,
                Some("fixture"),
                &[],
            )
            .await
            .unwrap(),
            Some("fixture")
        );
    }

    #[tokio::test]
    async fn admin_catalog_destination_retains_caller_bearer_authority() {
        let db =
            crate::test_utils::connect_transaction_test_database("catalog_bearer_authority").await;
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();
        let creator = test_user(&uuid::Uuid::new_v4().to_string(), UserType::Person);
        let mut catalog = dummy_service();
        catalog.created_by.clone_from(&creator.id);
        catalog.slug = "assistant-fixture".into();
        catalog.auth_method = "none".into();
        catalog.service_category = "internal".into();
        catalog.requires_user_credential = false;
        catalog.identity_propagation_mode = "jwt".into();
        catalog.forward_access_token = true;
        db.collection::<User>(USERS)
            .insert_one(creator)
            .await
            .unwrap();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();
        crate::test_utils::init_test_audit_chain_hmac_key();
        let approved = super::super::caller_token_approval::bootstrap(
            &db,
            crate::services::audit_service::audit_chain_hmac_key().unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(approved, [(catalog.id.clone(), catalog.slug.clone())]);
        let target = resolve_proxy_target(
            &db,
            &test_encryption_keys(),
            &uuid::Uuid::new_v4().to_string(),
            &catalog.id,
            disabled_platform_rate_limit(),
        )
        .await
        .unwrap();
        assert_eq!(
            admit_caller_bearer(&db, "caller", None, &target, None, Some("fixture"), &[])
                .await
                .unwrap(),
            Some("fixture")
        );
        assert_eq!(target.base_url, catalog.base_url);
        let platform =
            crate::services::assistant_service::resolve_admin_service_by_slug(&db, &catalog.slug)
                .await
                .unwrap();
        let keys = test_encryption_keys();
        let mut assistant = resolve_admin_proxy_target(&db, &keys, &platform.id)
            .await
            .unwrap();
        assert_eq!(
            admit_caller_bearer(&db, "caller", None, &assistant, None, Some("fixture"), &[])
                .await
                .unwrap(),
            Some("fixture")
        );
        assistant.base_url = "https://other.example.test".into();
        assert!(matches!(
            admit_caller_bearer(&db, "caller", None, &assistant, None, Some("fixture"), &[]).await,
            Err(AppError::Forbidden(_))
        ));

        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = crate::services::assistant_nyxagent::SERVICE_SLUG.into();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(catalog)
            .await
            .unwrap();
        assert!(
            crate::services::assistant_nyxagent::catalog_contract(&db, &keys)
                .await
                .unwrap()
                .valid()
        );
    }

    #[tokio::test]
    async fn org_inherited_role_scope_allows_and_denies_proxy_targets() {
        let Some(db) = connect_test_database("proxy_org_role_scope").await else {
            eprintln!("skipping proxy org role-scope integration test: no local MongoDB available");
            return;
        };

        let member_id = uuid::Uuid::new_v4().to_string();
        let org_id = uuid::Uuid::new_v4().to_string();
        let endpoint_a_id = uuid::Uuid::new_v4().to_string();
        let endpoint_c_id = uuid::Uuid::new_v4().to_string();
        let service_a_id = uuid::Uuid::new_v4().to_string();
        let service_c_id = uuid::Uuid::new_v4().to_string();

        db.collection::<User>(USERS)
            .insert_many([
                test_user(&member_id, UserType::Person),
                test_user(&org_id, UserType::Org),
            ])
            .await
            .unwrap();
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_many([
                test_user_endpoint(
                    &endpoint_a_id,
                    &org_id,
                    "Service A",
                    "https://a.example.test",
                    None,
                    None,
                ),
                test_user_endpoint(
                    &endpoint_c_id,
                    &org_id,
                    "Service C",
                    "https://c.example.test",
                    None,
                    None,
                ),
            ])
            .await
            .unwrap();
        db.collection::<crate::models::user_service::UserService>(USER_SERVICES)
            .insert_many([
                test_user_service(&service_a_id, &org_id, "svc-a", &endpoint_a_id, None, None),
                test_user_service(&service_c_id, &org_id, "svc-c", &endpoint_c_id, None, None),
            ])
            .await
            .unwrap();

        let mut membership = test_membership(&org_id, &member_id, OrgRole::Member, None);
        membership.scope_source = MemberScopeSource::Inherit;
        db.collection::<OrgMembership>(ORG_MEMBERSHIPS)
            .insert_one(membership.clone())
            .await
            .unwrap();
        crate::services::org_role_scope_service::set_scope(
            &db,
            &org_id,
            OrgRole::Member,
            Some(vec![service_a_id.clone()]),
            &member_id,
        )
        .await
        .unwrap();

        let node_manager = Arc::new(NodeWsManager::new(30, 100));
        let resolved = resolve_proxy_target_from_user_service(
            &db,
            &test_encryption_keys(),
            &node_manager,
            &member_id,
            Some("svc-a"),
            None,
            test_execution_context(),
        )
        .await
        .expect("service A should resolve")
        .expect("org service A resolution");
        assert_eq!(resolved.user_service_id, service_a_id);
        assert_eq!(
            resolved
                .org_routing
                .as_ref()
                .map(|r| r.org_user_id.as_str()),
            Some(org_id.as_str())
        );

        let denied = match resolve_proxy_target_from_user_service(
            &db,
            &test_encryption_keys(),
            &node_manager,
            &member_id,
            Some("svc-c"),
            None,
            test_execution_context(),
        )
        .await
        {
            Err(err) => err,
            Ok(_) => panic!("service C should be denied by inherited role scope"),
        };
        assert!(matches!(denied, AppError::OrgRoleInsufficient(_)));

        db.collection::<OrgMembership>(ORG_MEMBERSHIPS)
            .update_one(
                doc! { "_id": &membership.id },
                doc! {
                    "$set": {
                        "scope_source": "override",
                        "allowed_service_ids": Vec::<String>::new(),
                    }
                },
            )
            .await
            .unwrap();

        let denied = match resolve_proxy_target_from_user_service(
            &db,
            &test_encryption_keys(),
            &node_manager,
            &member_id,
            Some("svc-a"),
            None,
            test_execution_context(),
        )
        .await
        {
            Err(err) => err,
            Ok(_) => panic!("empty override should lock member out"),
        };
        assert!(matches!(denied, AppError::OrgRoleInsufficient(_)));
    }

    #[tokio::test]
    async fn org_admin_only_service_denies_member_and_allows_admin() {
        let Some(db) = connect_test_database("proxy_org_admin_only").await else {
            eprintln!("skipping proxy admin-only integration test: no local MongoDB available");
            return;
        };

        let member_id = uuid::Uuid::new_v4().to_string();
        let admin_id = uuid::Uuid::new_v4().to_string();
        let org_id = uuid::Uuid::new_v4().to_string();
        let endpoint_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();

        db.collection::<User>(USERS)
            .insert_many([
                test_user(&member_id, UserType::Person),
                test_user(&admin_id, UserType::Person),
                test_user(&org_id, UserType::Org),
            ])
            .await
            .unwrap();
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(test_user_endpoint(
                &endpoint_id,
                &org_id,
                "Admin Service",
                "https://admin.example.test",
                None,
                None,
            ))
            .await
            .unwrap();
        let mut service =
            test_user_service(&service_id, &org_id, "admin-svc", &endpoint_id, None, None);
        service.admin_only = true;
        db.collection::<crate::models::user_service::UserService>(USER_SERVICES)
            .insert_one(service)
            .await
            .unwrap();

        db.collection::<OrgMembership>(ORG_MEMBERSHIPS)
            .insert_many([
                test_membership(
                    &org_id,
                    &member_id,
                    OrgRole::Member,
                    Some(vec![service_id.clone()]),
                ),
                test_membership(&org_id, &admin_id, OrgRole::Admin, None),
            ])
            .await
            .unwrap();

        let node_manager = Arc::new(NodeWsManager::new(30, 100));
        let denied = match resolve_proxy_target_from_user_service(
            &db,
            &test_encryption_keys(),
            &node_manager,
            &member_id,
            Some("admin-svc"),
            None,
            test_execution_context(),
        )
        .await
        {
            Err(err) => err,
            Ok(_) => panic!("member should be denied by admin_only service policy"),
        };
        assert!(matches!(denied, AppError::OrgRoleInsufficient(_)));

        let denied_via_id = match resolve_proxy_target_by_user_service_id(
            &db,
            &test_encryption_keys(),
            &member_id,
            &service_id,
            Some("admin-svc"),
            None,
            test_execution_context(),
        )
        .await
        {
            Err(err) => err,
            Ok(_) => panic!("member should not bypass admin_only with _nyxid_via"),
        };
        assert!(matches!(denied_via_id, AppError::OrgRoleInsufficient(_)));

        let member_owner = find_effective_service_owner(&db, &member_id, Some("admin-svc"), None)
            .await
            .expect("member owner lookup should not error");
        assert!(member_owner.is_none());
        let member_hint = find_approval_resolution_hint(&db, &member_id, Some("admin-svc"), None)
            .await
            .expect("member approval hint should not error");
        assert!(member_hint.is_none());

        let resolved = resolve_proxy_target_from_user_service(
            &db,
            &test_encryption_keys(),
            &node_manager,
            &admin_id,
            Some("admin-svc"),
            None,
            test_execution_context(),
        )
        .await
        .expect("admin should resolve admin-only service")
        .expect("admin org service resolution");
        assert_eq!(resolved.user_service_id, service_id);
        assert_eq!(
            resolved
                .org_routing
                .as_ref()
                .map(|r| r.org_user_id.as_str()),
            Some(org_id.as_str())
        );

        db.collection::<crate::models::user_service::UserService>(USER_SERVICES)
            .update_one(
                doc! { "_id": &service_id },
                doc! { "$set": { "admin_only": false } },
            )
            .await
            .expect("disable admin-only policy");

        let member_resolved = resolve_proxy_target_from_user_service(
            &db,
            &test_encryption_keys(),
            &node_manager,
            &member_id,
            Some("admin-svc"),
            None,
            test_execution_context(),
        )
        .await
        .expect("member resolution should succeed after disabling admin-only")
        .expect("member should resolve the org service after disabling admin-only");
        assert_eq!(member_resolved.user_service_id, service_id);
    }

    // ---- agent credential override resolution (issue #788) ----
    //
    // `resolve_agent_credential_override` is the proxy hot-path entry point
    // for per-agent credential isolation. It has three branches:
    //   1. No binding for (api_key_id, user_service_id) -> returns None, so the
    //      proxy falls back to the service's own default credential.
    //   2. A binding exists -> the bound UserApiKey is fetched, decrypted, and
    //      its credential string is returned (the agent override).
    //   3. (Covered elsewhere) inactive / missing override credential errors.
    // This test exercises branches (1) and (2) end-to-end including the
    // envelope decryption step, which `agent_binding_service`'s binding-level
    // test does not reach.
    #[tokio::test]
    async fn resolve_agent_credential_override_falls_back_then_returns_override() {
        let Some(db) = connect_test_database("proxy_agent_override").await else {
            eprintln!("skipping agent override integration test: no local MongoDB available");
            return;
        };

        use crate::models::api_key::{ApiKey, COLLECTION_NAME as API_KEYS};

        let keys = test_encryption_keys();
        let user_id = uuid::Uuid::new_v4().to_string();
        let api_key_id = uuid::Uuid::new_v4().to_string();
        let user_service_id = uuid::Uuid::new_v4().to_string();
        let endpoint_id = uuid::Uuid::new_v4().to_string();
        let override_credential_id = uuid::Uuid::new_v4().to_string();
        let override_secret = "sk-agent-override-secret";

        // Seed the agent identity (ApiKey), the user service, and an external
        // credential whose secret is envelope-encrypted with the test keys.
        db.collection::<ApiKey>(API_KEYS)
            .insert_one(ApiKey {
                permission_policy_id: None,
                id: api_key_id.clone(),
                user_id: user_id.clone(),
                name: "coding-agent".to_string(),
                key_prefix: "nyxid_ag".to_string(),
                key_hash: "deadbeef".repeat(8),
                scopes: "proxy".to_string(),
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
                platform: Some("claude-code".to_string()),
                callback_url: None,
                purpose: Default::default(),
                scheduled_write_enabled: false,
            })
            .await
            .unwrap();
        db.collection::<crate::models::user_service::UserService>(USER_SERVICES)
            .insert_one(test_user_service(
                &user_service_id,
                &user_id,
                "svc-override",
                &endpoint_id,
                None,
                None,
            ))
            .await
            .unwrap();
        let encrypted = fixtures::key(
            &override_credential_id,
            &user_id,
            "credential_encrypted",
            override_secret.as_bytes(),
        )
        .await;
        db.collection::<UserApiKey>(USER_API_KEYS)
            .insert_one(UserApiKey {
                secret_context_versions: Default::default(),
                oauth_app_observation: None,
                credential_source: None,
                id: override_credential_id.clone(),
                user_id: user_id.clone(),
                label: "agent-specific-key".to_string(),
                credential_type: "api_key".to_string(),
                credential_encrypted: Some(encrypted),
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
                created_at: Utc::now(),
                updated_at: Utc::now(),
                credential_epoch: 1,
            })
            .await
            .unwrap();

        // Branch 1: no binding -> None (proxy uses the service default).
        let no_override = resolve_agent_credential_override(
            &db,
            &keys,
            &user_id,
            &api_key_id,
            &user_service_id,
            &make_proxy_target("https://example.com".into()),
            None,
        )
        .await
        .unwrap();
        assert!(
            no_override.is_none(),
            "with no binding the agent must fall back to the service default credential"
        );

        // Branch 2: bind the agent to the override credential, then resolve
        // must return the decrypted override secret.
        agent_binding_service::create_binding(
            &db,
            &user_id,
            &api_key_id,
            &user_service_id,
            &override_credential_id,
        )
        .await
        .unwrap();

        let override_value = resolve_agent_credential_override(
            &db,
            &keys,
            &user_id,
            &api_key_id,
            &user_service_id,
            &make_proxy_target("https://example.com".into()),
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            override_value.as_ref().map(|value| value.as_str()),
            Some(override_secret),
            "bound agent must receive the decrypted override credential, not the service default"
        );

        let mut refresh_only = db
            .collection::<UserApiKey>(USER_API_KEYS)
            .find_one(doc! { "_id": &override_credential_id })
            .await
            .unwrap()
            .unwrap();
        refresh_only.credential_type = "oauth2".to_string();
        refresh_only.credential_encrypted = None;
        refresh_only.access_token_encrypted = None;
        refresh_only.refresh_token_encrypted = Some(vec![9]);
        refresh_only.provider_config_id = Some("provider-alpha".to_string());
        refresh_only.connection_id = Some("connection-alpha".to_string());
        db.collection::<UserApiKey>(USER_API_KEYS)
            .replace_one(doc! { "_id": &override_credential_id }, refresh_only)
            .await
            .unwrap();

        let read_only_identity = read_agent_credential_override_identity(
            &db,
            &user_id,
            &api_key_id,
            &user_service_id,
            &make_proxy_target("https://example.com".into()),
        )
        .await
        .expect("read-only override authority resolves from durable refresh material")
        .expect("bound refresh-only override identity");
        assert_eq!(read_only_identity.api_key_id, override_credential_id);
        assert_eq!(read_only_identity.credential_epoch, 1);
    }

    // ---- credential_header_name tests (NyxID#356) ----

    #[test]
    fn credential_header_name_resolves_every_auth_method() {
        use crate::models::downstream_service::{CredentialFieldSpec, TokenExchangeConfig};

        let mut target = make_proxy_target("https://example.com".to_string());

        target.auth_method = "none".to_string();
        assert_eq!(credential_header_name(&target), None);

        target.auth_method = "header".to_string();
        target.auth_key_name = "X-API-Key".to_string();
        assert_eq!(
            credential_header_name(&target),
            Some("X-API-Key".to_string())
        );

        target.auth_method = "header".to_string();
        target.auth_key_name = "   ".to_string();
        // Blank auth_key_name on `header` auth is a misconfiguration; we
        // return None rather than strip the empty name (which would match
        // nothing anyway). The credential injection path already errors
        // out later.
        assert_eq!(credential_header_name(&target), None);

        for method in ["bearer", "bot_bearer", "basic"] {
            target.auth_method = method.to_string();
            target.auth_key_name = String::new();
            assert_eq!(
                credential_header_name(&target),
                Some("authorization".to_string()),
                "auth_method = {method} should inject into Authorization",
            );
        }

        for method in ["query", "path", "body"] {
            target.auth_method = method.to_string();
            assert_eq!(
                credential_header_name(&target),
                None,
                "auth_method = {method} does not inject a header",
            );
        }

        // token_exchange: parse the injection format.
        target.auth_method = "token_exchange".to_string();
        let mk_cfg = |injection: &str| TokenExchangeConfig {
            endpoint: "https://auth.example/token".to_string(),
            request_encoding: "json".to_string(),
            request_template: serde_json::json!({}),
            token_response_path: "access_token".to_string(),
            ttl_response_path: None,
            default_ttl_secs: 3600,
            injection: injection.to_string(),
            error_code_path: None,
            error_message_path: None,
            credential_fields: Vec::<CredentialFieldSpec>::new(),
        };
        for bearer_shape in ["bearer", "bot_bearer", "token"] {
            target.service.token_exchange_config = Some(mk_cfg(bearer_shape));
            assert_eq!(
                credential_header_name(&target),
                Some("authorization".to_string()),
                "token_exchange injection {bearer_shape} must land on Authorization",
            );
        }
        target.service.token_exchange_config = Some(mk_cfg("header:X-Tenant-Token"));
        assert_eq!(
            credential_header_name(&target),
            Some("X-Tenant-Token".to_string()),
        );
        target.service.token_exchange_config = Some(mk_cfg("header:   "));
        assert_eq!(
            credential_header_name(&target),
            None,
            "an empty custom header name must not produce a bogus strip target",
        );
        target.service.token_exchange_config = Some(mk_cfg("unrecognized-format"));
        assert_eq!(credential_header_name(&target), None);
    }

    #[tokio::test]
    async fn turn_trace_proxy_resolution_command_count_parity() {
        use mongodb::event::{EventHandler, command::CommandEvent};
        use std::collections::BTreeMap;
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_string("private-body"))
            .expect(2)
            .mount(&server)
            .await;
        let mut measured = Vec::new();
        for enabled in [false, true] {
            let counts = Arc::new(Mutex::new(BTreeMap::<String, usize>::new()));
            let observed = counts.clone();
            let handler = EventHandler::callback(move |event| {
                if let CommandEvent::Started(event) = event {
                    let collection = event.command.get_str(&event.command_name).unwrap_or("");
                    *observed
                        .lock()
                        .unwrap()
                        .entry(format!("{}:{collection}", event.command_name))
                        .or_default() += 1;
                }
            });
            let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
                "turn_trace_proxy",
                handler,
            )
            .await;
            let owner = uuid::Uuid::new_v4().to_string();
            let endpoint = uuid::Uuid::new_v4().to_string();
            let service = uuid::Uuid::new_v4().to_string();
            db.collection::<User>(USERS)
                .insert_one(test_user(&owner, UserType::Person))
                .await
                .unwrap();
            db.collection::<UserEndpoint>(USER_ENDPOINTS)
                .insert_one(test_user_endpoint(
                    &endpoint,
                    &owner,
                    "Trace proxy",
                    &server.uri(),
                    None,
                    None,
                ))
                .await
                .unwrap();
            db.collection::<crate::models::user_service::UserService>(USER_SERVICES)
                .insert_one(test_user_service(
                    &service,
                    &owner,
                    "trace-proxy",
                    &endpoint,
                    None,
                    None,
                ))
                .await
                .unwrap();
            counts.lock().unwrap().clear();
            let trace = enabled.then(|| {
                crate::turn_trace::TurnContext::for_turn(&uuid::Uuid::new_v4().to_string()).unwrap()
            });
            crate::turn_trace::scope(trace, async {
                let target = resolve_proxy_target_from_user_service(
                    &db,
                    &test_encryption_keys(),
                    &Arc::new(NodeWsManager::new(30, 100)),
                    &owner,
                    Some("trace-proxy"),
                    None,
                    test_execution_context(),
                )
                .await
                .unwrap()
                .unwrap();
                let response = forward_request(
                    &Client::new(),
                    &target.target,
                    reqwest::Method::GET,
                    "/test",
                    None,
                    HeaderMap::new(),
                    ProxyBody::Buffered(None),
                    vec![],
                    vec![],
                    None,
                    &empty_token_cache(),
                    &empty_response_cache(),
                )
                .await
                .unwrap();
                assert_eq!(response.text().await.unwrap(), "private-body");
            })
            .await;
            measured.push(counts.lock().unwrap().clone());
            db.drop().await.unwrap();
        }
        assert_eq!(measured[0], measured[1]);
        assert!(measured[0].keys().any(|key| key.starts_with("find:")));
        eprintln!(
            "turn trace proxy resolution command parity: {:?}",
            measured[0]
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn turn_trace_proxy_and_node_headers_preserve_execution_semantics() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_string("private-response-canary"),
            )
            .mount(&server)
            .await;
        let target = make_proxy_target(server.uri());
        let turn = uuid::Uuid::new_v4().to_string();
        let context = crate::turn_trace::TurnContext::for_turn(&turn).unwrap();
        let mut incoming = HeaderMap::new();
        incoming.insert(
            "traceparent",
            "00-11111111111141118111111111111111-1111111111111111-01"
                .parse()
                .unwrap(),
        );
        incoming.insert("x-request-id", "private-header-canary".parse().unwrap());
        incoming.insert(
            "idempotency-key",
            "unchanged:continuation:2".parse().unwrap(),
        );
        incoming.insert("baggage", "private-baggage-canary".parse().unwrap());
        let (result, records) = crate::turn_trace::capture(crate::turn_trace::scope(Some(context), async {
            let node = prepare_node_request(&target, "/test", None, vec![("traceparent".into(), "untrusted".into())], &[], &[], None, &[]).unwrap();
            assert!(node.headers.iter().any(|(key, value)| key == "traceparent" && value == &context.traceparent()));
            forward_request(&Client::new(), &target, reqwest::Method::POST, "/test", None, incoming.clone(),
                ProxyBody::Buffered(Some(bytes::Bytes::from_static(b"private-body-canary"))), vec![], vec![], None,
                &empty_token_cache(), &empty_response_cache()).await.unwrap()
        })).await;
        assert_eq!(result.text().await.unwrap(), "private-response-canary");
        let requests = server.received_requests().await.unwrap();
        let headers = &requests[0].headers;
        assert!(
            headers["traceparent"]
                .to_str()
                .unwrap()
                .starts_with(&format!("00-{}-", turn.replace('-', "")))
        );
        assert_eq!(headers["idempotency-key"], "unchanged:continuation:2");
        assert_ne!(headers["x-request-id"], "private-header-canary");
        assert!(!headers.contains_key("baggage"));
        assert!(
            !serde_json::to_string(&records)
                .unwrap()
                .contains("private-")
        );
        let callback = crate::turn_trace::TurnContext::for_request(
            &incoming,
            Some(&uuid::Uuid::new_v4().to_string()),
        );
        assert!(callback.context().is_none());
        callback
            .scope(async {
                let node = prepare_node_request(
                    &target,
                    "/test",
                    None,
                    vec![("traceparent".into(), "untrusted".into())],
                    &[],
                    &[],
                    None,
                    &[],
                )
                .unwrap();
                assert!(!node.headers.iter().any(|(key, _)| key == "traceparent"));
                let result = forward_request(
                    &Client::new(),
                    &target,
                    reqwest::Method::POST,
                    "/test",
                    None,
                    incoming.clone(),
                    ProxyBody::Buffered(None),
                    vec![],
                    vec![],
                    None,
                    &empty_token_cache(),
                    &empty_response_cache(),
                )
                .await
                .unwrap();
                assert_eq!(result.text().await.unwrap(), "private-response-canary");
            })
            .await;
        let requests = server.received_requests().await.unwrap();
        let headers = &requests[1].headers;
        assert!(!headers.contains_key("traceparent"));
        assert!(!headers.contains_key("baggage"));
        assert!(!headers.contains_key("tracestate"));
        assert!(uuid::Uuid::parse_str(headers["x-request-id"].to_str().unwrap()).is_ok());
        assert_eq!(headers["idempotency-key"], "unchanged:continuation:2");
    }

    fn make_proxy_target(base_url: String) -> ProxyTarget {
        let now = Utc::now();
        ProxyTarget {
            platform_binding: false,
            apex_binding: None,
            catalog_is_public: false,
            catalog_slug: None,
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending: false,
            target_id: None,
            base_url: base_url.clone(),
            auth_method: "none".to_string(),
            auth_key_name: "Authorization".to_string(),
            credential: Default::default(),
            service: DownstreamService {
                secret_context_versions: Default::default(),
                offering_kind: Default::default(),
                topics: Vec::new(),
                supplier: None,
                import_source: None,
                destination_targets: Default::default(),
                owner_user_id: None,
                recommended_skill_refs: None,
                skills_revision: 0,
                id: uuid::Uuid::new_v4().to_string(),
                name: "Upload Service".to_string(),
                slug: "upload-service".to_string(),
                description: Some("Receives binary uploads".to_string()),
                base_url,
                auth_method: "none".to_string(),
                auth_key_name: "Authorization".to_string(),
                credential_encrypted: vec![],
                platform_key: None,
                auth_type: None,
                auth_scheme: None,
                openapi_spec_url: None,
                asyncapi_spec_url: None,
                streaming_supported: false,
                ssh_config: None,
                service_type: "http".to_string(),
                visibility: "public".to_string(),
                oauth_client_id: None,
                service_category: "internal".to_string(),
                requires_user_credential: false,
                is_active: true,
                deactivation_cleanup_pending_at: None,
                created_by: "test".to_string(),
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
                anonymous_endpoints: Vec::new(),
                proxy_operation_policy: None,
                created_at: now,
                updated_at: now,
            },
            catalog_default_headers: Default::default(),
            user_service_default_headers: Vec::new(),
            ws_frame_injections: Vec::new(),
            connection_id: None,
        }
    }

    #[test]
    fn ifttt_mcp_preflight_enforces_destination_routing_and_identity() {
        use nyxid_service_adapters::ifttt_mcp;
        let mut target = make_proxy_target(ifttt_mcp::BASE_URL.into());
        target.auth_method = ifttt_mcp::AUTH_METHOD.into();
        assert!(
            validate_protocol_request(&target, &reqwest::Method::GET, "tools", None, None, false)
                .is_ok()
        );
        assert!(
            validate_protocol_request(&target, &reqwest::Method::GET, "tools", None, None, true)
                .is_err()
        );
        target.service.forward_access_token = true;
        assert!(
            validate_protocol_request(&target, &reqwest::Method::GET, "tools", None, None, false)
                .is_err()
        );
        target.service.forward_access_token = false;
        target.service.inject_delegation_token = true;
        assert!(
            validate_protocol_request(&target, &reqwest::Method::GET, "tools", None, None, false)
                .is_err()
        );
        target.service.inject_delegation_token = false;
        target.service.identity_propagation_mode = "headers".into();
        assert!(
            validate_protocol_request(&target, &reqwest::Method::GET, "tools", None, None, false)
                .is_err()
        );
        target.service.identity_propagation_mode = "none".into();
        target.base_url = "https://other.invalid".into();
        assert!(
            validate_protocol_request(&target, &reqwest::Method::GET, "tools", None, None, false)
                .is_err()
        );
        assert!(
            validate_protocol_delegation(
                &target,
                &[DelegatedCredential {
                    provider_slug: "another".into(),
                    injection_method: "header".into(),
                    injection_key: "x-key".into(),
                    credential: "fixture".to_owned().into(),
                }]
            )
            .is_err()
        );
    }

    #[test]
    fn ifttt_preflight_refuses_unsafe_direct_and_node_calls_and_delegation() {
        use nyxid_service_adapters::ifttt;
        let mut target = make_proxy_target(ifttt::BASE_URL.into());
        target.auth_method = ifttt::AUTH_METHOD.into();
        for node_routed in [false, true] {
            assert!(
                validate_protocol_request(
                    &target,
                    &reqwest::Method::POST,
                    "trigger/valid_1",
                    None,
                    None,
                    node_routed
                )
                .is_ok()
            );
            for method in [
                reqwest::Method::GET,
                reqwest::Method::HEAD,
                reqwest::Method::CONNECT,
            ] {
                assert!(
                    validate_protocol_request(
                        &target,
                        &method,
                        "trigger/valid_1",
                        None,
                        None,
                        node_routed
                    )
                    .is_err()
                );
            }
            for path in [
                "trigger/e/with/key/caller_key",
                "trigger/e%2F",
                "trigger/a-b",
                "other",
            ] {
                assert!(
                    validate_protocol_request(
                        &target,
                        &reqwest::Method::POST,
                        path,
                        None,
                        None,
                        node_routed
                    )
                    .is_err()
                );
            }
        }
        let delegated = vec![DelegatedCredential {
            provider_slug: "other".into(),
            injection_method: "header".into(),
            injection_key: "X-Other-Provider-Key".into(),
            credential: "private-provider-key".to_owned().into(),
        }];
        let error = validate_protocol_delegation(&target, &delegated).unwrap_err();
        assert!(!error.to_string().contains("private-provider-key"));
        assert!(validate_protocol_delegation(&target, &[]).is_ok());
        target.base_url.clear();
        assert!(
            validate_protocol_request(
                &target,
                &reqwest::Method::POST,
                "trigger/e",
                None,
                None,
                true
            )
            .is_ok()
        );
        assert!(
            validate_protocol_request(
                &target,
                &reqwest::Method::POST,
                "trigger/e",
                None,
                None,
                false
            )
            .is_err()
        );
        target.base_url = "https://other.invalid".into();
        assert!(
            validate_protocol_request(
                &target,
                &reqwest::Method::POST,
                "trigger/e",
                None,
                None,
                true
            )
            .is_err()
        );
        target.base_url = ifttt::BASE_URL.into();
        target.service.forward_access_token = true;
        assert!(
            validate_protocol_request(
                &target,
                &reqwest::Method::POST,
                "trigger/e",
                None,
                None,
                true
            )
            .is_err()
        );
        target.service.forward_access_token = false;
        target.service.inject_delegation_token = true;
        assert!(
            validate_protocol_request(
                &target,
                &reqwest::Method::POST,
                "trigger/e",
                None,
                None,
                false
            )
            .is_err()
        );
        target.service.inject_delegation_token = false;
        target.service.identity_propagation_mode = "headers".into();
        assert!(
            validate_protocol_request(
                &target,
                &reqwest::Method::POST,
                "trigger/e",
                None,
                None,
                true
            )
            .is_err()
        );
        target.service.identity_propagation_mode = "none".into();
        target.ws_frame_injections.push(
            serde_json::from_value(serde_json::json!({
                "trigger": "first_frame_from_downstream", "template": "secret frame",
            }))
            .unwrap(),
        );
        assert!(
            validate_protocol_request(
                &target,
                &reqwest::Method::POST,
                "trigger/e",
                None,
                None,
                true
            )
            .is_err()
        );
        target.auth_method = "header".into();
        assert!(validate_protocol_delegation(&target, &delegated).is_ok());
        assert!(
            validate_protocol_request(
                &target,
                &reqwest::Method::GET,
                "ordinary",
                None,
                None,
                false
            )
            .is_ok()
        );
    }

    #[tokio::test]
    async fn forward_request_preserves_binary_body_and_content_type() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let app = Router::new()
            .route("/upload", post(capture_request))
            .with_state(sender);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr = listener.local_addr().expect("listener addr");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve test app");
        });

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            "application/zip".parse().unwrap(),
        );
        let response = forward_request(
            &Client::new(),
            &make_proxy_target(format!("http://{addr}")),
            reqwest::Method::POST,
            "upload",
            None,
            headers,
            ProxyBody::Buffered(Some(bytes::Bytes::from_static(b"PK\x03\x04"))),
            vec![],
            vec![],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .expect("proxy request should succeed");

        assert_eq!(response.status(), StatusCode::OK);

        let captured = receiver.recv().await.expect("captured request");
        assert_eq!(captured.path, "/upload");
        assert_eq!(captured.content_type.as_deref(), Some("application/zip"));
        assert_eq!(captured.body, b"PK\x03\x04");

        server.abort();
    }

    #[tokio::test]
    async fn proxy_destination_dials_the_approved_address_for_streaming() {
        use reqwest::dns::{Name, Resolve, Resolving};
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

        // The transport resolver deliberately has no answer. The request has
        // one address from validation and must retain it through the TCP dial.
        struct NoSecondLookup;
        impl Resolve for NoSecondLookup {
            fn resolve(&self, _: Name) -> Resolving {
                Box::pin(async { Err(std::io::Error::other("unexpected second lookup").into()) })
            }
        }
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string("stream response"))
            .mount(&server)
            .await;
        let host = "stream-fixture.invalid";
        let base = format!("http://{host}:{}", server.address().port());
        let client_builder = || {
            Client::builder()
                .no_proxy()
                .dns_resolver(Arc::new(NoSecondLookup))
        };
        let client = client_builder().build().unwrap();
        let fixture = crate::services::channel_media_service::TestPinnedTransport {
            target: format!("{base}/stream"),
            host: host.into(),
            addresses: vec![*server.address()],
            builder: Arc::new(client_builder),
        };
        let target = make_proxy_target(base);
        let tokens = empty_token_cache();
        let responses = empty_response_cache();
        let response = crate::services::channel_media_service::TEST_PINNED_TRANSPORT
            .scope(
                fixture,
                forward_request(
                    &client,
                    &target,
                    reqwest::Method::POST,
                    "stream",
                    None,
                    Default::default(),
                    ProxyBody::Streaming(axum::body::Body::from("stream request")),
                    vec![],
                    vec![],
                    None,
                    &tokens,
                    &responses,
                ),
            )
            .await
            .expect("use the validated socket");
        assert_eq!(response.text().await.unwrap(), "stream response");
    }

    #[tokio::test]
    async fn proxy_destination_follows_five_same_origin_hops() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
        let server = MockServer::start().await;
        for hop in 0..7 {
            Mock::given(path(format!("/{hop}")))
                .respond_with(
                    ResponseTemplate::new(308).insert_header("Location", format!("/{}", hop + 1)),
                )
                .mount(&server)
                .await;
        }
        let response = forward_request(
            &Client::new(),
            &make_proxy_target(server.uri()),
            reqwest::Method::GET,
            "0",
            None,
            Default::default(),
            ProxyBody::Buffered(None),
            vec![],
            vec![],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(response.headers()["Location"], "/6");
        assert_eq!(server.received_requests().await.unwrap().len(), 6);
    }

    #[tokio::test]
    async fn proxy_destination_redirect_methods_and_streaming_bodies() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
        for status in [301, 302, 303, 307, 308] {
            let server = MockServer::start().await;
            Mock::given(path("/start"))
                .respond_with(ResponseTemplate::new(status).insert_header("Location", "/end"))
                .mount(&server)
                .await;
            Mock::given(path("/end"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server)
                .await;
            let mut target = make_proxy_target(server.uri());
            target.auth_method = "header".into();
            target.auth_key_name = "x-test-auth".into();
            target.credential = String::from("fixture").into();
            for streaming in [false, true] {
                let body = if streaming {
                    ProxyBody::Streaming(axum::body::Body::from("request"))
                } else {
                    ProxyBody::Buffered(Some(bytes::Bytes::from_static(b"request")))
                };
                let response = crate::mw::request_trace::proxy_phases(async {
                    use crate::mw::request_trace::model;
                    model::begin(true);
                    let response = forward_request(
                        &Client::new(),
                        &target,
                        reqwest::Method::POST,
                        "start",
                        None,
                        Default::default(),
                        body,
                        vec![],
                        vec![],
                        None,
                        &empty_token_cache(),
                        &empty_response_cache(),
                    )
                    .await
                    .unwrap();
                    let times = model::send_times().unwrap();
                    assert_eq!(times.attempts, if streaming { 1 } else { 2 });
                    assert!(times.http.is_some());
                    response
                })
                .await;
                if streaming {
                    assert_eq!(response.status().as_u16(), status);
                    continue;
                }
                assert_eq!(response.status(), StatusCode::OK);
                let requests = server.received_requests().await.unwrap();
                let last = requests.last().unwrap();
                assert_eq!(last.headers["x-test-auth"], "fixture");
                if matches!(status, 301..=303) {
                    assert_eq!(last.method, reqwest::Method::GET);
                    assert!(last.body.is_empty());
                } else {
                    assert_eq!(last.method, reqwest::Method::POST);
                    assert_eq!(last.body, b"request");
                }
            }
            assert_eq!(server.received_requests().await.unwrap().len(), 3);
        }
    }

    #[tokio::test]
    async fn proxy_destination_returns_the_first_redirect() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

        let origin = MockServer::start().await;
        for host in ["127.0.0.1", "elsewhere.invalid"] {
            let location = format!("http://{host}:0/elsewhere");
            Mock::given(method("GET"))
                .respond_with(
                    ResponseTemplate::new(302).insert_header("Location", location.as_str()),
                )
                .mount(&origin)
                .await;
            let mut target = make_proxy_target(origin.uri());
            target.auth_method = "header".into();
            target.auth_key_name = "x-test-key".into();
            target.credential = String::from("fixture").into();
            let client = Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::custom(|hop| {
                    hop.error("cross-origin redirect reached the transport")
                }))
                .build()
                .unwrap();
            let response = forward_request(
                &client,
                &target,
                reqwest::Method::GET,
                "resource",
                None,
                Default::default(),
                ProxyBody::Buffered(None),
                vec![],
                vec![],
                None,
                &empty_token_cache(),
                &empty_response_cache(),
            )
            .await
            .expect("return redirect");
            assert_eq!(response.status(), StatusCode::FOUND);
            assert_eq!(response.headers()["Location"], location);
            origin.reset().await;
        }
    }

    #[tokio::test]
    async fn forward_request_supabase_preserves_postgrest_inputs_and_injects_apikey() {
        use wiremock::matchers::{
            body_json, header, headers as header_values, method, path, query_param,
        };
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let row = serde_json::json!({"title": "Review audit log", "done": false});
        Mock::given(method("POST"))
            .and(path("/rest/v1/todos"))
            .and(query_param("select", "id,title,done"))
            .and(header("apikey", "sb_secret_test"))
            .and(header("content-type", "application/json"))
            .and(header_values(
                "prefer",
                vec!["return=representation", "count=exact"],
            ))
            .and(header("accept-profile", "analytics"))
            .and(header("content-profile", "analytics"))
            .and(header("range-unit", "items"))
            .and(body_json(&row))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!([
                {"id": 1, "title": "Review audit log", "done": false}
            ])))
            .expect(1)
            .mount(&server)
            .await;

        let endpoint = crate::services::user_endpoint_service::normalize_catalog_endpoint_url(
            Some("api-supabase"),
            &server.uri(),
        )
        .unwrap();
        let mut target = make_proxy_target(endpoint);
        target.auth_method = "header".into();
        target.auth_key_name = "apikey".into();
        target.credential = "sb_secret_test".to_owned().into();
        let mut headers = reqwest::header::HeaderMap::new();
        for (name, value) in [
            ("authorization", "Bearer caller-nyxid-token"),
            ("apikey", "caller-supplied-key"),
            ("content-type", "application/json"),
            ("prefer", "return=representation,count=exact"),
            ("accept-profile", "analytics"),
            ("content-profile", "analytics"),
            ("range-unit", "items"),
        ] {
            headers.insert(name, value.parse().unwrap());
        }
        let response = forward_request(
            &Client::new(),
            &target,
            reqwest::Method::POST,
            "todos",
            Some("select=id,title,done"),
            headers,
            ProxyBody::Buffered(Some(bytes::Bytes::from(serde_json::to_vec(&row).unwrap()))),
            vec![],
            vec![],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .expect("Supabase request should succeed");

        assert_eq!(response.status(), StatusCode::CREATED);
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(!requests[0].headers.contains_key("authorization"));
        assert_eq!(requests[0].headers.get_all("apikey").iter().count(), 1);
    }

    #[tokio::test]
    async fn forward_request_preserves_twilio_form_body_and_injects_basic_auth() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let app = Router::new()
            .route(
                "/2010-04-01/Accounts/AC123/Calls.json",
                post(capture_request),
            )
            .with_state(sender);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr = listener.local_addr().expect("listener addr");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve test app");
        });

        let form = b"To=%2B15551234567&From=%2B15557654321&Url=https%3A%2F%2Fexample.com%2Ftwiml";
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded".parse().unwrap(),
        );
        let mut target = make_proxy_target(format!("http://{addr}"));
        target.auth_method = "basic".to_string();
        target.auth_key_name = "Authorization".to_string();
        target.credential = "AC123:auth_token".to_string().into();

        let response = forward_request(
            &Client::new(),
            &target,
            reqwest::Method::POST,
            "2010-04-01/Accounts/AC123/Calls.json",
            None,
            headers,
            ProxyBody::Buffered(Some(bytes::Bytes::from_static(form))),
            vec![],
            vec![],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .expect("Twilio proxy request should succeed");

        assert_eq!(response.status(), StatusCode::OK);
        let captured = receiver.recv().await.expect("captured request");
        assert_eq!(
            captured.content_type.as_deref(),
            Some("application/x-www-form-urlencoded")
        );
        assert_eq!(
            captured.authorization.as_deref(),
            Some("Basic QUMxMjM6YXV0aF90b2tlbg==")
        );
        assert_eq!(captured.body, form);

        server.abort();
    }

    #[tokio::test]
    async fn forward_request_passes_through_user_agent_by_default() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let app = Router::new()
            .route("/api/v1/test", post(capture_request))
            .with_state(sender);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr = listener.local_addr().expect("listener addr");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve test app");
        });

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::USER_AGENT,
            "OpenAI/Python 2.30.0".parse().unwrap(),
        );

        let target = make_proxy_target(format!("http://{addr}"));
        let response = forward_request(
            &Client::new(),
            &target,
            reqwest::Method::POST,
            "api/v1/test",
            None,
            headers,
            ProxyBody::Buffered(Some(Bytes::from_static(b"{}"))),
            vec![],
            vec![],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .expect("proxy request should succeed");

        assert_eq!(response.status(), StatusCode::OK);
        let captured = receiver.recv().await.expect("captured request");
        assert_eq!(
            captured.user_agent.as_deref(),
            Some("OpenAI/Python 2.30.0"),
            "client User-Agent should be forwarded when no custom_user_agent is set"
        );

        server.abort();
    }

    #[tokio::test]
    async fn forward_request_preserves_request_scoped_headers_and_json_content_type() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let app = Router::new()
            .route("/api/v1/test", post(capture_request))
            .with_state(sender);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr = listener.local_addr().expect("listener addr");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve test app");
        });

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("content-type", "application/json".parse().unwrap());
        headers.insert("idempotency-key", "caller-supplied-key".parse().unwrap());
        headers.insert("x-trace-id", "trace-001".parse().unwrap());
        headers.insert(
            "traceparent",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
                .parse()
                .unwrap(),
        );
        headers.insert("tracestate", "vendor=value".parse().unwrap());
        headers.insert("last-event-id", "event-9".parse().unwrap());
        headers.insert("prefer", "respond-async".parse().unwrap());

        let response = forward_request(
            &Client::new(),
            &make_proxy_target(format!("http://{addr}")),
            reqwest::Method::POST,
            "api/v1/test",
            None,
            headers,
            ProxyBody::Buffered(Some(Bytes::from_static(br#"{"operation":"probe"}"#))),
            vec![],
            vec![],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .expect("proxy request should succeed");

        assert_eq!(response.status(), StatusCode::OK);
        let captured = receiver.recv().await.expect("captured request");
        assert_eq!(captured.content_type.as_deref(), Some("application/json"));
        assert_eq!(
            captured.idempotency_key.as_deref(),
            Some("caller-supplied-key")
        );
        assert_eq!(captured.trace_id.as_deref(), Some("trace-001"));
        assert_eq!(
            captured.traceparent.as_deref(),
            Some("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01")
        );
        assert_eq!(captured.tracestate.as_deref(), Some("vendor=value"));
        assert_eq!(captured.last_event_id.as_deref(), Some("event-9"));
        assert_eq!(captured.prefer.as_deref(), Some("respond-async"));
        assert_eq!(captured.body, br#"{"operation":"probe"}"#);

        server.abort();
    }

    #[tokio::test]
    async fn async_fixture_preserves_receipt_and_caller_driven_idempotent_recovery() {
        let state = FakeAsyncService::default();
        let app = Router::new()
            .route("/executions", post(fake_async_submit))
            .route("/executions/{operation_id}", get(fake_async_status))
            .route("/executions/{operation_id}/result", get(fake_async_result))
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake async service");
        let addr = listener.local_addr().expect("fake async address");
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve fake async service");
        });
        let base_url = format!("http://{addr}");

        let mut submit_headers = reqwest::header::HeaderMap::new();
        submit_headers.insert("idempotency-key", "caller-recovery-key".parse().unwrap());
        let first = call_fake_async_service(
            &base_url,
            reqwest::Method::POST,
            "executions",
            submit_headers.clone(),
        )
        .await;
        assert_eq!(first.status(), StatusCode::ACCEPTED);
        assert_eq!(first.headers()["location"], "executions/op-1");
        assert_eq!(first.headers()["retry-after"], "1");
        let first_receipt: serde_json::Value = first.json().await.unwrap();

        let repeated = call_fake_async_service(
            &base_url,
            reqwest::Method::POST,
            "executions",
            submit_headers,
        )
        .await;
        assert_eq!(repeated.status(), StatusCode::ACCEPTED);
        let repeated_receipt: serde_json::Value = repeated.json().await.unwrap();
        assert_eq!(first_receipt, repeated_receipt);
        assert_eq!(state.submit_count.load(Ordering::Relaxed), 2);
        assert_eq!(state.operations.lock().unwrap().len(), 1);

        let pending = call_fake_async_service(
            &base_url,
            reqwest::Method::GET,
            "executions/op-1",
            reqwest::header::HeaderMap::new(),
        )
        .await;
        assert_eq!(pending.status(), StatusCode::OK);
        let pending_body: serde_json::Value = pending.json().await.unwrap();
        assert_eq!(pending_body["status"], "running");

        state.complete.store(true, Ordering::Relaxed);
        let result = call_fake_async_service(
            &base_url,
            reqwest::Method::GET,
            "executions/op-1/result",
            reqwest::header::HeaderMap::new(),
        )
        .await;
        assert_eq!(result.status(), StatusCode::OK);
        let result_body: serde_json::Value = result.json().await.unwrap();
        assert_eq!(result_body["result"], "done");

        server.abort();
    }

    #[tokio::test]
    async fn forward_request_overrides_user_agent_when_service_has_custom() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let app = Router::new()
            .route("/api/v1/test", post(capture_request))
            .with_state(sender);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr = listener.local_addr().expect("listener addr");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve test app");
        });

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::USER_AGENT,
            "OpenAI/Python 2.30.0".parse().unwrap(),
        );

        let mut target = make_proxy_target(format!("http://{addr}"));
        target.service.custom_user_agent = Some("NyxID-Proxy/1.0".to_string());

        let response = forward_request(
            &Client::new(),
            &target,
            reqwest::Method::POST,
            "api/v1/test",
            None,
            headers,
            ProxyBody::Buffered(Some(Bytes::from_static(b"{}"))),
            vec![],
            vec![],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .expect("proxy request should succeed");

        assert_eq!(response.status(), StatusCode::OK);
        let captured = receiver.recv().await.expect("captured request");
        assert_eq!(
            captured.user_agent.as_deref(),
            Some("NyxID-Proxy/1.0"),
            "custom_user_agent should replace the client's User-Agent"
        );

        server.abort();
    }

    #[tokio::test]
    async fn forward_request_falls_back_when_legacy_custom_user_agent_is_non_ascii() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let app = Router::new()
            .route("/api/v1/test", post(capture_request))
            .with_state(sender);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr = listener.local_addr().expect("listener addr");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve test app");
        });

        let mut target = make_proxy_target(format!("http://{addr}"));
        target.service.custom_user_agent = Some("LegacyApp/1.0 (café)".to_string());

        let response = forward_request(
            &Client::new(),
            &target,
            reqwest::Method::POST,
            "api/v1/test",
            None,
            reqwest::header::HeaderMap::new(),
            ProxyBody::Buffered(Some(Bytes::from_static(b"{}"))),
            vec![],
            vec![],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .expect("legacy non-ASCII custom_user_agent must not fail with 500");

        assert_eq!(response.status(), StatusCode::OK);
        let captured = receiver.recv().await.expect("captured request");
        assert_eq!(
            captured.user_agent.as_deref(),
            Some(DEFAULT_PROXY_USER_AGENT)
        );

        server.abort();
    }

    /// NyxID#514: when the caller sends no User-Agent and the service
    /// has no `custom_user_agent`, the proxy must inject
    /// `NyxID-Proxy/{CARGO_PKG_VERSION}` so UA-required APIs
    /// (e.g. GitHub) don't 403 silently.
    #[tokio::test]
    async fn forward_request_injects_default_user_agent_when_client_omits_one_and_no_custom_set() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let app = Router::new()
            .route("/api/v1/test", post(capture_request))
            .with_state(sender);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr = listener.local_addr().expect("listener addr");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve test app");
        });

        // Caller supplies no User-Agent.
        let headers = reqwest::header::HeaderMap::new();
        let target = make_proxy_target(format!("http://{addr}"));
        assert!(
            target.service.custom_user_agent.is_none(),
            "test fixture must not set custom_user_agent"
        );

        let response = forward_request(
            &Client::new(),
            &target,
            reqwest::Method::POST,
            "api/v1/test",
            None,
            headers,
            ProxyBody::Buffered(Some(Bytes::from_static(b"{}"))),
            vec![],
            vec![],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .expect("proxy request should succeed");

        assert_eq!(response.status(), StatusCode::OK);
        let captured = receiver.recv().await.expect("captured request");
        let expected = format!("NyxID-Proxy/{}", env!("CARGO_PKG_VERSION"));
        assert_eq!(
            captured.user_agent.as_deref(),
            Some(expected.as_str()),
            "default UA should be injected when neither caller nor service supplies one"
        );

        server.abort();
    }

    #[tokio::test]
    async fn forward_request_injects_delegated_path_credentials_into_url() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let app = Router::new()
            .route("/{*path}", post(capture_request))
            .with_state(sender);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr = listener.local_addr().expect("listener addr");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve test app");
        });

        let response = forward_request(
            &Client::new(),
            &make_proxy_target(format!("http://{addr}")),
            reqwest::Method::POST,
            "sendMessage",
            None,
            reqwest::header::HeaderMap::new(),
            ProxyBody::Buffered(None),
            vec![],
            vec![DelegatedCredential {
                provider_slug: "telegram-bot".to_string(),
                injection_method: "path".to_string(),
                injection_key: "bot".to_string(),
                credential: "123456:ABC-DEF".to_string().into(),
            }],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .expect("proxy request should succeed");

        assert_eq!(response.status(), StatusCode::OK);

        let captured = receiver.recv().await.expect("captured request");
        assert_eq!(captured.path, "/bot123456:ABC-DEF/sendMessage");
        assert_eq!(captured.query, None);

        server.abort();
    }

    #[test]
    fn prepare_delegated_request_appends_query_params_and_headers() {
        let prepared = prepare_delegated_request(
            "models",
            Some("stream=true"),
            &[
                DelegatedCredential {
                    provider_slug: "github".to_string(),
                    injection_method: "bearer".to_string(),
                    injection_key: "Authorization".to_string(),
                    credential: "user-token".to_string().into(),
                },
                DelegatedCredential {
                    provider_slug: "custom".to_string(),
                    injection_method: "header".to_string(),
                    injection_key: "X-Provider-Key".to_string(),
                    credential: "secret".to_string().into(),
                },
                DelegatedCredential {
                    provider_slug: "custom".to_string(),
                    injection_method: "query".to_string(),
                    injection_key: "api_key".to_string(),
                    credential: "abc 123".to_string().into(),
                },
            ],
        )
        .expect("delegated request should prepare");

        assert_eq!(prepared.path.as_str(), "models");
        assert_eq!(
            prepared.query.as_deref(),
            Some("stream=true&api_key=abc+123")
        );
        assert_eq!(
            prepared.delegated_headers,
            vec![
                ("Authorization".to_string(), "Bearer user-token".to_string()),
                ("X-Provider-Key".to_string(), "secret".to_string()),
            ]
        );
    }

    #[tokio::test]
    async fn lark_base_write_reserved_routes_refuse_raw_and_node_forwarding_before_provider_effects()
     {
        let vendor = wiremock::MockServer::start().await;
        let target = make_proxy_target(vendor.uri());
        for path in [
            "/nyxid/managed/bitable/apps/base/tables/table/records",
            "nyxid/managed/bitable/apps/base/tables/table/records",
            "/open-apis/nyxid/managed/bitable/apps/base/tables/table/records",
        ] {
            assert!(
                super::forward_request(
                    super::Redirects::Return,
                    &target,
                    reqwest::Method::POST,
                    path,
                    None,
                    reqwest::header::HeaderMap::new(),
                    ProxyBody::Buffered(None),
                    vec![].into(),
                    vec![],
                    None,
                    &empty_token_cache(),
                    &empty_response_cache(),
                    crate::services::billing::route_inventory::internal_node_dispatch_permit()
                )
                .await
                .is_err()
            );
            assert!(
                prepare_node_request(&target, path, None, vec![], &[], &[], None, &[]).is_err()
            );
        }
        assert!(vendor.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn tool_forwarding_never_follows_vendor_redirects() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
        let vendor = MockServer::start().await;
        Mock::given(path("/start"))
            .respond_with(
                ResponseTemplate::new(307)
                    .insert_header("Location", format!("{}/other", vendor.uri())),
            )
            .mount(&vendor)
            .await;
        Mock::given(path("/other"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&vendor)
            .await;
        let mut target = make_proxy_target(vendor.uri());
        target.service.offering_kind = crate::models::downstream_service::OfferingKind::Tool;
        target.auth_method = "bearer".into();
        target.credential = "fake-local-only".to_owned().into();
        let response = forward_request(
            &Client::new(),
            &target,
            reqwest::Method::POST,
            "start",
            None,
            reqwest::header::HeaderMap::new(),
            ProxyBody::Buffered(None),
            vec![],
            vec![],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), 307);
        let requests = vendor.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].headers["authorization"],
            "Bearer fake-local-only"
        );
    }

    #[tokio::test]
    async fn cma_forwarding_requires_catalog_admission_even_with_a_connection_alias() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

        let vendor = MockServer::start().await;
        Mock::given(path("/api/v1/agents"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&vendor)
            .await;
        let mut target = make_proxy_target(vendor.uri());
        target.service.slug = "my-worker".into();
        target.catalog_slug = Some("cma".into());
        let error = super::forward_request_with_resource_proof(
            super::Redirects::Return,
            &target,
            reqwest::Method::GET,
            "/api/v1/agents",
            None,
            reqwest::header::HeaderMap::new(),
            ProxyBody::Buffered(None),
            vec![].into(),
            vec![],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
            vec![].into(),
            crate::services::billing::route_inventory::internal_node_dispatch_permit(),
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .expect_err("a renamed CMA connection still needs a resource permit");
        assert!(matches!(
            error,
            ForwardRequestError::PreDispatchRejected(AppError::Forbidden(_))
        ));
        assert!(vendor.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn forward_request_rejects_backslash_in_requested_path_injection() {
        let err = forward_request(
            &Client::new(),
            &make_proxy_target("http://127.0.0.1".to_string()),
            reqwest::Method::POST,
            "folder\\sendMessage",
            None,
            reqwest::header::HeaderMap::new(),
            ProxyBody::Buffered(None),
            vec![],
            vec![],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .expect_err("backslash in requested path should be rejected");

        assert!(
            err.to_string().contains("Invalid proxy path"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn forward_request_rejects_percent_encoded_requested_path_injection() {
        for path in [
            "sendMessage?chat_id=1",
            "sendMessage#fragment",
            "folder%2FsendMessage",
            "folder%2fsendMessage",
            "folder%252FsendMessage",
            "folder%25252FsendMessage",
            "folder%3Fchat_id=1",
            "folder%3fchat_id=1",
            "folder%253Fchat_id=1",
            "folder%25253Fchat_id=1",
            "folder%23fragment",
            "folder%2523fragment",
            "folder%252523fragment",
            "%2e%2e",
            "%252e%252e",
            "%25252e%25252e",
            "%2e.",
            ".%2e",
            "%2E%2E",
            "%2E.",
            ".%2E",
            "folder%5CsendMessage",
            "folder%5csendMessage",
            "folder%255CsendMessage",
            "folder%25255CsendMessage",
            "%00",
            "%2500",
            "%252500",
        ] {
            let err = forward_request(
                &Client::new(),
                &make_proxy_target("http://127.0.0.1".to_string()),
                reqwest::Method::POST,
                path,
                None,
                reqwest::header::HeaderMap::new(),
                ProxyBody::Buffered(None),
                vec![],
                vec![],
                None,
                &empty_token_cache(),
                &empty_response_cache(),
            )
            .await
            .expect_err("percent-encoded requested path breaker should be rejected");

            assert!(
                err.to_string().contains("Invalid proxy path"),
                "unexpected error for '{path}': {err}"
            );
        }
    }

    #[tokio::test]
    async fn forward_request_allows_non_segment_dot_sequences_in_path_injection() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let app = Router::new()
            .route("/{*path}", post(capture_request))
            .with_state(sender);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr = listener.local_addr().expect("listener addr");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve test app");
        });

        let response = forward_request(
            &Client::new(),
            &make_proxy_target(format!("http://{addr}")),
            reqwest::Method::POST,
            "v1/foo..bar/foo%2ebar",
            None,
            reqwest::header::HeaderMap::new(),
            ProxyBody::Buffered(None),
            vec![],
            vec![],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .expect("non-segment dot sequences should be allowed");

        assert_eq!(response.status(), StatusCode::OK);

        let captured = receiver.recv().await.expect("captured request");
        assert_eq!(captured.path, "/v1/foo..bar/foo%2ebar");

        server.abort();
    }

    #[tokio::test]
    async fn forward_request_rejects_invalid_path_injection_credentials() {
        let err = forward_request(
            &Client::new(),
            &make_proxy_target("http://127.0.0.1".to_string()),
            reqwest::Method::POST,
            "sendMessage",
            None,
            reqwest::header::HeaderMap::new(),
            ProxyBody::Buffered(None),
            vec![],
            vec![DelegatedCredential {
                provider_slug: "telegram-bot".to_string(),
                injection_method: "path".to_string(),
                injection_key: "bot".to_string(),
                credential: "bad/token".to_string().into(),
            }],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .expect_err("invalid path credential should be rejected");

        assert!(
            err.to_string().contains("Reconnect the provider"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn forward_request_rejects_blank_or_whitespace_path_injection_credentials() {
        for credential in ["", "   ", "123 456", " 123456:ABC-DEF"] {
            let err = forward_request(
                &Client::new(),
                &make_proxy_target("http://127.0.0.1".to_string()),
                reqwest::Method::POST,
                "sendMessage",
                None,
                reqwest::header::HeaderMap::new(),
                ProxyBody::Buffered(None),
                vec![],
                vec![DelegatedCredential {
                    provider_slug: "telegram-bot".to_string(),
                    injection_method: "path".to_string(),
                    injection_key: "bot".to_string(),
                    credential: credential.to_string().into(),
                }],
                None,
                &empty_token_cache(),
                &empty_response_cache(),
            )
            .await
            .expect_err("blank or whitespace path credential should be rejected");

            assert!(
                err.to_string().contains("Reconnect the provider"),
                "unexpected error for '{credential}': {err}"
            );
        }
    }

    #[tokio::test]
    async fn forward_request_rejects_invalid_path_injection_prefix() {
        let err = forward_request(
            &Client::new(),
            &make_proxy_target("http://127.0.0.1".to_string()),
            reqwest::Method::POST,
            "sendMessage",
            None,
            reqwest::header::HeaderMap::new(),
            ProxyBody::Buffered(None),
            vec![],
            vec![DelegatedCredential {
                provider_slug: "telegram-bot".to_string(),
                injection_method: "path".to_string(),
                injection_key: "bot/".to_string(),
                credential: "123456:ABC-DEF".to_string().into(),
            }],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .expect_err("invalid path prefix should be rejected");

        assert!(
            err.to_string().contains("Please contact your admin"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn forward_request_rejects_blank_or_whitespace_path_injection_prefix() {
        for injection_key in ["", "   ", " bot"] {
            let err = forward_request(
                &Client::new(),
                &make_proxy_target("http://127.0.0.1".to_string()),
                reqwest::Method::POST,
                "sendMessage",
                None,
                reqwest::header::HeaderMap::new(),
                ProxyBody::Buffered(None),
                vec![],
                vec![DelegatedCredential {
                    provider_slug: "telegram-bot".to_string(),
                    injection_method: "path".to_string(),
                    injection_key: injection_key.to_string(),
                    credential: "123456:ABC-DEF".to_string().into(),
                }],
                None,
                &empty_token_cache(),
                &empty_response_cache(),
            )
            .await
            .expect_err("blank or whitespace path prefix should be rejected");

            assert!(
                err.to_string().contains("Please contact your admin"),
                "unexpected error for '{injection_key}': {err}"
            );
        }
    }

    #[tokio::test]
    async fn forward_request_rejects_percent_encoded_path_injection_credential() {
        let err = forward_request(
            &Client::new(),
            &make_proxy_target("http://127.0.0.1".to_string()),
            reqwest::Method::POST,
            "sendMessage",
            None,
            reqwest::header::HeaderMap::new(),
            ProxyBody::Buffered(None),
            vec![],
            vec![DelegatedCredential {
                provider_slug: "telegram-bot".to_string(),
                injection_method: "path".to_string(),
                injection_key: "bot".to_string(),
                credential: "123%2f456".to_string().into(),
            }],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .expect_err("percent-encoded path credential should be rejected");

        assert!(
            err.to_string().contains("Reconnect the provider"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn prepare_delegated_request_applies_telegram_bot_path_injection() {
        // Regression test: the node routing path calls prepare_delegated_request
        // (not forward_request) so path-injection prefixes must work via that
        // entry point too.  Before the fix in 1209b96, node-routed requests
        // skipped delegated credential resolution entirely.
        let prepared = prepare_delegated_request(
            "sendMessage",
            Some("chat_id=123"),
            &[DelegatedCredential {
                provider_slug: "telegram-bot".to_string(),
                injection_method: "path".to_string(),
                injection_key: "bot".to_string(),
                credential: "123456:ABC-DEF".to_string().into(),
            }],
        )
        .expect("delegated request should prepare");

        assert_eq!(prepared.path.as_str(), "bot123456:ABC-DEF/sendMessage");
        assert_eq!(prepared.query.as_deref(), Some("chat_id=123"));
        assert!(
            prepared.delegated_headers.is_empty(),
            "path injection should not produce headers"
        );
    }

    #[tokio::test]
    async fn forward_request_rejects_percent_encoded_path_injection_prefix() {
        let err = forward_request(
            &Client::new(),
            &make_proxy_target("http://127.0.0.1".to_string()),
            reqwest::Method::POST,
            "sendMessage",
            None,
            reqwest::header::HeaderMap::new(),
            ProxyBody::Buffered(None),
            vec![],
            vec![DelegatedCredential {
                provider_slug: "telegram-bot".to_string(),
                injection_method: "path".to_string(),
                injection_key: "bot%2f".to_string(),
                credential: "123456:ABC-DEF".to_string().into(),
            }],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .expect_err("percent-encoded path prefix should be rejected");

        assert!(
            err.to_string().contains("Please contact your admin"),
            "unexpected error: {err}"
        );
    }

    // ─── inject_credential_into_json_body tests ─────────────────────────

    #[test]
    fn credential_transport_preserves_body_and_delegated_wire_bytes() {
        let sentinel = "dummy/quoted\"+λ";
        let body =
            inject_credential_into_json_body(Some(br#"{"caller":7}"#), "key", sentinel).unwrap();
        assert_eq!(
            body.as_ref(),
            serde_json::to_vec(&serde_json::json!({"caller":7, "key":sentinel})).unwrap()
        );

        let request = prepare_delegated_request(
            "v1/list",
            Some("a=%2f"),
            &[DelegatedCredential {
                provider_slug: "test".into(),
                injection_method: "query".into(),
                injection_key: "access".into(),
                credential: sentinel.to_owned().into(),
            }],
        )
        .unwrap();
        let query = request.query.unwrap();
        assert_eq!(query.as_str(), "a=%2f&access=dummy%2Fquoted%22%2B%CE%BB");
        assert_eq!(format!("{query:?}"), "SecretText([REDACTED])");
        assert_eq!(serde_json::to_value(&query).unwrap(), query.as_str());
    }

    #[test]
    fn body_injection_preserves_nested_duplicate_key_order_and_parse_errors() {
        let body = br#"{"first":0,"nested":[{"a":0,"b":2,"a":3}],"first":1}"#;
        let mut expected: serde_json::Value = serde_json::from_slice(body).unwrap();
        expected["token"] = "dummy-token".into();
        let actual = inject_credential_into_json_body(Some(body), "token", "dummy-token").unwrap();
        assert_eq!(actual.as_ref(), serde_json::to_vec(&expected).unwrap());

        for input in [r#"{"x":"dummy-value","y":["#, r#"{"x":"dummy-value"} 1"#] {
            let parse_error = serde_json::from_str::<serde_json::Value>(input).unwrap_err();
            let AppError::BadRequest(message) =
                inject_credential_into_json_body(Some(input.as_bytes()), "token", "dummy-token")
                    .unwrap_err()
            else {
                panic!("expected the JSON body validation error");
            };
            assert_eq!(
                message,
                format!("Body auth method requires a JSON request body: {parse_error}")
            );
            assert!(!message.contains("dummy"));
        }
    }

    #[test]
    fn body_injection_merges_into_existing_object() {
        let body = br#"{"app_id":"cli_xxx"}"#.to_vec();
        let result =
            inject_credential_into_json_body(Some(&body), "app_secret", "secret_value").unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&result).unwrap();
        assert_eq!(parsed["app_id"], "cli_xxx");
        assert_eq!(parsed["app_secret"], "secret_value");
    }

    #[test]
    fn body_injection_creates_object_when_body_empty() {
        let result = inject_credential_into_json_body(None, "app_secret", "secret_value").unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&result).unwrap();
        assert_eq!(parsed["app_secret"], "secret_value");
    }

    #[test]
    fn body_injection_creates_object_when_body_is_empty_bytes() {
        let result =
            inject_credential_into_json_body(Some(&[]), "app_secret", "secret_value").unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&result).unwrap();
        assert_eq!(parsed["app_secret"], "secret_value");
    }

    #[test]
    fn body_injection_does_not_overwrite_caller_value() {
        let body = br#"{"app_secret":"caller_value"}"#.to_vec();
        let result =
            inject_credential_into_json_body(Some(&body), "app_secret", "server_value").unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&result).unwrap();
        assert_eq!(parsed["app_secret"], "caller_value");
    }

    #[test]
    fn body_injection_rejects_non_json_body() {
        let body = b"not json".to_vec();
        let err = inject_credential_into_json_body(Some(&body), "app_secret", "secret_value")
            .unwrap_err();
        assert!(err.to_string().contains("JSON"));
    }

    #[test]
    fn body_injection_rejects_json_array() {
        let body = br#"["a","b"]"#.to_vec();
        let err = inject_credential_into_json_body(Some(&body), "app_secret", "secret_value")
            .unwrap_err();
        assert!(err.to_string().contains("JSON object"));
    }

    // ─── method_can_have_body tests ─────────────────────────────────────

    #[test]
    fn method_can_have_body_accepts_post_put_patch() {
        assert!(method_can_have_body(&reqwest::Method::POST));
        assert!(method_can_have_body(&reqwest::Method::PUT));
        assert!(method_can_have_body(&reqwest::Method::PATCH));
    }

    #[test]
    fn method_can_have_body_rejects_get_head_delete_options() {
        assert!(!method_can_have_body(&reqwest::Method::GET));
        assert!(!method_can_have_body(&reqwest::Method::HEAD));
        assert!(!method_can_have_body(&reqwest::Method::DELETE));
        assert!(!method_can_have_body(&reqwest::Method::OPTIONS));
    }

    // ─── token_exchange integration tests (Lark as example) ──────────

    #[derive(Clone)]
    struct LarkMockState {
        captured_authorization: Arc<std::sync::Mutex<Option<String>>>,
        token_exchange_count: Arc<AtomicUsize>,
    }

    async fn mock_lark_token_endpoint_handler(
        State(state): State<LarkMockState>,
        body: Bytes,
    ) -> Json<serde_json::Value> {
        // Sanity-check the request body carries both credentials.
        let parsed: serde_json::Value = serde_json::from_slice(&body).expect("json body");
        assert!(parsed["app_id"].as_str().is_some());
        assert!(parsed["app_secret"].as_str().is_some());
        state.token_exchange_count.fetch_add(1, Ordering::SeqCst);
        Json(serde_json::json!({
            "code": 0,
            "msg": "ok",
            "tenant_access_token": "t-test-token",
            "expire": 7200,
        }))
    }

    async fn lark_api_handler(
        State(state): State<LarkMockState>,
        headers: HeaderMap,
    ) -> Json<serde_json::Value> {
        let auth = headers
            .get(reqwest::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        *state.captured_authorization.lock().unwrap() = auth;
        Json(serde_json::json!({"code": 0, "data": {"items": []}}))
    }

    fn make_lark_token_exchange_config() -> crate::models::downstream_service::TokenExchangeConfig {
        use crate::models::downstream_service::{CredentialFieldSpec, TokenExchangeConfig};
        TokenExchangeConfig {
            endpoint: "{base_url}/open-apis/auth/v3/tenant_access_token/internal".to_string(),
            request_encoding: "json".to_string(),
            request_template: serde_json::json!({
                "app_id": "$app_id",
                "app_secret": "$app_secret",
            }),
            token_response_path: "tenant_access_token".to_string(),
            ttl_response_path: Some("expire".to_string()),
            default_ttl_secs: 7200,
            injection: "bearer".to_string(),
            error_code_path: Some("code".to_string()),
            error_message_path: Some("msg".to_string()),
            credential_fields: vec![
                CredentialFieldSpec {
                    name: "app_id".to_string(),
                    label: "App ID".to_string(),
                    placeholder: None,
                    secret: false,
                },
                CredentialFieldSpec {
                    name: "app_secret".to_string(),
                    label: "App Secret".to_string(),
                    placeholder: None,
                    secret: true,
                },
            ],
        }
    }

    fn make_lark_proxy_target(base_url: String) -> ProxyTarget {
        let now = Utc::now();
        ProxyTarget {
            platform_binding: false,
            apex_binding: None,
            catalog_is_public: false,
            catalog_slug: None,
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending: false,
            target_id: None,
            base_url: base_url.clone(),
            auth_method: "token_exchange".to_string(),
            auth_key_name: String::new(),
            credential: r#"{"app_id":"cli_test","app_secret":"super-secret"}"#
                .to_string()
                .into(),
            service: DownstreamService {
                secret_context_versions: Default::default(),
                offering_kind: Default::default(),
                topics: Vec::new(),
                supplier: None,
                import_source: None,
                destination_targets: Default::default(),
                owner_user_id: None,
                recommended_skill_refs: None,
                skills_revision: 0,
                id: uuid::Uuid::new_v4().to_string(),
                name: "Lark Bot".to_string(),
                slug: "api-lark-bot".to_string(),
                description: None,
                base_url,
                auth_method: "token_exchange".to_string(),
                auth_key_name: String::new(),
                credential_encrypted: vec![],
                platform_key: None,
                auth_type: None,
                auth_scheme: None,
                openapi_spec_url: None,
                asyncapi_spec_url: None,
                streaming_supported: false,
                ssh_config: None,
                service_type: "http".to_string(),
                visibility: "public".to_string(),
                oauth_client_id: None,
                service_category: "external".to_string(),
                requires_user_credential: true,
                is_active: true,
                deactivation_cleanup_pending_at: None,
                created_by: "test".to_string(),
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
                recommended_skills: None,
                examples_url: None,
                custom_user_agent: None,
                default_request_headers: None,
                ws_frame_injections: Vec::new(),
                developer_app_ids: None,
                introspection_client_ids: None,
                token_exchange_config: Some(make_lark_token_exchange_config()),
                anonymous_endpoints: Vec::new(),
                proxy_operation_policy: None,
                created_at: now,
                updated_at: now,
            },
            catalog_default_headers: Default::default(),
            user_service_default_headers: Vec::new(),
            ws_frame_injections: Vec::new(),
            connection_id: None,
        }
    }

    async fn start_lark_mock() -> (String, LarkMockState, tokio::task::JoinHandle<()>) {
        let state = LarkMockState {
            captured_authorization: Arc::new(std::sync::Mutex::new(None)),
            token_exchange_count: Arc::new(AtomicUsize::new(0)),
        };
        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(mock_lark_token_endpoint_handler),
            )
            .route("/open-apis/im/v1/chats", get(lark_api_handler))
            .with_state(state.clone());

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr = listener.local_addr().expect("listener addr");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve test app");
        });
        (format!("http://{addr}"), state, server)
    }

    #[tokio::test]
    async fn token_exchange_injects_bearer_on_downstream_request() {
        let (base_url, mock, server) = start_lark_mock().await;
        let cache = TokenExchangeCache::new();

        let response = forward_request(
            &Client::new(),
            &make_lark_proxy_target(base_url),
            reqwest::Method::GET,
            "open-apis/im/v1/chats",
            None,
            reqwest::header::HeaderMap::new(),
            ProxyBody::Buffered(None),
            vec![],
            vec![],
            None,
            &cache,
            &empty_response_cache(),
        )
        .await
        .expect("lark proxy request should succeed");

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(mock.token_exchange_count.load(Ordering::SeqCst), 1);
        assert_eq!(
            mock.captured_authorization.lock().unwrap().as_deref(),
            Some("Bearer t-test-token")
        );

        server.abort();
    }

    #[tokio::test]
    async fn token_exchange_caches_across_calls() {
        let (base_url, mock, server) = start_lark_mock().await;
        let cache = TokenExchangeCache::new();
        let target = make_lark_proxy_target(base_url);

        // First call triggers a token exchange.
        forward_request(
            &Client::new(),
            &target,
            reqwest::Method::GET,
            "open-apis/im/v1/chats",
            None,
            reqwest::header::HeaderMap::new(),
            ProxyBody::Buffered(None),
            vec![],
            vec![],
            None,
            &cache,
            &empty_response_cache(),
        )
        .await
        .expect("first call");

        // Second call reuses the cached token.
        forward_request(
            &Client::new(),
            &target,
            reqwest::Method::GET,
            "open-apis/im/v1/chats",
            None,
            reqwest::header::HeaderMap::new(),
            ProxyBody::Buffered(None),
            vec![],
            vec![],
            None,
            &cache,
            &empty_response_cache(),
        )
        .await
        .expect("second call");

        assert_eq!(
            mock.token_exchange_count.load(Ordering::SeqCst),
            1,
            "token exchange should happen exactly once across two proxy calls"
        );
        server.abort();
    }

    #[tokio::test]
    async fn token_exchange_rejects_malformed_credential() {
        let (base_url, _mock, server) = start_lark_mock().await;
        let mut target = make_lark_proxy_target(base_url);
        target.credential = "not valid json".to_string().into();

        let err = forward_request(
            &Client::new(),
            &target,
            reqwest::Method::GET,
            "open-apis/im/v1/chats",
            None,
            reqwest::header::HeaderMap::new(),
            ProxyBody::Buffered(None),
            vec![],
            vec![],
            None,
            &TokenExchangeCache::new(),
            &empty_response_cache(),
        )
        .await
        .expect_err("malformed credential should error");

        assert!(
            err.to_string().contains("token_exchange"),
            "unexpected error: {err}"
        );
        server.abort();
    }

    // ─── build_minimal_downstream_service regression test ────────────

    fn make_user_service_token_exchange() -> crate::models::user_service::UserService {
        crate::models::user_service::UserService {
            deleted_at: None,
            created_by: None,
            last_change: None,
            id: "us-1".to_string(),
            user_id: "user-1".to_string(),
            slug: "api-lark-bot".to_string(),
            endpoint_id: "ep-1".to_string(),
            api_key_id: Some("ak-1".to_string()),
            credential_binding: None,
            auth_method: "token_exchange".to_string(),
            auth_key_name: String::new(),
            catalog_service_id: Some("cat-1".to_string()),
            icon_url: None,
            node_id: None,
            node_priority: 0,
            service_type: "http".to_string(),
            ssh_auth_mode: crate::models::ssh_auth_mode::SshAuthMode::ProxyOnly,
            admin_only: false,
            ssh_node_keys_stale: false,
            identity_propagation_mode: "none".to_string(),
            identity_include_user_id: false,
            identity_include_email: false,
            identity_include_name: false,
            identity_jwt_audience: None,
            forward_access_token: false,
            inject_delegation_token: false,
            delegation_token_scope: "llm:proxy".to_string(),
            custom_user_agent: None,
            default_request_headers: None,
            ws_frame_injections: Vec::new(),
            is_active: true,
            source: None,
            source_id: None,
            source_app_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            state_version: 1,
            rotation_predecessor_id: None,
            credential_verification: None,
        }
    }

    fn make_endpoint() -> UserEndpoint {
        UserEndpoint {
            id: "ep-1".to_string(),
            user_id: "user-1".to_string(),
            label: "Lark Bot".to_string(),
            url: "https://open.larksuite.com".to_string(),
            catalog_service_id: Some("cat-1".to_string()),
            openapi_spec_url: None,
            recommended_skills: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn approval_hint_uses_catalog_id_when_user_service_has_one() {
        let user_service = make_user_service_token_exchange();

        let hint = approval_hint_from_user_service(&user_service);

        assert_eq!(hint.service_id, "cat-1");
        assert_eq!(hint.service_owner_id, "user-1");
    }

    #[tokio::test]
    async fn approval_preflight_and_catalog_presence_follow_the_active_connection() {
        let Some(db) = connect_test_database("approval_preflight_identity").await else {
            return;
        };
        let mut service = make_user_service_token_exchange();
        service.source = Some(AUTO_PROVISION_SOURCE.into());
        let rows = db.collection::<UserService>(USER_SERVICES);
        rows.insert_one(&service).await.unwrap();
        let owner = &service.user_id;
        let catalog = service.catalog_service_id.as_deref().unwrap();
        let expected = approval_hint_from_user_service(&service);
        for (slug, id) in [
            (Some(service.slug.as_str()), Some("other")),
            (None, Some(catalog)),
        ] {
            assert_eq!(
                personal_approval_hint(&db, owner, slug, id).await.unwrap(),
                Some(expected.clone())
            );
        }
        assert!(
            personal_approval_hint(&db, "other", None, Some(catalog))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            user_service_service::has_active_catalog_connection(&db, owner, catalog)
                .await
                .unwrap()
        );
        let selected = || {
            find_approval_resolution_hint_by_user_service_id(
                &db,
                owner,
                &service.id,
                Some(&service.slug),
                Some(catalog),
                None,
            )
        };
        assert_eq!(selected().await.unwrap(), Some(expected));
        rows.update_one(
            doc! {"_id": &service.id},
            doc! {"$set": {"is_active": false}},
        )
        .await
        .unwrap();
        assert!(selected().await.unwrap().is_none());
        assert!(
            personal_approval_hint(&db, owner, None, Some(catalog))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            !user_service_service::has_active_catalog_connection(&db, owner, catalog)
                .await
                .unwrap()
        );
    }

    #[test]
    fn approval_hint_uses_user_service_id_for_custom_services() {
        let mut user_service = make_user_service_token_exchange();
        user_service.catalog_service_id = None;
        user_service.user_id = "org-1".to_string();

        let hint = approval_hint_from_user_service(&user_service);

        assert_eq!(hint.service_id, "us-1");
        assert_eq!(hint.service_owner_id, "org-1");
    }

    #[test]
    fn build_minimal_downstream_service_carries_token_exchange_config_through() {
        // Regression: before this was wired, the synthetic DownstreamService
        // built by the user-service resolver hard-coded
        // `token_exchange_config: None`, so every proxy request to a
        // token_exchange service 500'd with
        // "token_exchange auth method requires token_exchange_config on
        // the service" -- even though the catalog row had a perfectly
        // valid config.
        let user_service = make_user_service_token_exchange();
        let endpoint = make_endpoint();
        let config = make_lark_token_exchange_config();

        let svc = build_minimal_downstream_service(
            &user_service,
            &endpoint,
            Utc::now(),
            Some(config.clone()),
            None,
        );

        let carried = svc.token_exchange_config.expect("config must be carried");
        assert_eq!(carried.endpoint, config.endpoint);
        assert_eq!(carried.token_response_path, config.token_response_path);
        assert_eq!(carried.credential_fields.len(), 2);
    }

    #[test]
    fn build_minimal_downstream_service_omits_config_for_non_token_exchange() {
        let mut user_service = make_user_service_token_exchange();
        user_service.auth_method = "bearer".to_string();
        let endpoint = make_endpoint();

        let svc =
            build_minimal_downstream_service(&user_service, &endpoint, Utc::now(), None, None);

        assert!(svc.token_exchange_config.is_none());
        assert_eq!(svc.auth_method, "bearer");
    }

    #[test]
    fn managed_contract_and_restricted_audience_survive_user_service_projection() {
        let mut user_service = make_user_service_token_exchange();
        user_service.auth_method = "bearer".into();
        user_service.credential_binding = Some("platform".into());
        let contract = crate::models::service_billing::ManagedExecutionContract {
            model: "verified/model".into(),
            max_input_tokens: 8192,
            max_output_tokens: 512,
            max_request_bytes: 4096,
            max_response_bytes: 65536,
            tariff_version: "v1".into(),
            tariff_source: "https://api.telnyx.com/v2/pricing/products/inference".into(),
            tariff_verified_at: Utc::now(),
        };
        let mut service = build_minimal_downstream_service(
            &user_service,
            &make_endpoint(),
            Utc::now(),
            None,
            Some(crate::models::service_billing::ServiceBilling {
                managed_execution: Some(contract.clone()),
                ..Default::default()
            }),
        );
        let config = crate::models::downstream_service::PlatformKeyConfig {
            purpose: Default::default(),
            enabled: true,
            audience: crate::models::downstream_service::PlatformKeyAudience::Restricted,
            allowed_owner_ids: vec!["pilot".into()],
        };
        apply_catalog_proxy_authorization(
            &mut service,
            &CatalogProxyAuthorization {
                platform_key: Some(config.clone()),
                service_category: Some("internal".into()),
                requires_user_credential: Some(false),
                ..Default::default()
            },
        );
        assert_eq!(service.platform_key, Some(config));
        assert_eq!(service.billing.unwrap().managed_execution, Some(contract));
        assert!(!service.requires_user_credential);
    }

    // ─── body auth method guard regression tests ─────────────────────

    #[derive(Clone, Default)]
    struct BodyAuthCaptureState {
        captured_body: Arc<std::sync::Mutex<Option<Vec<u8>>>>,
    }

    async fn body_capture_get(
        State(state): State<BodyAuthCaptureState>,
        body: Bytes,
    ) -> StatusCode {
        *state.captured_body.lock().unwrap() = Some(body.to_vec());
        StatusCode::OK
    }

    fn make_body_auth_target(base_url: String) -> ProxyTarget {
        let now = Utc::now();
        ProxyTarget {
            platform_binding: false,
            apex_binding: None,
            catalog_is_public: false,
            catalog_slug: None,
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending: false,
            target_id: None,
            base_url: base_url.clone(),
            auth_method: "body".to_string(),
            auth_key_name: "app_secret".to_string(),
            credential: "super-secret".to_string().into(),
            service: DownstreamService {
                secret_context_versions: Default::default(),
                offering_kind: Default::default(),
                topics: Vec::new(),
                supplier: None,
                import_source: None,
                destination_targets: Default::default(),
                owner_user_id: None,
                recommended_skill_refs: None,
                skills_revision: 0,
                id: uuid::Uuid::new_v4().to_string(),
                name: "Body Auth Service".to_string(),
                slug: "body-auth-service".to_string(),
                description: None,
                base_url,
                auth_method: "body".to_string(),
                auth_key_name: "app_secret".to_string(),
                credential_encrypted: vec![],
                platform_key: None,
                auth_type: None,
                auth_scheme: None,
                openapi_spec_url: None,
                asyncapi_spec_url: None,
                streaming_supported: false,
                ssh_config: None,
                service_type: "http".to_string(),
                visibility: "public".to_string(),
                oauth_client_id: None,
                service_category: "external".to_string(),
                requires_user_credential: true,
                is_active: true,
                deactivation_cleanup_pending_at: None,
                created_by: "test".to_string(),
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
                recommended_skills: None,
                examples_url: None,
                custom_user_agent: None,
                default_request_headers: None,
                ws_frame_injections: Vec::new(),
                developer_app_ids: None,
                introspection_client_ids: None,
                token_exchange_config: None,
                anonymous_endpoints: Vec::new(),
                proxy_operation_policy: None,
                created_at: now,
                updated_at: now,
            },
            catalog_default_headers: Default::default(),
            user_service_default_headers: Vec::new(),
            ws_frame_injections: Vec::new(),
            connection_id: None,
        }
    }

    #[tokio::test]
    async fn body_auth_skips_injection_on_get_request() {
        let state = BodyAuthCaptureState::default();
        let app = Router::new()
            .route("/chats", get(body_capture_get))
            .with_state(state.clone());

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr = listener.local_addr().expect("listener addr");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve test app");
        });

        let response = forward_request(
            &Client::new(),
            &make_body_auth_target(format!("http://{addr}")),
            reqwest::Method::GET,
            "chats",
            None,
            reqwest::header::HeaderMap::new(),
            ProxyBody::Buffered(None),
            vec![],
            vec![],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .expect("GET with body auth should forward without body injection");

        assert_eq!(response.status(), StatusCode::OK);
        // The downstream must receive an empty body -- the secret must NOT
        // leak into a GET request via the body injection code path.
        let captured = state.captured_body.lock().unwrap().clone();
        assert_eq!(captured.as_deref(), Some(&b""[..]));

        server.abort();
    }

    // ─── old HTTP flow regression test (PR #220 backward-compat) ─────

    async fn body_capture_post(
        State(state): State<BodyAuthCaptureState>,
        body: Bytes,
    ) -> StatusCode {
        *state.captured_body.lock().unwrap() = Some(body.to_vec());
        StatusCode::OK
    }

    #[tokio::test]
    async fn body_auth_still_merges_secret_into_post_body_after_refactor() {
        // Regression: the #220 refactor introduced the generic
        // `token_exchange` auth method and migrated the `api-lark-bot`
        // catalog row. Users who had already run `nyxid service add
        // api-lark-bot` under #205 still have UserService rows with
        // `auth_method: "body"` and UserApiKey rows with a raw
        // `app_secret` string. Their existing integration hits the
        // proxy POSTing `{"app_id": "cli_xxx"}` to the Lark token
        // exchange endpoint and expects NyxID to merge `app_secret`
        // into the body server-side -- that's the whole contract of
        // the #205 body-injection flow.
        //
        // This test replays that exact request shape end-to-end
        // through `forward_request` and asserts the downstream sees
        // the merged body. If someone later rips out the body-auth
        // arm thinking it's obsolete, this test fails.
        let state = BodyAuthCaptureState::default();
        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(body_capture_post),
            )
            .with_state(state.clone());

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr = listener.local_addr().expect("listener addr");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve test app");
        });

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            "application/json".parse().unwrap(),
        );

        let response = forward_request(
            &Client::new(),
            &make_body_auth_target(format!("http://{addr}")),
            reqwest::Method::POST,
            "open-apis/auth/v3/tenant_access_token/internal",
            None,
            headers,
            ProxyBody::Buffered(Some(bytes::Bytes::from_static(br#"{"app_id":"cli_xxx"}"#))),
            vec![],
            vec![],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .expect("POST with body auth should merge credential into JSON body");

        assert_eq!(response.status(), StatusCode::OK);

        // The downstream must see the merged body. `app_secret` comes
        // from `make_body_auth_target` which uses "super-secret".
        let captured_raw = state.captured_body.lock().unwrap().clone();
        let captured_bytes = captured_raw.expect("downstream captured a body");
        let parsed: serde_json::Value =
            serde_json::from_slice(&captured_bytes).expect("downstream body is valid JSON");
        assert_eq!(parsed["app_id"], "cli_xxx");
        assert_eq!(parsed["app_secret"], "super-secret");

        server.abort();
    }

    #[test]
    fn build_minimal_downstream_service_preserves_body_auth_method() {
        // Regression: existing UserService rows with auth_method=body
        // (from the #205 api-lark-bot seed) must keep their auth_method
        // when the proxy builds the synthetic DownstreamService at
        // request time. If the resolver accidentally promoted them to
        // token_exchange based on the catalog row, their existing
        // credential (raw app_secret string, not JSON) would fail to
        // parse and the proxy would 500.
        let mut user_service = make_user_service_token_exchange();
        user_service.auth_method = "body".to_string();
        user_service.auth_key_name = "app_secret".to_string();
        let endpoint = make_endpoint();

        let svc =
            build_minimal_downstream_service(&user_service, &endpoint, Utc::now(), None, None);

        assert_eq!(svc.auth_method, "body");
        assert_eq!(svc.auth_key_name, "app_secret");
        assert!(svc.token_exchange_config.is_none());
    }

    // ─── cloud-billing smoke tests (NyxID#716) ─────────────────────────
    //
    // These spin up a local axum mock at a random port and exercise
    // forward_request end-to-end: SigV4 / GCP OAuth signing happens
    // against the mock, then the mock asserts the on-wire shape. They
    // are integration-flavor — slower than the pure-unit aws_sigv4
    // tests in the cloud-auth crate — but they're the only place that
    // proves the signing + injection + cache pipeline composes
    // correctly when wired through `forward_request`.

    fn make_billing_proxy_target(
        base_url: String,
        auth_method: &str,
        credential: String,
    ) -> ProxyTarget {
        let now = Utc::now();
        ProxyTarget {
            platform_binding: false,
            apex_binding: None,
            catalog_is_public: false,
            catalog_slug: None,
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending: false,
            target_id: None,
            base_url: base_url.clone(),
            auth_method: auth_method.to_string(),
            auth_key_name: String::new(),
            credential: credential.into(),
            service: DownstreamService {
                secret_context_versions: Default::default(),
                offering_kind: Default::default(),
                topics: Vec::new(),
                supplier: None,
                import_source: None,
                destination_targets: Default::default(),
                owner_user_id: None,
                recommended_skill_refs: None,
                skills_revision: 0,
                id: uuid::Uuid::new_v4().to_string(),
                name: "Cloud Billing Test".to_string(),
                slug: "test-cloud-billing".to_string(),
                description: None,
                base_url,
                auth_method: auth_method.to_string(),
                auth_key_name: String::new(),
                credential_encrypted: vec![],
                platform_key: None,
                auth_type: None,
                auth_scheme: None,
                openapi_spec_url: None,
                asyncapi_spec_url: None,
                streaming_supported: false,
                ssh_config: None,
                service_type: "http".to_string(),
                visibility: "public".to_string(),
                oauth_client_id: None,
                service_category: "connection".to_string(),
                requires_user_credential: true,
                is_active: true,
                deactivation_cleanup_pending_at: None,
                created_by: "test".to_string(),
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
                delegation_token_scope: "proxy:*".to_string(),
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
                recommended_skills: None,
                examples_url: None,
                custom_user_agent: None,
                default_request_headers: None,
                ws_frame_injections: Vec::new(),
                developer_app_ids: None,
                introspection_client_ids: None,
                token_exchange_config: None,
                anonymous_endpoints: Vec::new(),
                proxy_operation_policy: None,
                created_at: now,
                updated_at: now,
            },
            catalog_default_headers: Default::default(),
            user_service_default_headers: Vec::new(),
            ws_frame_injections: Vec::new(),
            connection_id: None,
        }
    }

    #[derive(Clone, Default)]
    struct AwsMockState {
        captured_authorization: Arc<std::sync::Mutex<Option<String>>>,
        captured_amz_date: Arc<std::sync::Mutex<Option<String>>>,
        captured_amz_content_sha256: Arc<std::sync::Mutex<Option<String>>>,
        captured_body: Arc<std::sync::Mutex<Option<Vec<u8>>>>,
        request_count: Arc<AtomicUsize>,
    }

    async fn aws_mock_handler(
        State(state): State<AwsMockState>,
        headers: HeaderMap,
        body: Bytes,
    ) -> Json<serde_json::Value> {
        state.request_count.fetch_add(1, Ordering::SeqCst);
        *state.captured_authorization.lock().unwrap() = headers
            .get(reqwest::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        *state.captured_amz_date.lock().unwrap() = headers
            .get("x-amz-date")
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        *state.captured_amz_content_sha256.lock().unwrap() = headers
            .get("x-amz-content-sha256")
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        *state.captured_body.lock().unwrap() = Some(body.to_vec());
        Json(serde_json::json!({
            "ResultsByTime": [],
            "GroupDefinitions": [],
        }))
    }

    async fn start_aws_mock() -> (String, AwsMockState, tokio::task::JoinHandle<()>) {
        let state = AwsMockState::default();
        let app = Router::new()
            .route("/", post(aws_mock_handler))
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        (format!("http://{addr}"), state, server)
    }

    /// End-to-end: forward_request with `auth_method=aws_sigv4` produces
    /// a request whose Authorization header is a well-formed SigV4
    /// signature, X-Amz-Date / X-Amz-Content-Sha256 are present, and
    /// the body reaches the downstream unmodified.
    #[tokio::test]
    async fn aws_sigv4_smoke_signs_and_forwards_request() {
        let (base_url, mock, server) = start_aws_mock().await;
        let creds_json = r#"{"access_key_id":"AKIDEXAMPLE","secret_access_key":"wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY","region":"us-east-1","service":"ce"}"#;
        let target = make_billing_proxy_target(base_url, "aws_sigv4", creds_json.to_string());

        let mut req_headers = reqwest::header::HeaderMap::new();
        req_headers.insert(
            reqwest::header::CONTENT_TYPE,
            "application/x-amz-json-1.1".parse().unwrap(),
        );
        req_headers.insert(
            "x-amz-target",
            "AWSInsightsServiceV20210101.GetCostAndUsage"
                .parse()
                .unwrap(),
        );

        let body =
            br#"{"TimePeriod":{"Start":"2026-04-13","End":"2026-05-13"},"Granularity":"MONTHLY","Metrics":["BlendedCost"]}"#;

        let resp = forward_request(
            &Client::new(),
            &target,
            reqwest::Method::POST,
            "",
            None,
            req_headers,
            ProxyBody::Buffered(Some(bytes::Bytes::copy_from_slice(body))),
            vec![],
            vec![],
            None,
            &empty_token_cache(),
            &empty_response_cache(),
        )
        .await
        .expect("aws_sigv4 proxy call");

        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(mock.request_count.load(Ordering::SeqCst), 1);

        let auth = mock.captured_authorization.lock().unwrap().clone().unwrap();
        assert!(
            auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/"),
            "authorization header malformed: {auth}"
        );
        assert!(
            auth.contains("/us-east-1/ce/aws4_request"),
            "credential scope wrong: {auth}"
        );
        // x-amz-target was caller-supplied so it MUST be in SignedHeaders.
        assert!(
            auth.contains("x-amz-target"),
            "x-amz-target should be signed: {auth}"
        );
        assert!(auth.contains("Signature="));

        let amz_date = mock.captured_amz_date.lock().unwrap().clone().unwrap();
        // ISO 8601 basic format: 20260513T123456Z
        assert!(
            amz_date.len() == 16 && amz_date.ends_with('Z') && amz_date.contains('T'),
            "x-amz-date format wrong: {amz_date}"
        );

        // Body hash matches what AWS expects: hex SHA256 of the request body.
        let expected_hash = {
            use sha2::Digest;
            let mut h = sha2::Sha256::new();
            h.update(body);
            hex::encode(h.finalize())
        };
        assert_eq!(
            mock.captured_amz_content_sha256
                .lock()
                .unwrap()
                .clone()
                .unwrap(),
            expected_hash
        );

        // Body wasn't mutated.
        assert_eq!(
            mock.captured_body.lock().unwrap().clone().unwrap(),
            body.to_vec()
        );

        server.abort();
    }

    /// Cache integration: with a non-zero-TTL CloudResponseCache, two
    /// identical aws_sigv4 calls hit the upstream only once.
    #[tokio::test]
    async fn aws_sigv4_smoke_response_cache_replays_second_call() {
        let (base_url, mock, server) = start_aws_mock().await;
        let creds_json = r#"{"access_key_id":"AKIDEXAMPLE","secret_access_key":"secret","region":"us-east-1","service":"ce"}"#;
        let target = make_billing_proxy_target(base_url, "aws_sigv4", creds_json.to_string());
        let cache = CloudResponseCache::new(60);

        let body = bytes::Bytes::from_static(
            br#"{"TimePeriod":{"Start":"2026-04-13","End":"2026-05-13"}}"#,
        );

        for _ in 0..2 {
            let resp = forward_request(
                &Client::new(),
                &target,
                reqwest::Method::POST,
                "",
                None,
                reqwest::header::HeaderMap::new(),
                ProxyBody::Buffered(Some(body.clone())),
                vec![],
                vec![],
                None,
                &empty_token_cache(),
                &cache,
            )
            .await
            .expect("call");
            assert_eq!(resp.status(), StatusCode::OK);
        }

        assert_eq!(
            mock.request_count.load(Ordering::SeqCst),
            1,
            "second call should have been served from the response cache"
        );

        server.abort();
    }

    fn test_minimal_downstream() -> DownstreamService {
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
            id: "ds-test".into(),
            name: "Test".into(),
            slug: "test".into(),
            description: None,
            base_url: "https://example.test".into(),
            service_type: "http".into(),
            visibility: "public".into(),
            auth_method: "bearer".into(),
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
            service_category: "connection".into(),
            requires_user_credential: false,
            is_active: true,
            deactivation_cleanup_pending_at: None,
            created_by: "system".into(),
            caller_token_approved_destinations: Default::default(),
            approved_private_base_url: None,
            catalog_manager_created: false,
            tools_manager_created: false,
            icon_url: None,
            tools_credential_frozen: false,
            identity_propagation_mode: "none".into(),
            identity_include_user_id: false,
            identity_include_email: false,
            identity_include_name: false,
            identity_include_principal: false,
            identity_include_client: false,
            identity_jwt_audience: None,
            identity_token_issuer: None,
            forward_access_token: false,
            inject_delegation_token: false,
            delegation_token_scope: String::new(),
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
            ws_frame_injections: vec![],
            developer_app_ids: None,
            introspection_client_ids: None,
            token_exchange_config: None,
            anonymous_endpoints: Vec::new(),
            proxy_operation_policy: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    // ---- pure function coverage: path validation ----

    #[test]
    fn contains_dot_segment_detects_single_and_double() {
        assert!(contains_dot_segment("a/./b"));
        assert!(contains_dot_segment("a/../b"));
        assert!(!contains_dot_segment("a/b"));
        assert!(!contains_dot_segment("a/..b/c"));
    }

    #[test]
    fn contains_raw_path_breaker_catches_all_variants() {
        assert!(contains_raw_path_breaker("a\\b"));
        assert!(contains_raw_path_breaker("a\0b"));
        assert!(contains_raw_path_breaker("a?b"));
        assert!(contains_raw_path_breaker("a#b"));
        assert!(contains_raw_path_breaker("a//b"));
        assert!(contains_raw_path_breaker("a/../b"));
        assert!(!contains_raw_path_breaker("a/b/c"));
    }

    #[test]
    fn contains_percent_encoded_path_breaker_detects_encoded_slash() {
        assert!(contains_percent_encoded_path_breaker("a%2fb"));
        assert!(contains_percent_encoded_path_breaker("a%5Cb"));
        assert!(contains_percent_encoded_path_breaker("a%00b"));
        assert!(contains_percent_encoded_path_breaker("a%3fb"));
        assert!(contains_percent_encoded_path_breaker("a%23b"));
        assert!(!contains_percent_encoded_path_breaker("a/b"));
    }

    #[test]
    fn contains_nested_percent_encoded_path_breaker_double_encoding() {
        // %252f -> %2f after one decode -> / after second
        assert!(contains_nested_percent_encoded_path_breaker("%252f"));
        assert!(!contains_nested_percent_encoded_path_breaker("normal/path"));
    }

    #[test]
    fn validate_requested_proxy_path_rejects_traversal() {
        assert!(validate_requested_proxy_path("a/../etc/passwd").is_err());
        assert!(validate_requested_proxy_path("v1/models").is_ok());
    }

    #[test]
    fn validate_requested_proxy_path_allows_colons_and_valid_utf8_percent_encoding() {
        for path in [
            "v4/spreadsheets/book/values/A1",
            "v4/spreadsheets/book/values/A1:E2",
            "v4/spreadsheets/book/values/%E8%B4%B9%E7%94%A8!A1:Q3",
            "v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B",
            "v4/spreadsheets/book/values/%27Sheet%27%21A1%3AE2",
            "v4/spreadsheets/book/values/Sheet1!A1:append",
            "v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B:append",
            "/v4/spreadsheets/book/values/A1%3AE2",
            "/v1/documents/doc1:batchUpdate",
            "/v1/events/2026-12-01T10%3A00%3A00Z",
            "/users/alice%253Brole=viewer",
            "/v1/foo..bar/foo%2ebar",
        ] {
            validate_requested_proxy_path(path)
                .unwrap_or_else(|err| panic!("expected '{path}' to be allowed, got: {err}"));
        }
    }

    #[test]
    fn validate_requested_proxy_path_rejects_invalid_utf8_controls_deep_nesting_and_scheme_injection()
     {
        for path in [
            // Invalid UTF-8 percent sequences and nested-breaker bypass attempts.
            "/v1/%FF",
            "/v1/%C0%AF",
            "/v1/%C0%AE%C0%AE",
            "/v1/%E8%B4",
            "/v1/%ED%A0%80",
            "/v1/%FF/%252e%252e",
            "/v1/%FF/%252f",
            "/v1/%FF/%255c",
            "/v1/%FF/%2500",
            // Raw, percent-encoded, and double-encoded control characters.
            "/v1/a\nb",
            "/v1/a\rb",
            "/v1/a\tb",
            "/v1/a\x01b",
            "/v1/a\x1fb",
            "/v1/a\x7fb",
            "/v1/a\u{85}b",
            "/v1/a%0ab",
            "/v1/a%0db",
            "/v1/a%09b",
            "/v1/a%01b",
            "/v1/a%1fb",
            "/v1/a%7fb",
            "/v1/a%C2%85b",
            "/v1/a%250ab",
            "/v1/a%250db",
            "/v1/a%257fb",
            "/v1/a%25C2%2585b",
            // Nesting beyond the 8-round bound.
            "/v1/%25252525252525252f",
            "/v1/%25252525252525252e%25252525252525252e",
            // Absolute URLs, scheme/host injection, traversal, and separators.
            "http://evil.com/x",
            "https://evil.com/x",
            "//evil.com/x",
            "https:%2f%2fevil.com/x",
            "%2f%2fevil.com/x",
            "https:%252f%252fevil.com/x",
            "/\\evil.com/x",
            "https:%5c%5cevil.com/x",
            "/a/../b",
            "/a/%2e%2e/b",
            "/a/%2E%2e/b",
            "/a/%252e%252e/b",
            "/a/%2f/b",
            "/a/%252f/b",
            "/a/%00/b",
        ] {
            let err = validate_requested_proxy_path(path)
                .expect_err(&format!("expected '{path:?}' to be rejected"));
            assert!(
                matches!(err, AppError::BadRequest(ref msg) if msg == "Invalid proxy path"),
                "unexpected error for '{path:?}': {err}"
            );
        }
    }

    #[test]
    fn prepare_node_request_preserves_colons_and_percent_encoded_utf8_and_rejects_breakers() {
        let target = make_proxy_target("https://sheets.googleapis.com".to_string());
        for path in [
            "v4/spreadsheets/book/values/A1:E2",
            "v4/spreadsheets/book/values/A1%3AE2",
            "v4/spreadsheets/book/values/%E8%B4%B9%E7%94%A8%21A1%3AQ3",
            "v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B",
            "v4/spreadsheets/book/values/%27Sheet%27%21A1%3AE2",
            "v4/spreadsheets/book/values/Sheet1%21A1:append",
            "v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B:append",
        ] {
            let prepared =
                prepare_node_request(&target, path, None, vec![], &[], &[], None, &[]).unwrap();
            assert_eq!(prepared.path.as_str(), format!("/{path}"));
        }
        for bad in [
            "v4/%FF/%252e%252e",
            "v4/a%0ab",
            "https://evil.com/x",
            "v4/a/../b",
        ] {
            assert!(
                prepare_node_request(&target, bad, None, vec![], &[], &[], None, &[]).is_err(),
                "expected node request path '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn validate_path_injection_prefix_rejects_bad_chars() {
        assert!(validate_path_injection_prefix("").is_err());
        assert!(validate_path_injection_prefix("a/b").is_err());
        assert!(validate_path_injection_prefix("a b").is_err());
        assert!(validate_path_injection_prefix("a%20b").is_err());
        assert!(validate_path_injection_prefix("a..b").is_err());
        assert!(validate_path_injection_prefix("bot").is_ok());
    }

    #[test]
    fn validate_path_injection_credential_rejects_traversal() {
        assert!(validate_path_injection_credential("../etc").is_err());
        assert!(validate_path_injection_credential("token123").is_ok());
        assert!(validate_path_injection_credential("").is_err());
    }

    #[test]
    fn build_forward_path_with_path_cred() {
        let creds = vec![DelegatedCredential {
            provider_slug: String::new(),
            injection_method: "path".to_string(),
            injection_key: "bot".to_string(),
            credential: "TOKEN".to_string().into(),
        }];
        assert_eq!(
            build_forward_path("v1/send", &creds).unwrap().as_str(),
            "botTOKEN/v1/send"
        );
    }

    #[test]
    fn build_forward_path_empty_path() {
        let creds = vec![DelegatedCredential {
            provider_slug: String::new(),
            injection_method: "path".to_string(),
            injection_key: "bot".to_string(),
            credential: "T".to_string().into(),
        }];
        assert_eq!(build_forward_path("", &creds).unwrap().as_str(), "botT");
    }

    #[test]
    fn build_forward_path_no_creds() {
        assert_eq!(
            build_forward_path("/v1/models", &[]).unwrap().as_str(),
            "v1/models"
        );
    }

    // ---- credential_header_name tests ----

    #[test]
    fn credential_header_name_bearer_returns_authorization() {
        let target = ProxyTarget {
            platform_binding: false,
            apex_binding: None,
            catalog_is_public: false,
            catalog_slug: None,
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending: false,
            target_id: None,
            base_url: String::new(),
            auth_method: "bearer".to_string(),
            auth_key_name: String::new(),
            credential: Default::default(),
            service: test_minimal_downstream(),
            catalog_default_headers: Default::default(),
            user_service_default_headers: vec![],
            ws_frame_injections: vec![],
            connection_id: None,
        };
        assert_eq!(
            credential_header_name(&target),
            Some("authorization".to_string())
        );
    }

    #[test]
    fn credential_header_name_header_with_custom_name() {
        let target = ProxyTarget {
            platform_binding: false,
            apex_binding: None,
            catalog_is_public: false,
            catalog_slug: None,
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending: false,
            target_id: None,
            base_url: String::new(),
            auth_method: "header".to_string(),
            auth_key_name: "X-Api-Key".to_string(),
            credential: Default::default(),
            service: test_minimal_downstream(),
            catalog_default_headers: Default::default(),
            user_service_default_headers: vec![],
            ws_frame_injections: vec![],
            connection_id: None,
        };
        assert_eq!(
            credential_header_name(&target),
            Some("X-Api-Key".to_string())
        );
    }

    #[test]
    fn credential_header_name_header_with_empty_key() {
        let target = ProxyTarget {
            platform_binding: false,
            apex_binding: None,
            catalog_is_public: false,
            catalog_slug: None,
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending: false,
            target_id: None,
            base_url: String::new(),
            auth_method: "header".to_string(),
            auth_key_name: "  ".to_string(),
            credential: Default::default(),
            service: test_minimal_downstream(),
            catalog_default_headers: Default::default(),
            user_service_default_headers: vec![],
            ws_frame_injections: vec![],
            connection_id: None,
        };
        assert_eq!(credential_header_name(&target), None);
    }

    #[test]
    fn credential_header_name_none_method() {
        let target = ProxyTarget {
            platform_binding: false,
            apex_binding: None,
            catalog_is_public: false,
            catalog_slug: None,
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending: false,
            target_id: None,
            base_url: String::new(),
            auth_method: "none".to_string(),
            auth_key_name: String::new(),
            credential: Default::default(),
            service: test_minimal_downstream(),
            catalog_default_headers: Default::default(),
            user_service_default_headers: vec![],
            ws_frame_injections: vec![],
            connection_id: None,
        };
        assert_eq!(credential_header_name(&target), None);
    }

    #[test]
    fn credential_header_name_query_method() {
        let target = ProxyTarget {
            platform_binding: false,
            apex_binding: None,
            catalog_is_public: false,
            catalog_slug: None,
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending: false,
            target_id: None,
            base_url: String::new(),
            auth_method: "query".to_string(),
            auth_key_name: "key".to_string(),
            credential: Default::default(),
            service: test_minimal_downstream(),
            catalog_default_headers: Default::default(),
            user_service_default_headers: vec![],
            ws_frame_injections: vec![],
            connection_id: None,
        };
        assert_eq!(credential_header_name(&target), None);
    }

    #[test]
    fn credential_header_name_aws_sigv4() {
        let target = ProxyTarget {
            platform_binding: false,
            apex_binding: None,
            catalog_is_public: false,
            catalog_slug: None,
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending: false,
            target_id: None,
            base_url: String::new(),
            auth_method: "aws_sigv4".to_string(),
            auth_key_name: String::new(),
            credential: Default::default(),
            service: test_minimal_downstream(),
            catalog_default_headers: Default::default(),
            user_service_default_headers: vec![],
            ws_frame_injections: vec![],
            connection_id: None,
        };
        assert_eq!(
            credential_header_name(&target),
            Some("authorization".to_string())
        );
    }

    // ---- prepare_delegated_request ----

    #[test]
    fn prepare_delegated_request_bearer_adds_header() {
        let creds = vec![DelegatedCredential {
            provider_slug: "p".into(),
            injection_method: "bearer".into(),
            injection_key: "Authorization".into(),
            credential: "tok123".to_owned().into(),
        }];
        let req = prepare_delegated_request("v1/x", None, &creds).unwrap();
        assert_eq!(
            req.delegated_headers,
            vec![("Authorization".to_string(), "Bearer tok123".to_string())]
        );
    }

    #[test]
    fn prepare_delegated_request_query_appends() {
        let creds = vec![DelegatedCredential {
            provider_slug: "p".into(),
            injection_method: "query".into(),
            injection_key: "api_key".into(),
            credential: "secret".to_owned().into(),
        }];
        let req = prepare_delegated_request("v1/x", Some("foo=bar"), &creds).unwrap();
        assert!(req.query.unwrap().contains("api_key=secret"));
    }

    // ---- extend_with_path_credential ----

    #[test]
    fn extend_with_path_credential_skips_non_path() {
        let target = ProxyTarget {
            platform_binding: false,
            apex_binding: None,
            catalog_is_public: false,
            catalog_slug: None,
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending: false,
            target_id: None,
            base_url: String::new(),
            auth_method: "bearer".to_string(),
            auth_key_name: String::new(),
            credential: "tok".to_string().into(),
            service: test_minimal_downstream(),
            catalog_default_headers: Default::default(),
            user_service_default_headers: vec![],
            ws_frame_injections: vec![],
            connection_id: None,
        };
        let mut delegated = Vec::new();
        extend_with_path_credential(&mut delegated, &target);
        assert!(delegated.is_empty());
    }

    #[test]
    fn extend_with_path_credential_appends_for_path() {
        let target = ProxyTarget {
            platform_binding: false,
            apex_binding: None,
            catalog_is_public: false,
            catalog_slug: None,
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending: false,
            target_id: None,
            base_url: String::new(),
            auth_method: "path".to_string(),
            auth_key_name: "bot".to_string(),
            credential: "TOKEN".to_string().into(),
            service: test_minimal_downstream(),
            catalog_default_headers: Default::default(),
            user_service_default_headers: vec![],
            ws_frame_injections: vec![],
            connection_id: None,
        };
        let mut delegated = Vec::new();
        extend_with_path_credential(&mut delegated, &target);
        assert_eq!(delegated.len(), 1);
        assert_eq!(delegated[0].injection_method, "path");
    }

    fn authority_test_key(credential_type: &str) -> UserApiKey {
        UserApiKey {
            secret_context_versions: Default::default(),
            oauth_app_observation: None,
            credential_source: None,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            label: "authority-test".to_string(),
            credential_type: credential_type.to_string(),
            credential_encrypted: None,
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
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    #[tokio::test]
    async fn read_only_materializability_covers_refresh_seed_cached_and_node_shapes() {
        let Some(db) = connect_test_database("proxy_materializable_authority").await else {
            return;
        };

        let mut oauth_refresh_only = authority_test_key("oauth2");
        oauth_refresh_only.provider_config_id = Some("provider-alpha".to_string());
        oauth_refresh_only.connection_id = Some("connection-alpha".to_string());
        oauth_refresh_only.refresh_token_encrypted = Some(vec![1]);
        assert!(
            credential_is_materializable(&db, &oauth_refresh_only)
                .await
                .unwrap()
        );

        let mut oauth_expired_cached = oauth_refresh_only.clone();
        oauth_expired_cached.access_token_encrypted = Some(vec![2]);
        oauth_expired_cached.expires_at = Some(chrono::Utc::now() - chrono::Duration::minutes(1));
        assert!(
            credential_is_materializable(&db, &oauth_expired_cached)
                .await
                .unwrap(),
            "an expired cached token remains executable via its durable refresh seed"
        );

        let mut gcp_seed_only = authority_test_key("gcp_service_account");
        gcp_seed_only.credential_encrypted = Some(vec![3]);
        assert!(
            credential_is_materializable(&db, &gcp_seed_only)
                .await
                .unwrap(),
            "GCP execution can mint from the durable service-account seed"
        );

        let node_managed = authority_test_key("node_managed");
        assert!(
            !credential_is_materializable(&db, &node_managed)
                .await
                .unwrap(),
            "node-managed credentials are intentionally unavailable to server fallback"
        );

        let mut ordinary = authority_test_key("api_key");
        ordinary.credential_encrypted = Some(vec![4]);
        assert!(credential_is_materializable(&db, &ordinary).await.unwrap());
    }

    #[test]
    fn missing_credential_error_oauth2_with_provider() {
        let key = UserApiKey {
            secret_context_versions: Default::default(),
            oauth_app_observation: None,
            credential_source: None,
            id: "k".into(),
            user_id: "u".into(),
            label: "l".into(),
            credential_type: "oauth2".into(),
            credential_encrypted: None,
            access_token_encrypted: None,
            refresh_token_encrypted: None,
            token_scopes: None,
            expires_at: None,
            provider_config_id: Some("p".into()),
            connection_id: None,
            oauth_attempt_nonce: None,
            status: "active".into(),
            last_used_at: None,
            last_authorized_at: None,
            error_message: None,
            source: None,
            source_id: None,
            user_oauth_client_id_encrypted: None,
            user_oauth_client_secret_encrypted: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            credential_epoch: 1,
        };
        let err = missing_user_api_key_credential_error(&key);
        assert!(
            matches!(err, AppError::CredentialUnavailable(m) if m.contains("OAuth connection"))
        );
    }

    #[test]
    fn missing_credential_error_api_key() {
        let key = UserApiKey {
            secret_context_versions: Default::default(),
            oauth_app_observation: None,
            credential_source: None,
            id: "k".into(),
            user_id: "u".into(),
            label: "l".into(),
            credential_type: "api_key".into(),
            credential_encrypted: None,
            access_token_encrypted: None,
            refresh_token_encrypted: None,
            token_scopes: None,
            expires_at: None,
            provider_config_id: None,
            connection_id: None,
            oauth_attempt_nonce: None,
            user_oauth_client_id_encrypted: None,
            user_oauth_client_secret_encrypted: None,
            status: "active".into(),
            last_used_at: None,
            last_authorized_at: None,
            error_message: None,
            source: None,
            source_id: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            credential_epoch: 1,
        };
        let err = missing_user_api_key_credential_error(&key);
        assert!(matches!(err, AppError::CredentialUnavailable(m) if m.contains("No credential")));
    }

    // ---- forward header: AWS and GCP prefixes ----

    #[test]
    fn forward_allowlist_accepts_aws_prefixed_headers() {
        assert!(is_allowed_forward_header("x-amz-target"));
        assert!(is_allowed_forward_header("x-amz-date"));
    }

    #[test]
    fn forward_allowlist_accepts_gcp_prefixed_headers() {
        assert!(is_allowed_forward_header("x-goog-user-project"));
    }

    #[test]
    fn default_proxy_user_agent_contains_version() {
        assert!(DEFAULT_PROXY_USER_AGENT.starts_with("NyxID-Proxy/"));
    }

    // ---- contains_dot_segment edge cases ----

    #[test]
    fn contains_dot_segment_empty_string() {
        assert!(!contains_dot_segment(""));
    }

    #[test]
    fn contains_dot_segment_leading_dot_segment() {
        assert!(contains_dot_segment("./a/b"));
        assert!(contains_dot_segment("../a/b"));
    }

    #[test]
    fn contains_dot_segment_trailing_dot_segment() {
        assert!(contains_dot_segment("a/b/."));
        assert!(contains_dot_segment("a/b/.."));
    }

    #[test]
    fn contains_dot_segment_only_dot() {
        assert!(contains_dot_segment("."));
        assert!(contains_dot_segment(".."));
    }

    #[test]
    fn contains_dot_segment_similar_but_safe() {
        assert!(!contains_dot_segment("a/...b/c"));
        assert!(!contains_dot_segment("a/.hidden/b"));
        assert!(!contains_dot_segment("..config"));
    }

    // ---- credential_header_name ----

    fn make_proxy_target_with_auth(auth_method: &str, auth_key_name: &str) -> ProxyTarget {
        let mut ds = test_minimal_downstream();
        ds.token_exchange_config = None;
        ProxyTarget {
            platform_binding: false,
            apex_binding: None,
            catalog_is_public: false,
            catalog_slug: None,
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending: false,
            target_id: None,
            base_url: "https://example.test".into(),
            auth_method: auth_method.into(),
            auth_key_name: auth_key_name.into(),
            credential: "secret".to_owned().into(),
            service: ds,
            catalog_default_headers: Default::default(),
            user_service_default_headers: vec![],
            ws_frame_injections: vec![],
            connection_id: None,
        }
    }

    #[test]
    fn credential_header_name_bearer() {
        let t = make_proxy_target_with_auth("bearer", "");
        assert_eq!(credential_header_name(&t), Some("authorization".into()));
    }

    #[test]
    fn credential_header_name_bot_bearer() {
        let t = make_proxy_target_with_auth("bot_bearer", "");
        assert_eq!(credential_header_name(&t), Some("authorization".into()));
    }

    #[test]
    fn credential_header_name_basic() {
        let t = make_proxy_target_with_auth("basic", "");
        assert_eq!(credential_header_name(&t), Some("authorization".into()));
    }

    #[test]
    fn credential_header_name_aws_sigv4_via_helper() {
        let t = make_proxy_target_with_auth("aws_sigv4", "");
        assert_eq!(credential_header_name(&t), Some("authorization".into()));
    }

    #[test]
    fn credential_header_name_header_custom() {
        let t = make_proxy_target_with_auth("header", "X-Api-Key");
        assert_eq!(credential_header_name(&t), Some("X-Api-Key".into()));
    }

    #[test]
    fn assistant_authorization_survives_cookie_and_jwt_on_direct_and_node_paths() {
        let mut target = make_proxy_target_with_auth("none", "");
        target.service.forward_access_token = true;
        target.catalog_default_headers = crate::services::proxy_service::CatalogHeaders::for_base(
            &target.base_url,
            vec![DefaultRequestHeader {
                name: "Authorization".into(),
                value: "Bearer catalog".to_owned().into(),
                overridable: false,
                sensitive: true,
            }],
        );
        let extra = vec![("aUtHoRiZaTiOn".into(), "Bearer assistant-key".into())];
        for caller in [None, Some("human-jwt")] {
            // Direct HTTP assembles shared headers, then applies bearer forwarding.
            let headers = build_effective_outbound_headers(
                &target,
                vec![("AUTHORIZATION".into(), "Bearer caller".into())],
                &[],
                &[],
                &extra,
            );
            let mut request = reqwest::Client::new().post("https://example.test/v1/responses");
            for (name, value) in &headers {
                request = request.header(name, value);
            }
            if let Some(token) = forwarded_caller_token(&target, caller, &extra) {
                request = request.bearer_auth(token);
            }
            let request = request.build().unwrap();
            assert_eq!(request.headers().get_all("authorization").iter().count(), 1);
            assert_eq!(request.headers()["authorization"], "Bearer assistant-key");
            // Node HTTP applies caller forwarding before the shared assembly.
            let mut node_headers = vec![];
            if let Some(token) = forwarded_caller_token(&target, caller, &extra) {
                node_headers.push(("authorization".into(), format!("Bearer {token}")));
            }
            let headers = build_effective_outbound_headers(&target, node_headers, &[], &[], &extra);
            let auth: Vec<_> = headers
                .iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case("authorization"))
                .collect();
            assert_eq!(auth.len(), 1);
            assert_eq!(auth[0].1, "Bearer assistant-key");
        }
        assert_eq!(
            forwarded_caller_token(&target, Some("human-jwt"), &[]),
            Some("human-jwt")
        );
    }

    #[test]
    fn effective_headers_include_non_overridable_operation_defaults() {
        let mut target = make_proxy_target_with_auth("none", "");
        target.catalog_default_headers = crate::services::proxy_service::CatalogHeaders::for_base(
            &target.base_url,
            vec![DefaultRequestHeader {
                name: "X-Amz-Target".to_string(),
                value: "Catalog.Write".to_string().into(),
                overridable: false,
                sensitive: false,
            }],
        );
        let headers = build_effective_outbound_headers(
            &target,
            vec![("x-amz-target".to_string(), "Caller.Write".to_string())],
            &[],
            &[],
            &[],
        );
        let operation_headers: Vec<_> = headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("x-amz-target"))
            .collect();
        assert_eq!(operation_headers.len(), 1);
        assert_eq!(operation_headers[0].1, "Catalog.Write");
    }

    #[test]
    fn proxy_idempotency_key_default_conflicts_and_missing_caller() {
        let mut caller = http::HeaderMap::new();
        caller.insert("idempotency-key", "original".parse().unwrap());
        for catalog in [false, true] {
            for (value, overridable, conflict) in [
                ("original", false, false),
                ("different", true, false),
                ("different", false, true),
            ] {
                let mut target = make_proxy_target_with_auth("none", "");
                let defaults = vec![DefaultRequestHeader {
                    name: "IDEMPOTENCY-Key".into(),
                    value: value.to_owned().into(),
                    overridable,
                    sensitive: false,
                }];
                if catalog {
                    target.catalog_default_headers =
                        CatalogHeaders::for_base(&target.base_url, defaults);
                } else {
                    target.user_service_default_headers = defaults;
                }
                let validation = prepare_idempotency_defaults(&mut target, &caller);
                if conflict {
                    assert!(matches!(validation, Err(AppError::ValidationError(_))));
                } else {
                    validation.unwrap();
                    let effective = build_effective_outbound_headers(
                        &target,
                        collect_forward_headers(&caller),
                        &[],
                        &[],
                        &[],
                    );
                    let mut keys = effective
                        .iter()
                        .filter(|(k, _)| k.eq_ignore_ascii_case("idempotency-key"));
                    assert!(keys.next().is_some_and(|(_, v)| v == "original"));
                    assert!(keys.next().is_none());
                }
                prepare_idempotency_defaults(&mut target, &http::HeaderMap::new()).unwrap();
                let empty = build_effective_outbound_headers(&target, vec![], &[], &[], &[]);
                assert!(
                    !empty
                        .iter()
                        .any(|(k, _)| k.eq_ignore_ascii_case("idempotency-key"))
                );
            }
        }
    }

    #[test]
    fn proxy_idempotency_key_preserves_utf8_and_rejects_unrepresentable_bytes() {
        let mut headers = http::HeaderMap::new();
        let raw = b"opaque-\xc3\xa9";
        headers.insert(
            "idempotency-key",
            http::HeaderValue::from_bytes(raw).unwrap(),
        );
        normalize_idempotency_key(&mut headers).unwrap();
        assert!(headers["idempotency-key"].is_sensitive());
        assert!(collect_forward_headers(&headers)[0].1.as_bytes() == raw);
        headers.insert(
            "idempotency-key",
            http::HeaderValue::from_bytes(b"\xff").unwrap(),
        );
        assert!(matches!(
            normalize_idempotency_key(&mut headers),
            Err(AppError::ValidationError(_))
        ));
    }

    #[test]
    fn effective_headers_apply_caller_and_default_precedence_after_shared_admission() {
        let mut target = make_proxy_target_with_auth("none", "");
        target.catalog_default_headers = crate::services::proxy_service::CatalogHeaders::for_base(
            &target.base_url,
            vec![
                DefaultRequestHeader {
                    name: "Content-Type".to_string(),
                    value: "application/octet-stream".to_string().into(),
                    overridable: true,
                    sensitive: false,
                },
                DefaultRequestHeader {
                    name: "Idempotency-Key".to_string(),
                    value: "catalog-key".to_string().into(),
                    overridable: true,
                    sensitive: false,
                },
                DefaultRequestHeader {
                    name: "X-Trace-ID".to_string(),
                    value: "catalog-trace".to_string().into(),
                    overridable: false,
                    sensitive: false,
                },
            ],
        );
        target.user_service_default_headers = vec![DefaultRequestHeader {
            name: "x-trace-id".to_string(),
            value: "user-service-trace".to_string().into(),
            overridable: false,
            sensitive: false,
        }];

        let mut caller = http::HeaderMap::new();
        caller.insert("content-type", "application/json".parse().unwrap());
        caller.insert("idempotency-key", "caller-key".parse().unwrap());
        caller.insert("x-trace-id", "caller-trace".parse().unwrap());

        let effective = build_effective_outbound_headers(
            &target,
            collect_forward_headers(&caller),
            &[],
            &[],
            &[],
        );
        for (name, expected) in [
            ("content-type", "application/json"),
            ("idempotency-key", "caller-key"),
            ("x-trace-id", "user-service-trace"),
        ] {
            let matching: Vec<_> = effective
                .iter()
                .filter(|(actual_name, _)| actual_name.eq_ignore_ascii_case(name))
                .collect();
            assert_eq!(matching.len(), 1, "{name} must be single-valued");
            assert_eq!(matching[0].1, expected);
        }
    }

    #[test]
    fn credential_header_name_header_empty_key() {
        let t = make_proxy_target_with_auth("header", "  ");
        assert_eq!(credential_header_name(&t), None);
    }

    #[test]
    fn credential_header_name_query_returns_none() {
        let t = make_proxy_target_with_auth("query", "api_key");
        assert_eq!(credential_header_name(&t), None);
    }

    #[test]
    fn credential_header_name_path_returns_none() {
        let t = make_proxy_target_with_auth("path", "bot");
        assert_eq!(credential_header_name(&t), None);
    }

    #[test]
    fn credential_header_name_none_returns_none() {
        let t = make_proxy_target_with_auth("none", "");
        assert_eq!(credential_header_name(&t), None);
    }

    #[test]
    fn credential_header_name_body_returns_none() {
        let t = make_proxy_target_with_auth("body", "app_secret");
        assert_eq!(credential_header_name(&t), None);
    }

    // ---- inject_credential_into_json_body ----

    #[test]
    fn body_injection_creates_new_object_when_empty() {
        let result = inject_credential_into_json_body(None, "api_key", "sk-123").unwrap();
        let v: serde_json::Value = serde_json::from_slice(&result).unwrap();
        assert_eq!(v["api_key"], "sk-123");
    }

    #[test]
    fn body_injection_creates_new_object_from_empty_bytes() {
        let result = inject_credential_into_json_body(Some(b""), "secret", "val").unwrap();
        let v: serde_json::Value = serde_json::from_slice(&result).unwrap();
        assert_eq!(v["secret"], "val");
    }

    #[test]
    fn body_injection_merges_into_existing_object_via_helper() {
        let existing = br#"{"model":"gpt-4"}"#;
        let result = inject_credential_into_json_body(Some(existing), "api_key", "sk-x").unwrap();
        let v: serde_json::Value = serde_json::from_slice(&result).unwrap();
        assert_eq!(v["model"], "gpt-4");
        assert_eq!(v["api_key"], "sk-x");
    }

    #[test]
    fn body_injection_does_not_overwrite_existing_key() {
        let existing = br#"{"api_key":"user-provided"}"#;
        let result =
            inject_credential_into_json_body(Some(existing), "api_key", "injected").unwrap();
        let v: serde_json::Value = serde_json::from_slice(&result).unwrap();
        assert_eq!(v["api_key"], "user-provided");
    }

    // ---- prepare_delegated_request ----

    #[test]
    fn prepare_delegated_bearer_injection() {
        let creds = vec![DelegatedCredential {
            provider_slug: "openai".into(),
            injection_method: "bearer".into(),
            injection_key: "Authorization".into(),
            credential: "sk-123".to_owned().into(),
        }];
        let result = prepare_delegated_request("/chat", None, &creds).unwrap();
        assert_eq!(result.path.as_str(), "chat");
        assert_eq!(result.delegated_headers.len(), 1);
        assert_eq!(result.delegated_headers[0].0, "Authorization");
        assert_eq!(result.delegated_headers[0].1, "Bearer sk-123");
        assert!(result.query.is_none());
    }

    #[test]
    fn prepare_delegated_header_injection() {
        let creds = vec![DelegatedCredential {
            provider_slug: "custom".into(),
            injection_method: "header".into(),
            injection_key: "X-Api-Key".into(),
            credential: "key-abc".to_owned().into(),
        }];
        let result = prepare_delegated_request("/api", None, &creds).unwrap();
        assert_eq!(result.delegated_headers.len(), 1);
        assert_eq!(result.delegated_headers[0].0, "X-Api-Key");
        assert_eq!(result.delegated_headers[0].1, "key-abc");
    }

    #[test]
    fn prepare_delegated_query_injection() {
        let creds = vec![DelegatedCredential {
            provider_slug: "maps".into(),
            injection_method: "query".into(),
            injection_key: "key".into(),
            credential: "maps-key".to_owned().into(),
        }];
        let result = prepare_delegated_request("/geocode", None, &creds).unwrap();
        assert!(result.delegated_headers.is_empty());
        assert_eq!(result.query.as_deref(), Some("key=maps-key"));
    }

    #[test]
    fn prepare_delegated_query_appends_to_existing() {
        let creds = vec![DelegatedCredential {
            provider_slug: "maps".into(),
            injection_method: "query".into(),
            injection_key: "key".into(),
            credential: "maps-key".to_owned().into(),
        }];
        let result = prepare_delegated_request("/geocode", Some("address=NYC"), &creds).unwrap();
        assert_eq!(result.query.as_deref(), Some("address=NYC&key=maps-key"));
    }

    #[test]
    fn prepare_delegated_multiple_creds() {
        let creds = vec![
            DelegatedCredential {
                provider_slug: "a".into(),
                injection_method: "bearer".into(),
                injection_key: "Authorization".into(),
                credential: "tok-a".to_owned().into(),
            },
            DelegatedCredential {
                provider_slug: "b".into(),
                injection_method: "query".into(),
                injection_key: "secret".into(),
                credential: "sec-b".to_owned().into(),
            },
        ];
        let result = prepare_delegated_request("/multi", None, &creds).unwrap();
        assert_eq!(result.delegated_headers.len(), 1);
        assert_eq!(result.query.as_deref(), Some("secret=sec-b"));
    }

    #[test]
    fn prepare_delegated_empty_creds() {
        let result = prepare_delegated_request("/plain", Some("q=1"), &[]).unwrap();
        assert_eq!(result.path.as_str(), "plain");
        assert_eq!(result.query.as_deref(), Some("q=1"));
        assert!(result.delegated_headers.is_empty());
    }

    // ---- validate_path_injection edge cases ----

    #[test]
    fn validate_path_injection_prefix_accepts_valid() {
        assert!(validate_path_injection_prefix("bot").is_ok());
        assert!(validate_path_injection_prefix("prefix123").is_ok());
    }

    #[test]
    fn validate_path_injection_credential_accepts_valid() {
        assert!(validate_path_injection_credential("token123").is_ok());
        assert!(validate_path_injection_credential("abc-def").is_ok());
    }

    // ---- percent encoding edge cases ----

    #[test]
    fn contains_percent_encoded_path_breaker_backslash() {
        assert!(contains_percent_encoded_path_breaker("a%5Cb"));
        assert!(contains_percent_encoded_path_breaker("a%5cb"));
    }

    #[test]
    fn contains_percent_encoded_path_breaker_null() {
        assert!(contains_percent_encoded_path_breaker("a%00b"));
    }

    #[test]
    fn contains_percent_encoded_path_breaker_query() {
        assert!(contains_percent_encoded_path_breaker("a%3Fb"));
        assert!(contains_percent_encoded_path_breaker("a%3fb"));
    }

    #[test]
    fn contains_percent_encoded_path_breaker_fragment() {
        assert!(contains_percent_encoded_path_breaker("a%23b"));
    }

    #[test]
    fn contains_percent_encoded_path_breaker_safe_strings() {
        assert!(!contains_percent_encoded_path_breaker("hello-world"));
        assert!(!contains_percent_encoded_path_breaker("a%20b"));
    }

    #[test]
    fn contains_nested_percent_encoded_safe() {
        assert!(!contains_nested_percent_encoded_path_breaker("hello"));
        assert!(!contains_nested_percent_encoded_path_breaker("a%20b"));
    }
}
