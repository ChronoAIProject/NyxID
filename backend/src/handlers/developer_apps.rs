use axum::{
    Json,
    extract::{Path, State},
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::handlers::admin_helpers::require_admin;
use crate::models::oauth_client::{COLLECTION_NAME as OAUTH_CLIENTS, OauthClient};
use crate::mw::auth::AuthUser;
use crate::services::{
    developer_webhook_service, oauth_broker_service, oauth_client_service, org_service,
    webhook_delivery_service,
};
use crate::telemetry::{TelemetryContext, TelemetryEvent, emit_event, hash_short_id};
use mongodb::bson::doc;

/// Resolve which user_id owns this developer OAuth client and whether the
/// actor may modify it. The OauthClient's `created_by` field is the
/// owner -- if it points at an org user, org admins can manage it; org
/// members and viewers cannot.
///
/// `OrgMembership.allowed_service_ids` is *not* applied here. That scope
/// lives in `UserService.id` space and gates which proxyable services
/// an admin may manage; an OAuth client is a developer app identity,
/// not a service. Org admins manage every org-owned OAuth client as a
/// unit.
pub(crate) async fn resolve_developer_app_write_owner(
    state: &AppState,
    actor: &str,
    client_id: &str,
) -> AppResult<String> {
    let client = state
        .db
        .collection::<OauthClient>(OAUTH_CLIENTS)
        .find_one(doc! { "_id": client_id })
        .await?
        .ok_or_else(|| AppError::NotFound("OAuth client not found".to_string()))?;

    let owner = client
        .created_by
        .as_deref()
        .ok_or_else(|| AppError::NotFound("OAuth client not found".to_string()))?;

    let access = org_service::resolve_owner_access(&state.db, actor, owner).await?;
    if !access.can_read() {
        return Err(AppError::NotFound("OAuth client not found".to_string()));
    }
    if !access.can_write() {
        return Err(AppError::OrgRoleInsufficient(
            "you do not have permission to modify this OAuth client".to_string(),
        ));
    }
    Ok(owner.to_string())
}

/// Read variant: any active member of the owning org (or the direct
/// creator) may view the client. See `resolve_developer_app_write_owner`
/// for why the membership scope is not applied at the resource level.
async fn resolve_developer_app_read_owner(
    state: &AppState,
    actor: &str,
    client_id: &str,
) -> AppResult<String> {
    let client = state
        .db
        .collection::<OauthClient>(OAUTH_CLIENTS)
        .find_one(doc! { "_id": client_id })
        .await?
        .ok_or_else(|| AppError::NotFound("OAuth client not found".to_string()))?;

    let owner = client
        .created_by
        .as_deref()
        .ok_or_else(|| AppError::NotFound("OAuth client not found".to_string()))?;

    let access = org_service::resolve_owner_access(&state.db, actor, owner).await?;
    if !access.can_read() {
        return Err(AppError::NotFound("OAuth client not found".to_string()));
    }
    Ok(owner.to_string())
}

// ── Request / Response DTOs ──

#[derive(Deserialize)]
pub struct CreateDeveloperOAuthClientRequest {
    pub name: String,
    pub redirect_uris: Vec<String>,
    pub client_type: Option<String>,
    /// Space-separated delegation scopes (empty = token exchange disabled).
    pub delegation_scopes: Option<String>,
    pub broker_capability_enabled: Option<bool>,
    pub revocation_webhook_url: Option<String>,
    pub revocation_webhook_secret: Option<String>,
    /// OIDC scopes this client is allowed to request (e.g. `["openid", "profile", "email", "roles"]`).
    /// Defaults to `["openid", "profile", "email"]` when omitted; `[]` canonicalizes to `["openid"]`.
    pub allowed_scopes: Option<Vec<String>>,
    /// When set, create this OAuth client under the given org. The
    /// `created_by` field is set to the org's user_id, making the client
    /// manageable by every admin of that org. The caller must be an admin
    /// of the target org.
    pub target_org_id: Option<String>,
    /// Catalog service slugs this app requests by default at consent time.
    /// Each slug must exist in the service catalog.
    pub default_service_catalog_slugs: Option<Vec<String>>,
}

#[derive(Deserialize)]
pub struct UpdateDeveloperOAuthClientRequest {
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub token_issuer: Option<Option<String>>,
    pub name: Option<String>,
    pub redirect_uris: Option<Vec<String>>,
    /// Space-separated delegation scopes (empty = token exchange disabled).
    pub delegation_scopes: Option<String>,
    pub broker_capability_enabled: Option<bool>,
    pub revocation_webhook_url: Option<String>,
    pub revocation_webhook_secret: Option<String>,
    /// OIDC scopes this client is allowed to request. `[]` canonicalizes to `["openid"]`.
    pub allowed_scopes: Option<Vec<String>>,
    /// Catalog service slugs this app requests by default at consent time.
    /// `[]` clears the list; omitted leaves it unchanged.
    pub default_service_catalog_slugs: Option<Vec<String>>,
}

#[derive(Serialize)]
pub struct DeveloperOAuthClientResponse {
    pub token_issuer: Option<String>,
    pub available_issuers: Vec<String>,
    pub recommended_issuer: String,
    pub id: String,
    pub client_name: String,
    pub client_type: String,
    pub redirect_uris: Vec<String>,
    pub allowed_scopes: String,
    pub delegation_scopes: String,
    pub broker_capability_enabled: bool,
    pub revocation_webhook_url: Option<String>,
    pub connection_webhook_url: Option<String>,
    pub connection_webhook_enabled: bool,
    pub is_active: bool,
    pub default_service_catalog_slugs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Minimal assistant evidence projection.  Client names, redirect URIs,
/// scopes, webhook URLs, and the optional client secret are intentionally
/// absent because they are user-controlled or secret-bearing.
#[derive(Debug, Serialize)]
pub struct DeveloperOAuthClientAuthorizationEvidenceResponse {
    pub id: String,
    pub broker_capability_enabled: bool,
    pub connection_webhook_enabled: bool,
    pub is_active: bool,
    pub created_at: String,
    pub updated_at: String,
}

impl DeveloperOAuthClientAuthorizationEvidenceResponse {
    pub fn from_client_response(response: &DeveloperOAuthClientResponse) -> Self {
        Self {
            id: response.id.clone(),
            broker_capability_enabled: response.broker_capability_enabled,
            connection_webhook_enabled: response.connection_webhook_enabled,
            is_active: response.is_active,
            created_at: response.created_at.clone(),
            updated_at: response.updated_at.clone(),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ConfigureConnectionWebhookRequest {
    pub url: String,
}

#[derive(Serialize)]
pub struct ConnectionWebhookSecretResponse {
    pub client_id: String,
    pub connection_webhook_url: String,
    pub connection_webhook_enabled: bool,
    /// Returned only by configuration and rotation endpoints.
    pub signing_secret: String,
    pub key_id: String,
}

#[derive(Debug, Serialize)]
pub struct DeveloperOAuthClientListResponse {
    pub clients: Vec<DeveloperOAuthClientResponse>,
}

#[derive(Serialize)]
pub struct RotateDeveloperClientSecretResponse {
    pub id: String,
    pub client_secret: String,
}

// ── Shared helpers ──

fn audit_issuer(state: &AppState, actor: &AuthUser, client: &OauthClient) {
    crate::services::audit_service::log_for_user(
        state.db.clone(),
        actor,
        "developer_oauth_client_updated",
        Some(
            serde_json::json!({"client_id": client.id, "changed_fields": ["token_issuer"], "token_issuer": client.token_issuer}),
        ),
    );
}

fn to_response(
    config: &crate::config::AppConfig,
    c: OauthClient,
    secret: Option<String>,
) -> DeveloperOAuthClientResponse {
    DeveloperOAuthClientResponse {
        token_issuer: c.token_issuer,
        available_issuers: config.available_issuers(),
        recommended_issuer: config.recommended_issuer(),
        id: c.id,
        client_name: c.client_name,
        client_type: c.client_type,
        redirect_uris: c.redirect_uris,
        allowed_scopes: c.allowed_scopes,
        delegation_scopes: c.delegation_scopes,
        broker_capability_enabled: c.broker_capability_enabled,
        revocation_webhook_url: c.revocation_webhook_url,
        connection_webhook_url: c.connection_webhook_url,
        connection_webhook_enabled: c.connection_webhook_enabled,
        is_active: c.is_active,
        default_service_catalog_slugs: c.default_service_catalog_slugs,
        client_secret: secret,
        created_at: c.created_at.to_rfc3339(),
        updated_at: c.updated_at.to_rfc3339(),
    }
}

/// Maximum catalog slugs an app may declare as consent defaults.
const MAX_DEFAULT_SERVICE_SLUGS: usize = 25;

/// Trim, de-duplicate, and verify each declared catalog slug against the
/// active service catalog. Unknown slugs are rejected so app owners catch
/// typos at save time instead of silently pre-selecting nothing.
async fn validate_default_service_catalog_slugs(
    state: &AppState,
    slugs: &[String],
) -> AppResult<Vec<String>> {
    let mut seen = HashSet::new();
    let mut validated = Vec::new();
    for raw in slugs {
        let slug = raw.trim();
        if slug.is_empty() {
            continue;
        }
        if !seen.insert(slug.to_string()) {
            continue;
        }
        let exists = state
            .db
            .collection::<crate::models::downstream_service::DownstreamService>(
                crate::models::downstream_service::COLLECTION_NAME,
            )
            .find_one(doc! { "slug": slug, "is_active": true })
            .await?
            .is_some();
        if !exists {
            return Err(AppError::ValidationError(format!(
                "Unknown catalog service slug: {slug}"
            )));
        }
        validated.push(slug.to_string());
    }
    if validated.len() > MAX_DEFAULT_SERVICE_SLUGS {
        return Err(AppError::ValidationError(format!(
            "At most {MAX_DEFAULT_SERVICE_SLUGS} default services may be declared"
        )));
    }
    Ok(validated)
}

fn validate_redirect_uris(redirect_uris: &[String]) -> AppResult<Vec<String>> {
    oauth_client_service::validate_redirect_uris(redirect_uris)
}

fn normalize_optional_nonempty(input: Option<&str>) -> Option<&str> {
    input.map(str::trim).filter(|value| !value.is_empty())
}

async fn require_platform_admin_for_broker_capability(
    state: &AppState,
    auth_user: &AuthUser,
    requested_broker_capability: Option<bool>,
    requested_allowed_scopes: Option<&str>,
) -> AppResult<()> {
    let requested_broker_scope = requested_allowed_scopes.is_some_and(|scopes| {
        scopes
            .split_whitespace()
            .any(|scope| scope == oauth_broker_service::BROKER_BINDING_SCOPE)
    });

    if (requested_broker_capability == Some(true) || requested_broker_scope)
        && state.broker_require_admin_capability().await?
    {
        require_admin(state, auth_user).await.map_err(|_| {
            AppError::Forbidden(
                "Broker capability must be provisioned by a platform admin".to_string(),
            )
        })?;
    }
    Ok(())
}

// ── Handlers ──

/// POST /api/v1/developer/oauth-clients
pub async fn create_my_oauth_client(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    Json(body): Json<CreateDeveloperOAuthClientRequest>,
) -> AppResult<Json<DeveloperOAuthClientResponse>> {
    create_my_oauth_client_with_id(State(state), auth_user, tele, Json(body), None).await
}

/// Internal assistant-action create path with a receipt-reserved client id.
pub(crate) async fn create_my_oauth_client_with_id(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    Json(body): Json<CreateDeveloperOAuthClientRequest>,
    reserved_id: Option<&str>,
) -> AppResult<Json<DeveloperOAuthClientResponse>> {
    if auth_user
        .token_jti
        .as_deref()
        .and_then(crate::services::oauth_broker_service::caller::binding_hash)
        .is_some()
    {
        return Err(AppError::Forbidden(
            "Caller access cannot register an app".into(),
        ));
    }
    if body.name.trim().is_empty() {
        return Err(AppError::ValidationError(
            "Client name is required".to_string(),
        ));
    }

    let validated_uris = validate_redirect_uris(&body.redirect_uris)?;
    let allowed_scopes = body
        .allowed_scopes
        .as_deref()
        .map(oauth_client_service::validate_developer_scopes)
        .transpose()?
        .unwrap_or_else(|| oauth_client_service::DEFAULT_ALLOWED_SCOPES.to_string());

    let client_type = body.client_type.as_deref().unwrap_or("public");
    if !matches!(client_type, "confidential" | "public") {
        return Err(AppError::ValidationError(
            "client_type must be 'confidential' or 'public'".to_string(),
        ));
    }

    let delegation_scopes = body.delegation_scopes.as_deref().unwrap_or("");
    oauth_client_service::validate_oauth_client_delegation_scopes(delegation_scopes)?;
    require_platform_admin_for_broker_capability(
        &state,
        &auth_user,
        body.broker_capability_enabled,
        Some(&allowed_scopes),
    )
    .await?;
    let actor = auth_user.user_id.to_string();
    let user_id = if let Some(target_org_id) = body.target_org_id.as_deref() {
        let access = org_service::resolve_owner_access(&state.db, &actor, target_org_id).await?;
        if !access.can_write() {
            return Err(AppError::OrgRoleInsufficient(
                "you must be an admin of the target org to create OAuth clients under it"
                    .to_string(),
            ));
        }
        target_org_id.to_string()
    } else {
        actor
    };

    let revocation_webhook_url =
        normalize_optional_nonempty(body.revocation_webhook_url.as_deref());
    if let Some(url) = revocation_webhook_url {
        webhook_delivery_service::validate_webhook_url(url, "revocation_webhook_url").await?;
    }
    let revocation_webhook_secret =
        normalize_optional_nonempty(body.revocation_webhook_secret.as_deref())
            .map(|secret| (state.encryption_keys.as_ref(), secret));
    let default_service_catalog_slugs = match body.default_service_catalog_slugs.as_deref() {
        Some(slugs) => validate_default_service_catalog_slugs(&state, slugs).await?,
        None => Vec::new(),
    };

    let (client, raw_secret) = oauth_client_service::create_client_with_id(
        &state.db,
        &reserved_id
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        &body.name,
        &validated_uris,
        client_type,
        &user_id,
        delegation_scopes,
        &allowed_scopes,
        crate::models::oauth_client::ScopeProvenance::Explicit,
        body.broker_capability_enabled.unwrap_or(false),
        revocation_webhook_url,
        revocation_webhook_secret,
        &default_service_catalog_slugs,
        None,
    )
    .await?;

    emit_event(
        state.telemetry.as_deref(),
        &auth_user.user_id.to_string(),
        auth_user.api_key_id.as_deref(),
        &tele,
        TelemetryEvent::OauthClientRegistered,
    )
    .await;

    Ok(Json(to_response(&state.config, client, raw_secret)))
}

#[derive(Debug, Deserialize)]
pub struct ListDeveloperAppsQuery {
    /// When set, list OAuth clients owned by the given org instead of the
    /// caller's personal scope. The caller must be an admin of that org.
    pub org_id: Option<String>,
}

/// GET /api/v1/developer/oauth-clients
pub async fn list_my_oauth_clients(
    State(state): State<AppState>,
    auth_user: AuthUser,
    axum::extract::Query(query): axum::extract::Query<ListDeveloperAppsQuery>,
) -> AppResult<Json<DeveloperOAuthClientListResponse>> {
    let actor = auth_user.user_id.to_string();
    let user_id = if let Some(target_org_id) = query.org_id.as_deref() {
        let access = org_service::resolve_owner_access(&state.db, &actor, target_org_id).await?;
        if !access.can_write() {
            return Err(AppError::OrgRoleInsufficient(
                "admin access to the target org is required to list its OAuth clients".to_string(),
            ));
        }
        target_org_id.to_string()
    } else {
        actor
    };
    let clients = oauth_client_service::list_clients_by_creator(&state.db, &user_id).await?;

    let items = clients
        .into_iter()
        .map(|c| to_response(&state.config, c, None))
        .collect();

    Ok(Json(DeveloperOAuthClientListResponse { clients: items }))
}

/// GET /api/v1/developer/oauth-clients/:client_id
pub async fn get_my_oauth_client(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(client_id): Path<String>,
) -> AppResult<Json<DeveloperOAuthClientResponse>> {
    let actor = auth_user.user_id.to_string();
    let user_id = resolve_developer_app_read_owner(&state, &actor, &client_id).await?;
    let c = oauth_client_service::get_client_for_creator(&state.db, &client_id, &user_id).await?;
    Ok(Json(to_response(&state.config, c, None)))
}

/// GET /api/v1/developer/oauth-clients/{client_id}/authorization
pub async fn get_my_oauth_client_authorization(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(client_id): Path<String>,
) -> AppResult<Json<DeveloperOAuthClientAuthorizationEvidenceResponse>> {
    let actor = auth_user.user_id.to_string();
    let owner = resolve_developer_app_read_owner(&state, &actor, &client_id).await?;
    let client =
        oauth_client_service::get_client_for_creator(&state.db, &client_id, &owner).await?;
    let detail = to_response(&state.config, client, None);
    Ok(Json(
        DeveloperOAuthClientAuthorizationEvidenceResponse::from_client_response(&detail),
    ))
}

/// PATCH /api/v1/developer/oauth-clients/:client_id
pub async fn update_my_oauth_client(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(client_id): Path<String>,
    Json(body): Json<UpdateDeveloperOAuthClientRequest>,
) -> AppResult<Json<DeveloperOAuthClientResponse>> {
    if let Some(scopes) = body.delegation_scopes.as_deref() {
        oauth_client_service::validate_oauth_client_delegation_scopes(scopes)?;
    }

    if let Some(name) = body.name.as_ref()
        && name.trim().is_empty()
    {
        return Err(AppError::ValidationError(
            "Client name cannot be empty".to_string(),
        ));
    }

    let validated_uris = body
        .redirect_uris
        .as_ref()
        .map(|uris| validate_redirect_uris(uris))
        .transpose()?;

    let actor = auth_user.user_id.to_string();
    let user_id = resolve_developer_app_write_owner(&state, &actor, &client_id).await?;
    let validated_allowed_scopes = body
        .allowed_scopes
        .as_deref()
        .map(oauth_client_service::validate_developer_scopes)
        .transpose()?;
    require_platform_admin_for_broker_capability(
        &state,
        &auth_user,
        body.broker_capability_enabled,
        validated_allowed_scopes.as_deref(),
    )
    .await?;
    let revocation_webhook_url =
        normalize_optional_nonempty(body.revocation_webhook_url.as_deref());
    if let Some(url) = revocation_webhook_url {
        webhook_delivery_service::validate_webhook_url(url, "revocation_webhook_url").await?;
    }
    let revocation_webhook_secret =
        normalize_optional_nonempty(body.revocation_webhook_secret.as_deref())
            .map(|secret| (state.encryption_keys.as_ref(), secret));
    let validated_default_slugs = match body.default_service_catalog_slugs.as_deref() {
        Some(slugs) => Some(validate_default_service_catalog_slugs(&state, slugs).await?),
        None => None,
    };

    let issuer_changed = body.token_issuer.is_some();
    state
        .config
        .validate_token_issuer(body.token_issuer.as_ref().and_then(Option::as_deref))?;
    let updated = oauth_client_service::update_client_for_creator(
        &state.db,
        &client_id,
        &user_id,
        body.name.as_deref().map(str::trim),
        validated_uris.as_deref(),
        body.delegation_scopes.as_deref(),
        validated_allowed_scopes.as_deref(),
        body.broker_capability_enabled,
        revocation_webhook_url,
        revocation_webhook_secret,
        validated_default_slugs.as_deref(),
        body.token_issuer,
    )
    .await?;

    if issuer_changed {
        audit_issuer(&state, &auth_user, &updated);
    }
    Ok(Json(to_response(&state.config, updated, None)))
}

/// POST /api/v1/developer/oauth-clients/:client_id/rotate-secret
pub async fn rotate_my_oauth_client_secret(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    Path(client_id): Path<String>,
) -> AppResult<Json<RotateDeveloperClientSecretResponse>> {
    let actor = auth_user.user_id.to_string();
    let user_id = resolve_developer_app_write_owner(&state, &actor, &client_id).await?;
    let (updated, new_secret) =
        oauth_client_service::rotate_client_secret_for_creator(&state.db, &client_id, &user_id)
            .await?;

    emit_event(
        state.telemetry.as_deref(),
        &auth_user.user_id.to_string(),
        auth_user.api_key_id.as_deref(),
        &tele,
        TelemetryEvent::OauthClientSecretRotated {
            // Hash: raw UUID would be scrubbed to `[UUID_REDACTED]`.
            client_id: hash_short_id(&updated.id),
        },
    )
    .await;

    Ok(Json(RotateDeveloperClientSecretResponse {
        id: updated.id,
        client_secret: new_secret,
    }))
}

/// PUT /api/v1/developer/oauth-clients/:client_id/connection-webhook
pub async fn configure_connection_webhook(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(client_id): Path<String>,
    Json(body): Json<ConfigureConnectionWebhookRequest>,
) -> AppResult<Json<ConnectionWebhookSecretResponse>> {
    let actor = auth_user.user_id.to_string();
    let owner = resolve_developer_app_write_owner(&state, &actor, &client_id).await?;
    let (client, signing_secret, key_id) = developer_webhook_service::configure(
        &state.db,
        &state.encryption_keys,
        &client_id,
        &owner,
        &body.url,
    )
    .await?;
    crate::services::audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "connection_webhook_configured",
        Some(serde_json::json!({ "app_id": &client.id })),
    );
    Ok(Json(ConnectionWebhookSecretResponse {
        client_id: client.id,
        connection_webhook_url: client.connection_webhook_url.unwrap_or_default(),
        connection_webhook_enabled: client.connection_webhook_enabled,
        signing_secret,
        key_id,
    }))
}

/// POST /api/v1/developer/oauth-clients/:client_id/connection-webhook/rotate-secret
pub async fn rotate_connection_webhook_secret(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(client_id): Path<String>,
) -> AppResult<Json<ConnectionWebhookSecretResponse>> {
    let actor = auth_user.user_id.to_string();
    let owner = resolve_developer_app_write_owner(&state, &actor, &client_id).await?;
    let (client, signing_secret, key_id) = developer_webhook_service::rotate_secret(
        &state.db,
        &state.encryption_keys,
        &client_id,
        &owner,
    )
    .await?;
    crate::services::audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "connection_webhook_secret_rotated",
        Some(serde_json::json!({ "app_id": &client.id })),
    );
    Ok(Json(ConnectionWebhookSecretResponse {
        client_id: client.id,
        connection_webhook_url: client.connection_webhook_url.unwrap_or_default(),
        connection_webhook_enabled: client.connection_webhook_enabled,
        signing_secret,
        key_id,
    }))
}

/// DELETE /api/v1/developer/oauth-clients/:client_id/connection-webhook
pub async fn disable_connection_webhook(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(client_id): Path<String>,
) -> AppResult<Json<DeveloperOAuthClientResponse>> {
    let actor = auth_user.user_id.to_string();
    let owner = resolve_developer_app_write_owner(&state, &actor, &client_id).await?;
    let client = developer_webhook_service::disable(&state.db, &client_id, &owner).await?;
    crate::services::audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "connection_webhook_disabled",
        Some(serde_json::json!({ "app_id": &client.id })),
    );
    Ok(Json(to_response(&state.config, client, None)))
}

/// DELETE /api/v1/developer/oauth-clients/:client_id
pub async fn delete_my_oauth_client(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(client_id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let actor = auth_user.user_id.to_string();
    let user_id = resolve_developer_app_write_owner(&state, &actor, &client_id).await?;
    oauth_client_service::delete_client_for_creator(&state.db, &client_id, &user_id).await?;
    Ok(Json(
        serde_json::json!({ "message": "OAuth client deactivated" }),
    ))
}

impl std::fmt::Debug for CreateDeveloperOAuthClientRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateDeveloperOAuthClientRequest")
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for UpdateDeveloperOAuthClientRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateDeveloperOAuthClientRequest")
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for DeveloperOAuthClientResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeveloperOAuthClientResponse")
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for RotateDeveloperClientSecretResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RotateDeveloperClientSecretResponse")
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::user::{COLLECTION_NAME as USERS, User, UserType};
    use crate::services::oauth_broker_service::BROKER_BINDING_SCOPE;
    use crate::services::role_service;
    use crate::test_utils::{
        connect_test_database, test_app_state, test_app_state_no_db, test_app_state_with_config,
        test_auth_user, test_user,
    };
    use axum::extract::State;

    fn tele() -> TelemetryContext {
        TelemetryContext::default()
    }

    async fn insert_platform_user(db: &mongodb::Database, is_admin: bool) -> String {
        role_service::seed_system_roles(db)
            .await
            .expect("seed platform roles");
        let platform_role_ids = role_service::get_platform_role_ids(db)
            .await
            .expect("platform role ids");
        let user_id = uuid::Uuid::new_v4().to_string();
        let mut user = test_user(&user_id, UserType::Person);
        if is_admin {
            user.role_ids.push(platform_role_ids.admin);
        }
        db.collection::<User>(USERS)
            .insert_one(user)
            .await
            .expect("insert platform user");
        user_id
    }

    #[tokio::test]
    async fn create_and_list_oauth_client() {
        let Some(db) = connect_test_database("h_dev_apps_create_list").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&user_id, UserType::Person))
            .await
            .unwrap();
        let state = test_app_state(db);
        let auth = test_auth_user(&user_id);

        let Json(created) = create_my_oauth_client(
            State(state.clone()),
            auth.clone(),
            tele(),
            Json(CreateDeveloperOAuthClientRequest {
                name: "Test App".to_string(),
                redirect_uris: vec!["https://example.com/callback".to_string()],
                client_type: Some("confidential".to_string()),
                delegation_scopes: None,
                broker_capability_enabled: None,
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: None,
                target_org_id: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .unwrap();

        assert_eq!(created.client_name, "Test App");
        assert_eq!(created.client_type, "confidential");
        assert!(created.client_secret.is_some());
        assert!(created.is_active);

        let Json(list) = list_my_oauth_clients(
            State(state),
            auth,
            axum::extract::Query(ListDeveloperAppsQuery { org_id: None }),
        )
        .await
        .unwrap();

        assert_eq!(list.clients.len(), 1);
        assert_eq!(list.clients[0].id, created.id);
    }

    #[tokio::test]
    async fn get_oauth_client() {
        let Some(db) = connect_test_database("h_dev_apps_get").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&user_id, UserType::Person))
            .await
            .unwrap();
        let state = test_app_state(db);
        let auth = test_auth_user(&user_id);

        let Json(created) = create_my_oauth_client(
            State(state.clone()),
            auth.clone(),
            tele(),
            Json(CreateDeveloperOAuthClientRequest {
                name: "Get App".to_string(),
                redirect_uris: vec!["https://example.com/cb".to_string()],
                client_type: None,
                delegation_scopes: None,
                broker_capability_enabled: None,
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: None,
                target_org_id: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .unwrap();

        let Json(fetched) = get_my_oauth_client(State(state), auth, Path(created.id.clone()))
            .await
            .unwrap();

        assert_eq!(fetched.id, created.id);
        assert_eq!(fetched.client_name, "Get App");
        assert!(fetched.client_secret.is_none());
    }

    #[tokio::test]
    async fn two_issuers_developer_owner_only_exact_patch_null_and_audit() {
        let db = crate::test_utils::connect_transaction_test_database("dev_issuers").await;
        let mut state = test_app_state(db.clone());
        let owner = uuid::Uuid::new_v4().to_string();
        let other = uuid::Uuid::new_v4().to_string();
        for id in [&owner, &other] {
            db.collection::<User>(USERS)
                .insert_one(test_user(id, UserType::Person))
                .await
                .unwrap();
        }
        let Json(app) = create_my_oauth_client(State(state.clone()), test_auth_user(&owner), tele(),
            Json(serde_json::from_value(serde_json::json!({"name":"Issuer","token_issuer":state.config.base_url,"redirect_uris":["https://app.example/callback"]})).unwrap())
        ).await.unwrap();
        assert_eq!(app.available_issuers, state.config.available_issuers());
        assert!(app.token_issuer.is_none());
        assert_eq!(app.available_issuers, [state.config.jwt_issuer.clone()]);
        const ISSUER: &str = "https://auth.example";
        state.config.domain_aliases.base_urls = vec![ISSUER.into()];
        state.config.domain_aliases.issuer_url = Some(ISSUER.into());
        let Json(new) = create_my_oauth_client(
            State(state.clone()),
            test_auth_user(&owner),
            tele(),
            Json(
                serde_json::from_value(
                    serde_json::json!({"name":"New app","token_issuer":"ignored",
                "redirect_uris":["https://app.example/callback"]}),
                )
                .unwrap(),
            ),
        )
        .await
        .unwrap();
        // The address the app uses decides, so nothing is stored for it.
        assert!(new.token_issuer.is_none());
        assert_eq!(new.recommended_issuer, ISSUER);
        assert_eq!(
            new.available_issuers,
            [state.config.jwt_issuer.as_str(), ISSUER]
        );
        assert!(
            oauth_client_service::get_client(&db, &app.id)
                .await
                .unwrap()
                .token_issuer
                .is_none()
        );
        let patch = |actor: &str, data| {
            update_my_oauth_client(
                State(state.clone()),
                test_auth_user(actor),
                Path(app.id.clone()),
                Json(serde_json::from_value(data).unwrap()),
            )
        };
        let change = serde_json::json!({"token_issuer":ISSUER});
        assert!(patch(&other, change.clone()).await.is_err());
        assert!(
            patch(
                &owner,
                serde_json::json!({"token_issuer":"https://foreign.example"})
            )
            .await
            .is_err()
        );
        let audit = crate::services::audit_service::notify_on_audit_write_for_user(
            "developer_oauth_client_updated",
            &owner,
        );
        let Json(saved) = patch(&owner, change).await.unwrap();
        assert_eq!(saved.token_issuer.as_deref(), Some(ISSUER));
        tokio::time::timeout(std::time::Duration::from_secs(3), audit)
            .await
            .unwrap()
            .unwrap();
        let Json(unchanged) = patch(&owner, serde_json::json!({"name":"Renamed"}))
            .await
            .unwrap();
        assert_eq!(unchanged.token_issuer, saved.token_issuer);
        assert!(
            patch(&owner, serde_json::json!({"token_issuer":null}))
                .await
                .unwrap()
                .0
                .token_issuer
                .is_none()
        );
        let row = db
            .collection::<mongodb::bson::Document>("oauth_clients")
            .find_one(mongodb::bson::doc! {"_id":app.id})
            .await
            .unwrap()
            .unwrap();
        assert!(!row.contains_key("token_issuer"));
    }

    #[tokio::test]
    async fn update_oauth_client() {
        let Some(db) = connect_test_database("h_dev_apps_update").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&user_id, UserType::Person))
            .await
            .unwrap();
        let state = test_app_state(db);
        let auth = test_auth_user(&user_id);

        let Json(created) = create_my_oauth_client(
            State(state.clone()),
            auth.clone(),
            tele(),
            Json(CreateDeveloperOAuthClientRequest {
                name: "Before Update".to_string(),
                redirect_uris: vec!["https://example.com/cb".to_string()],
                client_type: Some("confidential".to_string()),
                delegation_scopes: None,
                broker_capability_enabled: None,
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: None,
                target_org_id: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .unwrap();

        let Json(updated) = update_my_oauth_client(
            State(state),
            auth,
            Path(created.id.clone()),
            Json(UpdateDeveloperOAuthClientRequest {
                token_issuer: None,
                name: Some("After Update".to_string()),
                redirect_uris: None,
                delegation_scopes: None,
                broker_capability_enabled: Some(true),
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .unwrap();

        assert_eq!(updated.client_name, "After Update");
        assert!(updated.broker_capability_enabled);
    }

    #[tokio::test]
    async fn create_oauth_client_rejects_account_read_delegation_scope() {
        let user_id = uuid::Uuid::new_v4().to_string();
        let error = create_my_oauth_client(
            State(test_app_state_no_db().await),
            test_auth_user(&user_id),
            tele(),
            Json(CreateDeveloperOAuthClientRequest {
                name: "Disallowed Delegation App".to_string(),
                redirect_uris: vec!["https://example.com/callback".to_string()],
                client_type: Some("confidential".to_string()),
                delegation_scopes: Some("proxy:* account:read".to_string()),
                broker_capability_enabled: None,
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: None,
                target_org_id: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .expect_err("OAuth-client create must reject account:read");

        assert!(matches!(error, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn update_oauth_client_rejects_account_read_delegation_scope() {
        let user_id = uuid::Uuid::new_v4().to_string();
        let error = update_my_oauth_client(
            State(test_app_state_no_db().await),
            test_auth_user(&user_id),
            Path("client-id".to_string()),
            Json(UpdateDeveloperOAuthClientRequest {
                token_issuer: None,
                name: None,
                redirect_uris: None,
                delegation_scopes: Some("account:read".to_string()),
                broker_capability_enabled: None,
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .expect_err("OAuth-client update must reject account:read");

        assert!(matches!(error, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn create_broker_capability_rejected_for_non_admin_when_required() {
        let Some(db) = connect_test_database("h_dev_apps_broker_create_reject").await else {
            return;
        };
        let user_id = insert_platform_user(&db, false).await;
        let mut config = crate::test_utils::test_app_config();
        config.broker_require_admin_capability = true;
        let state = test_app_state_with_config(db, config);
        let auth = test_auth_user(&user_id);

        let err = create_my_oauth_client(
            State(state),
            auth,
            tele(),
            Json(CreateDeveloperOAuthClientRequest {
                name: "Broker App".to_string(),
                redirect_uris: vec!["https://example.com/callback".to_string()],
                client_type: Some("public".to_string()),
                delegation_scopes: None,
                broker_capability_enabled: Some(true),
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: None,
                target_org_id: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .expect_err("non-admin broker self-grant rejected");

        assert!(matches!(err, AppError::Forbidden(message) if message.contains("platform admin")));
    }

    #[tokio::test]
    async fn create_broker_capability_allowed_for_non_admin_when_not_required() {
        let Some(db) = connect_test_database("h_dev_apps_broker_create_flag_off").await else {
            return;
        };
        let user_id = insert_platform_user(&db, false).await;
        let state = test_app_state(db);
        let auth = test_auth_user(&user_id);

        let Json(created) = create_my_oauth_client(
            State(state),
            auth,
            tele(),
            Json(CreateDeveloperOAuthClientRequest {
                name: "Broker App".to_string(),
                redirect_uris: vec!["https://example.com/callback".to_string()],
                client_type: Some("public".to_string()),
                delegation_scopes: None,
                broker_capability_enabled: Some(true),
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: None,
                target_org_id: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .expect("default-off self-service broker flag remains allowed");

        assert!(created.broker_capability_enabled);
    }

    #[tokio::test]
    async fn create_broker_capability_allowed_for_admin_when_required() {
        let Some(db) = connect_test_database("h_dev_apps_broker_create_admin").await else {
            return;
        };
        let user_id = insert_platform_user(&db, true).await;
        let mut config = crate::test_utils::test_app_config();
        config.broker_require_admin_capability = true;
        let state = test_app_state_with_config(db, config);
        let auth = test_auth_user(&user_id);

        let Json(created) = create_my_oauth_client(
            State(state),
            auth,
            tele(),
            Json(CreateDeveloperOAuthClientRequest {
                name: "Broker App".to_string(),
                redirect_uris: vec!["https://example.com/callback".to_string()],
                client_type: Some("public".to_string()),
                delegation_scopes: None,
                broker_capability_enabled: Some(true),
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: None,
                target_org_id: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .expect("admin may provision broker capability");

        assert!(created.broker_capability_enabled);
    }

    #[tokio::test]
    async fn create_broker_scope_rejected_for_non_admin_when_required() {
        let Some(db) = connect_test_database("h_dev_apps_broker_scope_create_reject").await else {
            return;
        };
        let user_id = insert_platform_user(&db, false).await;
        let mut config = crate::test_utils::test_app_config();
        config.broker_require_admin_capability = true;
        let state = test_app_state_with_config(db, config);
        let auth = test_auth_user(&user_id);

        let err = create_my_oauth_client(
            State(state),
            auth,
            tele(),
            Json(CreateDeveloperOAuthClientRequest {
                name: "Broker Scope App".to_string(),
                redirect_uris: vec!["https://example.com/callback".to_string()],
                client_type: Some("public".to_string()),
                delegation_scopes: None,
                broker_capability_enabled: None,
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: Some(vec!["openid".to_string(), BROKER_BINDING_SCOPE.to_string()]),
                target_org_id: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .expect_err("non-admin broker scope self-grant rejected");

        assert!(matches!(err, AppError::Forbidden(message) if message.contains("platform admin")));
    }

    #[tokio::test]
    async fn create_broker_scope_allowed_for_non_admin_when_not_required() {
        let Some(db) = connect_test_database("h_dev_apps_broker_scope_create_flag_off").await
        else {
            return;
        };
        let user_id = insert_platform_user(&db, false).await;
        let state = test_app_state(db);
        let auth = test_auth_user(&user_id);

        let Json(created) = create_my_oauth_client(
            State(state),
            auth,
            tele(),
            Json(CreateDeveloperOAuthClientRequest {
                name: "Broker Scope App".to_string(),
                redirect_uris: vec!["https://example.com/callback".to_string()],
                client_type: Some("public".to_string()),
                delegation_scopes: None,
                broker_capability_enabled: None,
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: Some(vec!["openid".to_string(), BROKER_BINDING_SCOPE.to_string()]),
                target_org_id: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .expect("default-off broker scope remains allowed");

        assert!(
            created
                .allowed_scopes
                .split_whitespace()
                .any(|scope| scope == BROKER_BINDING_SCOPE)
        );
    }

    #[tokio::test]
    async fn create_broker_scope_allowed_for_admin_when_required() {
        let Some(db) = connect_test_database("h_dev_apps_broker_scope_create_admin").await else {
            return;
        };
        let user_id = insert_platform_user(&db, true).await;
        let mut config = crate::test_utils::test_app_config();
        config.broker_require_admin_capability = true;
        let state = test_app_state_with_config(db, config);
        let auth = test_auth_user(&user_id);

        let Json(created) = create_my_oauth_client(
            State(state),
            auth,
            tele(),
            Json(CreateDeveloperOAuthClientRequest {
                name: "Broker Scope App".to_string(),
                redirect_uris: vec!["https://example.com/callback".to_string()],
                client_type: Some("public".to_string()),
                delegation_scopes: None,
                broker_capability_enabled: None,
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: Some(vec!["openid".to_string(), BROKER_BINDING_SCOPE.to_string()]),
                target_org_id: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .expect("admin may provision broker scope");

        assert!(
            created
                .allowed_scopes
                .split_whitespace()
                .any(|scope| scope == BROKER_BINDING_SCOPE)
        );
    }

    #[tokio::test]
    async fn update_broker_capability_gate_respects_admin_requirement() {
        let Some(db) = connect_test_database("h_dev_apps_broker_update_gate").await else {
            return;
        };
        let user_id = insert_platform_user(&db, false).await;
        let mut config = crate::test_utils::test_app_config();
        config.broker_require_admin_capability = true;
        let state = test_app_state_with_config(db.clone(), config);
        let auth = test_auth_user(&user_id);

        let Json(created) = create_my_oauth_client(
            State(state.clone()),
            auth.clone(),
            tele(),
            Json(CreateDeveloperOAuthClientRequest {
                name: "Broker Update App".to_string(),
                redirect_uris: vec!["https://example.com/callback".to_string()],
                client_type: Some("public".to_string()),
                delegation_scopes: None,
                broker_capability_enabled: None,
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: None,
                target_org_id: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .expect("create non-broker app");

        let err = update_my_oauth_client(
            State(state.clone()),
            auth,
            Path(created.id.clone()),
            Json(UpdateDeveloperOAuthClientRequest {
                token_issuer: None,
                name: None,
                redirect_uris: None,
                delegation_scopes: None,
                broker_capability_enabled: Some(true),
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .expect_err("non-admin update self-grant rejected");
        assert!(matches!(err, AppError::Forbidden(message) if message.contains("platform admin")));

        let admin_id = insert_platform_user(&db, true).await;
        let admin_auth = test_auth_user(&admin_id);
        let Json(admin_created) = create_my_oauth_client(
            State(state.clone()),
            admin_auth.clone(),
            tele(),
            Json(CreateDeveloperOAuthClientRequest {
                name: "Admin Broker Update App".to_string(),
                redirect_uris: vec!["https://example.com/admin-callback".to_string()],
                client_type: Some("public".to_string()),
                delegation_scopes: None,
                broker_capability_enabled: None,
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: None,
                target_org_id: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .expect("admin creates non-broker app");
        let Json(updated) = update_my_oauth_client(
            State(state),
            admin_auth,
            Path(admin_created.id),
            Json(UpdateDeveloperOAuthClientRequest {
                token_issuer: None,
                name: None,
                redirect_uris: None,
                delegation_scopes: None,
                broker_capability_enabled: Some(true),
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .expect("admin update self-grant allowed");

        assert!(updated.broker_capability_enabled);
    }

    #[tokio::test]
    async fn update_broker_scope_gate_respects_admin_requirement() {
        let Some(db) = connect_test_database("h_dev_apps_broker_scope_update_gate").await else {
            return;
        };
        let user_id = insert_platform_user(&db, false).await;
        let mut config = crate::test_utils::test_app_config();
        config.broker_require_admin_capability = true;
        let state = test_app_state_with_config(db.clone(), config);
        let auth = test_auth_user(&user_id);

        let Json(created) = create_my_oauth_client(
            State(state.clone()),
            auth.clone(),
            tele(),
            Json(CreateDeveloperOAuthClientRequest {
                name: "Broker Scope Update App".to_string(),
                redirect_uris: vec!["https://example.com/callback".to_string()],
                client_type: Some("public".to_string()),
                delegation_scopes: None,
                broker_capability_enabled: None,
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: None,
                target_org_id: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .expect("create non-broker app");

        let err = update_my_oauth_client(
            State(state.clone()),
            auth,
            Path(created.id.clone()),
            Json(UpdateDeveloperOAuthClientRequest {
                token_issuer: None,
                name: None,
                redirect_uris: None,
                delegation_scopes: None,
                broker_capability_enabled: None,
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: Some(vec!["openid".to_string(), BROKER_BINDING_SCOPE.to_string()]),
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .expect_err("non-admin broker scope update rejected");
        assert!(matches!(err, AppError::Forbidden(message) if message.contains("platform admin")));

        let admin_id = insert_platform_user(&db, true).await;
        let admin_auth = test_auth_user(&admin_id);
        let Json(admin_created) = create_my_oauth_client(
            State(state.clone()),
            admin_auth.clone(),
            tele(),
            Json(CreateDeveloperOAuthClientRequest {
                name: "Admin Broker Scope Update App".to_string(),
                redirect_uris: vec!["https://example.com/admin-callback".to_string()],
                client_type: Some("public".to_string()),
                delegation_scopes: None,
                broker_capability_enabled: None,
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: None,
                target_org_id: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .expect("admin creates non-broker app");
        let Json(updated) = update_my_oauth_client(
            State(state),
            admin_auth,
            Path(admin_created.id),
            Json(UpdateDeveloperOAuthClientRequest {
                token_issuer: None,
                name: None,
                redirect_uris: None,
                delegation_scopes: None,
                broker_capability_enabled: None,
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: Some(vec!["openid".to_string(), BROKER_BINDING_SCOPE.to_string()]),
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .expect("admin broker scope update allowed");

        assert!(
            updated
                .allowed_scopes
                .split_whitespace()
                .any(|scope| scope == BROKER_BINDING_SCOPE)
        );
    }

    #[tokio::test]
    async fn update_broker_scope_allowed_for_non_admin_when_not_required() {
        let Some(db) = connect_test_database("h_dev_apps_broker_scope_update_flag_off").await
        else {
            return;
        };
        let user_id = insert_platform_user(&db, false).await;
        let state = test_app_state(db);
        let auth = test_auth_user(&user_id);

        let Json(created) = create_my_oauth_client(
            State(state.clone()),
            auth.clone(),
            tele(),
            Json(CreateDeveloperOAuthClientRequest {
                name: "Broker Scope Update App".to_string(),
                redirect_uris: vec!["https://example.com/callback".to_string()],
                client_type: Some("public".to_string()),
                delegation_scopes: None,
                broker_capability_enabled: None,
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: None,
                target_org_id: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .expect("create non-broker app");

        let Json(updated) = update_my_oauth_client(
            State(state),
            auth,
            Path(created.id),
            Json(UpdateDeveloperOAuthClientRequest {
                token_issuer: None,
                name: None,
                redirect_uris: None,
                delegation_scopes: None,
                broker_capability_enabled: None,
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: Some(vec!["openid".to_string(), BROKER_BINDING_SCOPE.to_string()]),
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .expect("default-off broker scope update remains allowed");

        assert!(
            updated
                .allowed_scopes
                .split_whitespace()
                .any(|scope| scope == BROKER_BINDING_SCOPE)
        );
    }

    #[tokio::test]
    async fn rotate_oauth_client_secret() {
        let Some(db) = connect_test_database("h_dev_apps_rotate").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&user_id, UserType::Person))
            .await
            .unwrap();
        let state = test_app_state(db);
        let auth = test_auth_user(&user_id);

        let Json(created) = create_my_oauth_client(
            State(state.clone()),
            auth.clone(),
            tele(),
            Json(CreateDeveloperOAuthClientRequest {
                name: "Rotate App".to_string(),
                redirect_uris: vec!["https://example.com/cb".to_string()],
                client_type: Some("confidential".to_string()),
                delegation_scopes: None,
                broker_capability_enabled: None,
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: None,
                target_org_id: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .unwrap();

        let original_secret = created.client_secret.unwrap();

        let Json(rotated) =
            rotate_my_oauth_client_secret(State(state), auth, tele(), Path(created.id.clone()))
                .await
                .unwrap();

        assert_eq!(rotated.id, created.id);
        assert_ne!(rotated.client_secret, original_secret);
    }

    #[tokio::test]
    async fn delete_oauth_client() {
        let Some(db) = connect_test_database("h_dev_apps_delete").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&user_id, UserType::Person))
            .await
            .unwrap();
        let state = test_app_state(db);
        let auth = test_auth_user(&user_id);

        let Json(created) = create_my_oauth_client(
            State(state.clone()),
            auth.clone(),
            tele(),
            Json(CreateDeveloperOAuthClientRequest {
                name: "Delete App".to_string(),
                redirect_uris: vec!["https://example.com/cb".to_string()],
                client_type: Some("confidential".to_string()),
                delegation_scopes: None,
                broker_capability_enabled: None,
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: None,
                target_org_id: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await
        .unwrap();

        let Json(resp) =
            delete_my_oauth_client(State(state.clone()), auth.clone(), Path(created.id.clone()))
                .await
                .unwrap();

        assert_eq!(resp["message"], "OAuth client deactivated");

        let Json(fetched) = get_my_oauth_client(State(state), auth, Path(created.id))
            .await
            .unwrap();
        assert!(!fetched.is_active);
    }

    #[tokio::test]
    async fn create_rejects_empty_name() {
        let Some(db) = connect_test_database("h_dev_apps_empty_name").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&user_id, UserType::Person))
            .await
            .unwrap();
        let state = test_app_state(db);
        let auth = test_auth_user(&user_id);

        let err = create_my_oauth_client(
            State(state),
            auth,
            tele(),
            Json(CreateDeveloperOAuthClientRequest {
                name: "   ".to_string(),
                redirect_uris: vec!["https://example.com/cb".to_string()],
                client_type: None,
                delegation_scopes: None,
                broker_capability_enabled: None,
                revocation_webhook_url: None,
                revocation_webhook_secret: None,
                allowed_scopes: None,
                target_org_id: None,
                default_service_catalog_slugs: None,
            }),
        )
        .await;

        assert!(err.is_err());
    }

    // ── Pure function tests (no MongoDB) ──

    #[test]
    fn validate_redirect_uris_accepts_valid_https() {
        let result = validate_redirect_uris(&["https://example.com/callback".to_string()]);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), vec!["https://example.com/callback"]);
    }

    #[test]
    fn validate_redirect_uris_rejects_empty_list() {
        let result = validate_redirect_uris(&[]);
        assert!(matches!(result, Err(AppError::ValidationError(_))));
    }

    #[test]
    fn validate_redirect_uris_rejects_empty_string() {
        let result = validate_redirect_uris(&["".to_string()]);
        assert!(matches!(result, Err(AppError::ValidationError(_))));
    }

    #[test]
    fn validate_redirect_uris_rejects_whitespace_only() {
        let result = validate_redirect_uris(&["   ".to_string()]);
        assert!(matches!(result, Err(AppError::ValidationError(_))));
    }

    #[test]
    fn validate_redirect_uris_rejects_javascript_scheme() {
        let result = validate_redirect_uris(&["javascript:alert(1)".to_string()]);
        assert!(matches!(result, Err(AppError::ValidationError(_))));
    }

    #[test]
    fn validate_redirect_uris_rejects_data_scheme() {
        let result = validate_redirect_uris(&["data:text/html,<h1>hi</h1>".to_string()]);
        assert!(matches!(result, Err(AppError::ValidationError(_))));
    }

    #[test]
    fn validate_redirect_uris_rejects_file_scheme() {
        let result = validate_redirect_uris(&["file:///etc/passwd".to_string()]);
        assert!(matches!(result, Err(AppError::ValidationError(_))));
    }

    #[test]
    fn validate_redirect_uris_rejects_fragment() {
        let result = validate_redirect_uris(&["https://example.com/cb#fragment".to_string()]);
        assert!(matches!(result, Err(AppError::ValidationError(_))));
    }

    #[test]
    fn validate_redirect_uris_rejects_invalid_url() {
        let result = validate_redirect_uris(&["not a url".to_string()]);
        assert!(matches!(result, Err(AppError::ValidationError(_))));
    }

    #[test]
    fn validate_redirect_uris_deduplicates() {
        let result = validate_redirect_uris(&[
            "https://example.com/cb".to_string(),
            "https://example.com/cb".to_string(),
        ]);
        assert!(result.is_ok());
        assert_eq!(result.unwrap().len(), 1);
    }

    #[test]
    fn validate_redirect_uris_trims_whitespace() {
        let result = validate_redirect_uris(&["  https://example.com/cb  ".to_string()]);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), vec!["https://example.com/cb"]);
    }

    #[test]
    fn validate_redirect_uris_allows_localhost() {
        let result = validate_redirect_uris(&["http://localhost:3000/callback".to_string()]);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_redirect_uris_allows_custom_scheme() {
        let result = validate_redirect_uris(&["myapp://callback".to_string()]);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_redirect_uris_multiple_valid() {
        let result = validate_redirect_uris(&[
            "https://example.com/cb".to_string(),
            "https://other.com/cb".to_string(),
            "http://localhost:3000/cb".to_string(),
        ]);
        assert!(result.is_ok());
        assert_eq!(result.unwrap().len(), 3);
    }

    #[test]
    fn normalize_optional_nonempty_returns_none_for_none() {
        assert!(normalize_optional_nonempty(None).is_none());
    }

    #[test]
    fn normalize_optional_nonempty_returns_none_for_empty() {
        assert!(normalize_optional_nonempty(Some("")).is_none());
    }

    #[test]
    fn normalize_optional_nonempty_returns_none_for_whitespace() {
        assert!(normalize_optional_nonempty(Some("   ")).is_none());
    }

    #[test]
    fn normalize_optional_nonempty_trims_and_returns() {
        assert_eq!(
            normalize_optional_nonempty(Some("  hello  ")),
            Some("hello")
        );
    }

    #[test]
    fn normalize_optional_nonempty_preserves_value() {
        assert_eq!(normalize_optional_nonempty(Some("value")), Some("value"));
    }

    #[test]
    fn to_response_maps_oauth_client_fields() {
        use chrono::Utc;
        let client = OauthClient {
            token_issuer: None,
            secret_context_versions: Default::default(),
            id: "client_1".to_string(),
            client_name: "My App".to_string(),
            client_type: "confidential".to_string(),
            client_secret_hash: "hash".to_string(),
            redirect_uris: vec!["https://ex.com/cb".to_string()],
            allowed_scopes: "openid profile".to_string(),
            scope_provenance: Default::default(),
            grant_types: "authorization_code".to_string(),
            delegation_scopes: "proxy:*".to_string(),
            default_service_catalog_slugs: Vec::new(),
            broker_capability_enabled: true,
            first_party_management: false,
            organization_directory_enabled: false,
            client_key_renewal_enabled: false,
            caller_service_id: None,
            binding_idle_days: crate::models::oauth_client::DEFAULT_BINDING_IDLE_DAYS,
            identity_event_url: None,
            identity_event_secret_encrypted: None,
            identity_event_generation: None,
            org_ids: Vec::new(),
            revocation_webhook_url: Some("https://ex.com/revoke".to_string()),
            revocation_webhook_secret_encrypted: None,
            connection_webhook_url: None,
            connection_webhook_secret_encrypted: None,
            connection_webhook_key_id: None,
            connection_webhook_enabled: false,
            is_active: true,
            created_by: Some("user_1".to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let resp = to_response(
            &crate::test_utils::test_app_config(),
            client,
            Some("secret_value".to_string()),
        );
        assert_eq!(resp.id, "client_1");
        assert_eq!(resp.client_name, "My App");
        assert_eq!(resp.client_type, "confidential");
        assert!(resp.broker_capability_enabled);
        assert_eq!(resp.client_secret, Some("secret_value".to_string()));
        assert!(resp.created_at.contains('T'));
    }

    #[test]
    fn to_response_omits_secret_when_none() {
        use chrono::Utc;
        let client = OauthClient {
            token_issuer: None,
            secret_context_versions: Default::default(),
            id: "client_2".to_string(),
            client_name: "Read App".to_string(),
            client_type: "public".to_string(),
            client_secret_hash: String::new(),
            redirect_uris: vec![],
            allowed_scopes: "openid".to_string(),
            scope_provenance: Default::default(),
            grant_types: "authorization_code".to_string(),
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
            connection_webhook_enabled: false,
            is_active: false,
            created_by: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let resp = to_response(&crate::test_utils::test_app_config(), client, None);
        assert!(resp.client_secret.is_none());
        assert!(!resp.is_active);
    }

    #[test]
    fn developer_oauth_client_response_serialization() {
        let resp = DeveloperOAuthClientResponse {
            token_issuer: None,
            available_issuers: vec![],
            recommended_issuer: String::new(),
            id: "c1".to_string(),
            client_name: "App".to_string(),
            client_type: "public".to_string(),
            redirect_uris: vec!["https://x.com/cb".to_string()],
            allowed_scopes: "openid".to_string(),
            delegation_scopes: String::new(),
            default_service_catalog_slugs: Vec::new(),
            broker_capability_enabled: false,
            revocation_webhook_url: None,
            connection_webhook_url: None,
            connection_webhook_enabled: false,
            is_active: true,
            client_secret: None,
            created_at: "2025-01-01T00:00:00Z".to_string(),
            updated_at: "2025-01-01T00:00:00Z".to_string(),
        };
        let json = serde_json::to_value(&resp).unwrap();
        assert_eq!(json["id"], "c1");
        assert!(json.get("client_secret").is_none());
    }

    #[test]
    fn developer_oauth_client_response_includes_secret_when_present() {
        let resp = DeveloperOAuthClientResponse {
            token_issuer: None,
            available_issuers: vec![],
            recommended_issuer: String::new(),
            id: "c2".to_string(),
            client_name: "App".to_string(),
            client_type: "confidential".to_string(),
            redirect_uris: vec![],
            allowed_scopes: "openid".to_string(),
            delegation_scopes: String::new(),
            default_service_catalog_slugs: Vec::new(),
            broker_capability_enabled: false,
            revocation_webhook_url: None,
            connection_webhook_url: None,
            connection_webhook_enabled: false,
            is_active: true,
            client_secret: Some("secret_abc".to_string()),
            created_at: "2025-01-01T00:00:00Z".to_string(),
            updated_at: "2025-01-01T00:00:00Z".to_string(),
        };
        let json = serde_json::to_value(&resp).unwrap();
        assert_eq!(json["client_secret"], "secret_abc");
    }

    #[test]
    fn developer_app_authorization_projection_excludes_names_urls_and_secret() {
        let detail = DeveloperOAuthClientResponse {
            token_issuer: None,
            available_issuers: vec![],
            recommended_issuer: String::new(),
            id: "client-1".to_string(),
            client_name: "Bearer nyxid_ag_abcdefghijklmnop".to_string(),
            client_type: "confidential".to_string(),
            redirect_uris: vec!["https://example.invalid/Bearer-secret".to_string()],
            allowed_scopes: "openid Bearer secret".to_string(),
            delegation_scopes: "account:read".to_string(),
            broker_capability_enabled: true,
            revocation_webhook_url: Some("https://example.invalid/hook".to_string()),
            connection_webhook_url: None,
            connection_webhook_enabled: false,
            is_active: true,
            default_service_catalog_slugs: vec!["openai".to_string()],
            client_secret: Some("secret_value".to_string()),
            created_at: "2024-01-01T00:00:00Z".to_string(),
            updated_at: "2024-01-02T00:00:00Z".to_string(),
        };
        let value = serde_json::to_value(
            DeveloperOAuthClientAuthorizationEvidenceResponse::from_client_response(&detail),
        )
        .unwrap();
        assert!(value.get("client_name").is_none());
        assert!(value.get("redirect_uris").is_none());
        assert!(value.get("client_secret").is_none());
        assert!(value.to_string().find("secret").is_none());
    }

    #[tokio::test]
    async fn get_nonexistent_client_returns_not_found() {
        let Some(db) = connect_test_database("h_dev_apps_not_found").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&user_id, UserType::Person))
            .await
            .unwrap();
        let state = test_app_state(db);
        let auth = test_auth_user(&user_id);

        let err =
            get_my_oauth_client(State(state), auth, Path(uuid::Uuid::new_v4().to_string())).await;

        assert!(err.is_err());
    }
}
