use std::collections::HashMap;

use axum::{
    Form, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, header},
    response::IntoResponse,
};
use mongodb::bson::doc;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::models::oauth_flow_kind::OAuthFlowKind;
use crate::models::oauth_state::OAuthState;
use crate::models::user_provider_token::{
    COLLECTION_NAME as USER_PROVIDER_TOKENS, UserProviderToken,
};
use crate::mw::auth::{AuthUser, OptionalAuthUser};
use crate::services::url_validation::validate_base_url;
use crate::services::{
    admin_user_service, audit_service, connector_launch_service, credential_push_service,
    org_service, provider_service, unified_key_service, user_api_key_service, user_service_service,
    user_token_service,
};
use crate::telemetry::{TelemetryContext, TelemetryEvent};

// TODO(SEC-9): Apply stricter per-endpoint rate limiting to OAuth callback and
// initiate endpoints (e.g. 10 requests/minute per user) instead of relying
// solely on the global rate limiter.

// --- Request / Response types ---

#[derive(Deserialize)]
pub struct ConnectApiKeyRequest {
    pub api_key: String,
    pub label: Option<String>,
    /// Per-user gateway URL for self-hosted providers (e.g., OpenClaw).
    pub gateway_url: Option<String>,
}

impl std::fmt::Debug for ConnectApiKeyRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectApiKeyRequest")
            .field("api_key", &"[REDACTED]")
            .field("label", &self.label)
            .field("gateway_url", &self.gateway_url)
            .finish()
    }
}

#[derive(Debug, Serialize)]
pub struct UserTokenResponse {
    pub provider_id: String,
    pub provider_name: String,
    pub provider_slug: String,
    pub provider_type: String,
    pub status: String,
    pub label: Option<String>,
    pub gateway_url: Option<String>,
    pub expires_at: Option<String>,
    pub last_used_at: Option<String>,
    pub connected_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<HashMap<String, String>>,
}

#[derive(Debug, Serialize)]
pub struct UserTokenListResponse {
    pub tokens: Vec<UserTokenResponse>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OAuthInitiateResponse {
    pub authorization_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub attempt_nonce: Option<String>,
}

#[derive(Debug, Deserialize, Default, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct OAuthInitiateQuery {
    pub flow: Option<String>,
    /// Only the personal connection's Allow images button sets this flag.
    pub allow_images: Option<bool>,
    pub app_return_uri: Option<String>,
    pub redirect_path: Option<String>,
    /// Optional comma- or space-separated list of additional OAuth scopes
    /// to append to the provider's `default_scopes` when building the
    /// authorization URL. The upstream provider decides whether to grant them.
    pub scope: Option<String>,
    /// Optional comma- or space-separated *complete* scope set (NyxID#917).
    /// When present (even empty), it REPLACES the provider's `default_scopes`
    /// rather than appending — the scope-picker UI sends the full set the user
    /// selected, including pre-checked defaults they kept and minus any they
    /// removed. Mutually exclusive with `scope` in practice; if both are sent,
    /// `scope_override` wins. Absent for every legacy additive caller, so
    /// their behavior is unchanged.
    pub scope_override: Option<String>,
    /// When set, initiate the OAuth flow on behalf of an org. The resulting
    /// `UserProviderToken` is stored under the org's user_id so that every
    /// member of the org can proxy through the resulting credential. The
    /// caller must be an admin of the org.
    pub target_org_id: Option<String>,
    /// Multi-connection: the placeholder this OAuth flow is authorizing,
    /// identified by the `POST /keys` response `id` (a `UserService` id).
    /// When set, the handler resolves it to the linked `UserApiKey`'s
    /// `connection_id` and threads that into the `OAuthState` so the
    /// callback writes the token directly onto that key (instead of the
    /// legacy `user_provider_tokens` path). Set by the wizard for every
    /// multi-connection add; absent for legacy provider-connect flows.
    pub key_id: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct DeviceCodeInitiateQuery {
    /// Optional comma- or space-separated list of additional OAuth scopes
    /// to append to the provider's `default_scopes` when requesting the
    /// device code.
    pub scope: Option<String>,
    /// Complete scope set that REPLACES `default_scopes` (NyxID#917). See
    /// [`OAuthInitiateQuery::scope_override`]. Ignored by `openai`-format
    /// device-code providers, which reject any `scope` (the guard in
    /// `ensure_additional_scopes_supported` rejects a non-empty override).
    pub scope_override: Option<String>,
    /// When set, initiate the device-code flow on behalf of an org. The
    /// resulting token is stored under the org's user_id. The caller must
    /// be an admin of the org. See [`OAuthInitiateQuery::target_org_id`].
    pub target_org_id: Option<String>,
    /// Multi-connection: the placeholder this device-code flow is
    /// authorizing (a `UserService` id). See [`OAuthInitiateQuery::key_id`].
    pub key_id: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct ProviderTokenTargetQuery {
    /// When set, operate on an org-owned provider token. The caller must be an
    /// admin of the org.
    pub target_org_id: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct DisconnectProviderQuery {
    pub target_org_id: Option<String>,
    #[serde(default)]
    pub cascade_grant: Option<bool>,
    #[serde(default)]
    pub grant_scope: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ConnectResponse {
    pub status: String,
    pub message: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DisconnectProviderResponse {
    pub status: String,
    pub message: String,
    pub upstream_revocation_scheduled: bool,
}

#[derive(Debug, Deserialize)]
pub struct GenericOAuthCallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
    pub error_description: Option<String>,
}

#[derive(Serialize)]
pub struct DeviceCodeInitiateResponse {
    pub user_code: String,
    pub verification_uri: String,
    pub state: String,
    pub expires_in: i64,
    pub interval: i32,
}

#[derive(Deserialize)]
pub struct DeviceCodePollRequest {
    pub state: String,
}

crate::errors::redacted_debug!(DeviceCodeInitiateResponse, DeviceCodePollRequest,);

#[derive(Debug, Serialize)]
pub struct DeviceCodePollResponse {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval: Option<i32>,
}

// --- Handlers ---

/// GET /api/v1/providers/my-tokens
pub async fn list_my_tokens(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Query(query): Query<ProviderTokenTargetQuery>,
) -> AppResult<Json<UserTokenListResponse>> {
    let user_id_str = auth_user.user_id.to_string();
    let target_org_user_id =
        resolve_oauth_target_org(&state, &user_id_str, query.target_org_id.as_deref(), true)
            .await?;
    let effective_user_id = target_org_user_id.as_deref().unwrap_or(&user_id_str);

    let summaries = user_token_service::list_user_tokens(&state.db, effective_user_id).await?;

    let tokens: Vec<UserTokenResponse> = summaries
        .into_iter()
        .map(|s| UserTokenResponse {
            provider_id: s.provider_config_id,
            provider_name: s.provider_name,
            provider_slug: s.provider_slug,
            provider_type: s.provider_type,
            status: s.status,
            label: s.label,
            gateway_url: s.gateway_url,
            expires_at: s.expires_at,
            last_used_at: s.last_used_at,
            connected_at: s.connected_at,
            metadata: s.metadata,
        })
        .collect();

    Ok(Json(UserTokenListResponse { tokens }))
}

/// POST /api/v1/providers/{provider_id}/connect/api-key
pub async fn connect_api_key(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(provider_id): Path<String>,
    Json(body): Json<ConnectApiKeyRequest>,
) -> AppResult<Json<ConnectResponse>> {
    let user_id_str = auth_user.user_id.to_string();

    if body.api_key.is_empty() {
        return Err(AppError::ValidationError(
            "API key must not be empty".to_string(),
        ));
    }

    if body.api_key.len() > 4096 {
        return Err(AppError::ValidationError(
            "API key exceeds maximum length".to_string(),
        ));
    }

    // Validate gateway_url if provided: must be a valid URL, SSRF-safe
    if let Some(ref url) = body.gateway_url {
        if url.is_empty() {
            return Err(AppError::ValidationError(
                "gateway_url must not be empty when provided".to_string(),
            ));
        }
        if url.len() > 2048 {
            return Err(AppError::ValidationError(
                "gateway_url exceeds maximum length".to_string(),
            ));
        }
        validate_base_url(url)?;
    }

    // If provider requires a gateway URL, enforce it
    let provider = provider_service::get_provider(&state.db, &provider_id).await?;
    if provider.requires_gateway_url && body.gateway_url.is_none() {
        return Err(AppError::ValidationError(
            "This provider requires a gateway URL (your self-hosted instance URL)".to_string(),
        ));
    }

    user_token_service::store_api_key(
        &state.db,
        &state.encryption_keys,
        &user_id_str,
        &provider_id,
        &body.api_key,
        body.label.as_deref(),
        body.gateway_url.as_deref(),
    )
    .await?;
    sync_provider_credentials_to_unified_keys(&state, &user_id_str, &provider_id, true, false)
        .await?;

    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "provider_token_connected",
        Some(serde_json::json!({
            "provider_id": &provider_id,
            "token_type": "api_key",
        })),
    );

    Ok(Json(ConnectResponse {
        status: "connected".to_string(),
        message: "API key stored successfully".to_string(),
    }))
}

/// Verify that the caller is an admin of the given org and return the org's
/// user_id so OAuth state plumbing can store the token on its behalf.
///
/// Returns `Ok(None)` when `target_org_id` is not set. Errors out with
/// `OrgRoleInsufficient` if the caller is not an admin of the target org.
async fn resolve_oauth_target_org(
    state: &AppState,
    actor: &str,
    target_org_id: Option<&str>,
    provider_wide: bool,
) -> AppResult<Option<String>> {
    let Some(target) = target_org_id else {
        return Ok(None);
    };
    let access = org_service::resolve_owner_access(&state.db, actor, target).await?;
    if !access.can_write() || (provider_wide && access.service_scope().is_some()) {
        return Err(AppError::OrgRoleInsufficient(
            "you must be an unscoped admin for provider-wide changes in the target org to manage provider tokens on its behalf"
                .to_string(),
        ));
    }
    Ok(Some(target.to_string()))
}

/// Multi-connection: resolve the `UserApiKey` for the placeholder the
/// wizard is authorizing, so the OAuth / device-code callback can scope
/// its token write to that one key (`write_oauth_tokens_to_key`) instead
/// of the legacy `user_provider_tokens` path. The caller derives the
/// `connection_id` from the returned key separately (it may be `None`).
///
/// The wizard's `key_id` query param carries the `POST /keys` response
/// `id`, which is the **`UserService`** id (the `UserApiKey` id is the
/// separate `api_key_id` field on that response). So this resolves
/// `key_id` as a `UserService` id first — looking up the service, then
/// its linked `UserApiKey`. As a defensive fallback — and to honor the
/// original param contract — if no `UserService` matches it also tries
/// `key_id` as a `UserApiKey` id directly, so any caller passing a
/// `UserApiKey` id still works.
///
/// `owner_id` must be the effective owner of the placeholder — the org
/// user_id for org-scoped adds, otherwise the caller. Both lookups are
/// owner-scoped. Returns `None` (legacy path) only when `key_id` is
/// absent or nothing resolves under `owner_id`; a resolved key is
/// returned even if it has no `connection_id`. A `None` result is always
/// safe: the callback simply takes the legacy write path.
async fn resolve_api_key_for_auth_flow(
    state: &AppState,
    actor: &str,
    owner_id: &str,
    key_id: Option<&str>,
) -> AppResult<Option<crate::models::user_api_key::UserApiKey>> {
    let access = org_service::resolve_owner_access(&state.db, actor, owner_id).await?;
    let Some(key_id) = key_id else {
        // The legacy provider-wide write cannot be confined to a concrete service.
        if !access.can_write() || access.service_scope().is_some() {
            return Err(AppError::NotFound("Provider connection not found".into()));
        }
        return Ok(None);
    };
    let api_key_id = match user_service_service::get_user_service(&state.db, owner_id, key_id).await
    {
        Ok(service) => {
            if !access.can_write() || !access.allows_resource(&service.id) {
                return Err(AppError::NotFound("Provider connection not found".into()));
            }
            service
                .api_key_id
                .ok_or_else(|| AppError::NotFound("Provider connection not found".into()))?
        }
        Err(AppError::NotFound(_)) => key_id.to_string(),
        Err(error) => return Err(error),
    };
    let key =
        super::user_api_keys_external::resolve_api_key_write_target(state, actor, &api_key_id)
            .await?;
    if key.user_id != owner_id {
        return Err(AppError::NotFound("Provider connection not found".into()));
    }
    Ok(Some(key))
}

#[utoipa::path(
    get,
    path = "/api/v1/providers/{provider_id}/connect/oauth",
    params(
        ("provider_id" = String, Path, description = "Provider configuration ID"),
        OAuthInitiateQuery
    ),
    responses(
        (status = 200, description = "Provider authorization URL", body = OAuthInitiateResponse),
        (status = 400, description = "Invalid provider or OAuth parameters", body = crate::errors::ErrorResponse),
        (status = 401, description = "Unauthorized", body = crate::errors::ErrorResponse),
        (status = 403, description = "Provider connection is outside the caller's authority", body = crate::errors::ErrorResponse),
        (status = 404, description = "Provider not found", body = crate::errors::ErrorResponse),
        (status = 429, description = "Rate limited", body = crate::errors::ErrorResponse),
        (status = 500, description = "Internal error", body = crate::errors::ErrorResponse)
    ),
    tag = "Provider Connections"
)]
/// GET /api/v1/providers/{provider_id}/connect/oauth
pub async fn initiate_oauth_connect(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(provider_id): Path<String>,
    Query(query): Query<OAuthInitiateQuery>,
) -> AppResult<(HeaderMap, Json<OAuthInitiateResponse>)> {
    let user_id_str = auth_user.user_id.to_string();
    if let Some(ref redirect_path) = query.redirect_path {
        validate_redirect_path(redirect_path)?;
    }
    let additional_scopes = user_token_service::parse_additional_scopes(query.scope.as_deref())?;
    // Scope-picker override (NyxID#917): when the query param is present
    // (even empty), it is the COMPLETE validated scope set and replaces the
    // additive default-merge in the service. `None` keeps legacy behavior.
    let scope_override = match query.scope_override.as_deref() {
        Some(raw) => Some(user_token_service::parse_additional_scopes(Some(raw))?),
        None => None,
    };
    let flow_kind = match query.flow.as_deref() {
        Some(token) => Some(
            OAuthFlowKind::parse(token)
                .ok_or_else(|| AppError::ValidationError("unknown flow kind".to_string()))?,
        ),
        None => None,
    };

    validate_mobile_oauth_return(&query, &state.config.mobile_app_return_schemes)?;

    // Optional org-targeted flow. When set, the admin is initiating OAuth
    // on behalf of the org -- the resulting token lives under the org's
    // user_id and is visible to every org member via the proxy fallback.
    let target_org_user_id =
        resolve_oauth_target_org(&state, &user_id_str, query.target_org_id.as_deref(), false)
            .await?;

    // Multi-connection: if the wizard passed the placeholder `key_id`,
    // thread its `connection_id` so the callback writes the token onto
    // that key. `None` (legacy provider-connect flows) keeps the
    // `user_provider_tokens` write path.
    let effective_owner = target_org_user_id.as_deref().unwrap_or(&user_id_str);
    let flow_key = resolve_api_key_for_auth_flow(
        &state,
        &user_id_str,
        effective_owner,
        query.key_id.as_deref(),
    )
    .await?;
    let connection_id = flow_key.as_ref().and_then(|key| key.connection_id.clone());

    let image_request = if query.allow_images == Some(true) {
        super::login_client_context::require_first_party_human(&auth_user)?;
        let (Some(service_id), Some(key)) = (query.key_id.as_deref(), flow_key.as_ref()) else {
            return Err(AppError::BadRequest(
                "Select an existing connection to allow images.".into(),
            ));
        };
        if flow_kind != Some(OAuthFlowKind::ChatConnect)
            || target_org_user_id.is_some()
            || scope_override.is_none()
            || query.scope.is_some()
        {
            return Err(AppError::BadRequest(
                "Invalid image consent request.".into(),
            ));
        }
        let (allowed, retry_after) = crate::mw::rate_limit::PerKeyRateLimiter::with_db(
            state.db.clone(),
            "image_consent",
            10,
            3600,
        )
        .check_shared_with_retry(&user_id_str)
        .await?;
        if !allowed {
            return Err(AppError::RateLimitedWithRetry { retry_after });
        }
        Some((service_id, key))
    } else {
        None
    };
    let initiate_result = user_token_service::initiate_oauth_connect_with_audit(
        &state.db,
        &state.encryption_keys,
        &state.config.base_url,
        &user_id_str,
        &provider_id,
        target_org_user_id.as_deref(),
        query.redirect_path.as_deref(),
        &additional_scopes,
        scope_override.as_deref(),
        connection_id.as_deref(),
        None,
        flow_kind,
        query.app_return_uri.as_deref(),
        None,
        image_request,
    )
    .await?;

    if flow_kind != Some(OAuthFlowKind::ChatConnect)
        && let Some(key) = flow_key.as_ref()
        && matches!(
            key.status.as_str(),
            "failed" | "refresh_failed" | "expired" | "pending_auth"
        )
    {
        user_api_key_service::mark_provider_connection_pending(
            &state.db,
            effective_owner,
            &key.id,
            "oauth2",
        )
        .await?;
    }

    let audit_metadata = if let Some(kind) = flow_kind {
        serde_json::json!({
            "provider_id": &provider_id,
            "additional_scope_count": additional_scopes.len(),
            "flow": kind.as_wire(),
        })
    } else {
        serde_json::json!({
            "provider_id": &provider_id,
            "additional_scope_count": additional_scopes.len(),
        })
    };
    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "provider_oauth_initiated",
        Some(audit_metadata),
    );

    let headers = connector_launch_headers(
        &state,
        &auth_user,
        &initiate_result.state_id,
        &initiate_result.launch_proof,
    )?;
    Ok((
        headers,
        Json(OAuthInitiateResponse {
            authorization_url: initiate_result.authorization_url,
            attempt_nonce: initiate_result.attempt_nonce,
        }),
    ))
}

pub(crate) fn connector_launch_headers(
    state: &AppState,
    user: &AuthUser,
    state_id: &str,
    launch_proof: &str,
) -> AppResult<HeaderMap> {
    let mut headers = HeaderMap::new();
    if super::login_client_context::require_first_party_human(user).is_ok() {
        let secure = state.config.use_secure_cookies();
        let cookie = super::auth::build_cookie_with_same_site(
            &connector_launch_service::cookie_name(state_id),
            launch_proof,
            600,
            connector_launch_service::CALLBACK_PATH,
            secure,
            state.config.cookie_domain(),
            if secure && !state.config.browser_sso.isolated_cookies {
                "None"
            } else {
                "Lax"
            },
        );
        headers.insert(
            header::SET_COOKIE,
            cookie
                .parse()
                .map_err(|_| AppError::Internal("Could not set connector launch cookie".into()))?,
        );
    }
    headers.insert(
        header::CACHE_CONTROL,
        http::HeaderValue::from_static("no-store"),
    );
    Ok(headers)
}

/// GET /api/v1/providers/{provider_id}/callback (legacy per-provider route)
pub async fn oauth_callback(
    State(state): State<AppState>,
    opt_auth_user: OptionalAuthUser,
    Path(provider_id): Path<String>,
    Query(query): Query<GenericOAuthCallbackQuery>,
    headers: HeaderMap,
) -> AppResult<axum::response::Response> {
    let state_id = query.state.as_deref().unwrap_or_default();
    let name = connector_launch_service::cookie_name(state_id);
    let error = match user_token_service::peek_oauth_state(&state.db, state_id).await {
        Ok(saved) if saved.provider_config_id == provider_id => {
            return Ok(generic_oauth_callback_with_headers(
                state,
                opt_auth_user.0,
                query,
                &headers,
            )
            .await);
        }
        Ok(_) => AppError::NotFound("OAuth callback not found".into()),
        Err(error) => error,
    };
    Ok(clear_connector_cookie(
        &state,
        Some(&name),
        error.into_response(),
    ))
}

/// GET /api/v1/providers/callback?code=...&state=...
///
/// Generic OAuth callback that resolves the provider from the state parameter.
/// Namespaced web callbacks require both launch proof and sign-in for direct exchange.
pub async fn generic_oauth_callback(
    State(state): State<AppState>,
    opt_auth_user: OptionalAuthUser,
    headers: HeaderMap,
    Query(query): Query<GenericOAuthCallbackQuery>,
) -> axum::response::Response {
    generic_oauth_callback_with_headers(state, opt_auth_user.0, query, &headers).await
}

async fn generic_oauth_callback_with_headers(
    state: AppState,
    auth_user: Option<AuthUser>,
    query: GenericOAuthCallbackQuery,
    headers: &HeaderMap,
) -> axum::response::Response {
    connector_callback_response(state, auth_user, query, headers, false).await
}

async fn connector_callback_response(
    state: AppState,
    auth_user: Option<AuthUser>,
    query: GenericOAuthCallbackQuery,
    headers: &HeaderMap,
    form_post: bool,
) -> axum::response::Response {
    let cookie_name = query
        .state
        .as_deref()
        .map(connector_launch_service::cookie_name);
    let has_cookie = cookie_name.as_ref().is_some_and(|name| {
        let name = if state.config.browser_sso.isolated_cookies {
            format!("__Host-{name}")
        } else {
            name.clone()
        };
        headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(';'))
            .filter_map(|pair| pair.trim().split_once('='))
            .any(|(key, _)| key == name)
    });
    // A cross-site form POST can omit Lax cookies. Stage its result and
    // recover browser proof on a top-level GET at the browser origin.
    if form_post
        && let Some(id) = query.state.as_deref()
        && let Ok(oauth) = user_token_service::peek_oauth_state(&state.db, id).await
        && ensure_callback_user_matches_state(auth_user.as_ref(), &oauth.user_id).is_ok()
        && (connector_browser_proof(&state, &oauth, headers).is_none()
            || (query.error.is_none() && needs_web_sign_in(&state, &oauth, auth_user.as_ref())))
    {
        let staged = if let Some(error) = query.error.as_deref() {
            connector_launch_service::stage_provider_error(
                &state.db,
                &state.encryption_keys,
                &oauth,
                normalized_oauth_error_code(error),
            )
            .await
        } else if let Some(code) = query.code.as_deref().filter(|code| !code.is_empty()) {
            connector_launch_service::stage(&state.db, &state.encryption_keys, &oauth, code).await
        } else {
            return clear_connector_cookie(
                &state,
                cookie_name.as_deref().filter(|_| has_cookie),
                connector_error_return(
                    &state,
                    &oauth,
                    "provider_error",
                    "Missing authorization code",
                )
                .into_response(),
            );
        };
        // SameSite=None can send launch proof without the Lax session.
        // Preserve that proof until the top-level resume GET.
        let keep_proof =
            staged.is_ok() && connector_browser_proof(&state, &oauth, headers).is_some();
        let response = match staged {
            Ok(id) => axum::response::Redirect::to(&format!(
                "{}/api/v1/providers/callback/continuation/{id}/resume",
                state.config.frontend_url.trim_end_matches('/')
            ))
            .into_response(),
            Err(_) => connector_error_return(
                &state,
                &oauth,
                "state_invalid",
                "Invalid or expired OAuth state",
            )
            .into_response(),
        };
        return clear_connector_cookie(
            &state,
            cookie_name.as_deref().filter(|_| has_cookie && !keep_proof),
            response,
        );
    }
    let redirect = generic_oauth_callback_redirect(state.clone(), auth_user, query, headers).await;
    clear_connector_cookie(
        &state,
        cookie_name.as_deref().filter(|_| has_cookie),
        redirect.into_response(),
    )
}

fn clear_connector_cookie(
    state: &AppState,
    name: Option<&str>,
    mut response: axum::response::Response,
) -> axum::response::Response {
    if let Some(name) = name {
        super::auth::append_set_cookie(
            response.headers_mut(),
            super::auth::clear_cookie(
                name,
                connector_launch_service::CALLBACK_PATH,
                state.config.use_secure_cookies(),
                state.config.cookie_domain(),
            ),
        )
        .expect("fixed connector cookie");
    }
    response
}

async fn generic_oauth_callback_redirect(
    state: AppState,
    auth_user: Option<AuthUser>,
    query: GenericOAuthCallbackQuery,
    headers: &HeaderMap,
) -> axum::response::Redirect {
    let frontend_url = state.config.frontend_url.trim_end_matches('/');

    // Handle OAuth provider errors
    if let Some(ref error) = query.error {
        let msg = safe_provider_error_message(error, query.error_description.as_deref());

        let mut failed_placeholders = 0_u64;
        let mut connect_link_error_recorded = false;
        let mut state_lookup_error: Option<String> = None;
        let mut app_return_uri: Option<String> = None;
        let mut redirect_path: Option<String> = None;
        let mut completion_flow: Option<OAuthFlowKind> = None;
        let mut completion_nonce: Option<String> = None;
        if let Some(state_param) = query.state.as_deref().filter(|s| !s.is_empty()) {
            match user_token_service::peek_oauth_state(&state.db, state_param).await {
                Ok(oauth_state) => {
                    app_return_uri = oauth_state.app_return_uri.clone();
                    redirect_path = oauth_state.redirect_path.clone();
                    completion_flow = completion_page_flow(&oauth_state);
                    completion_nonce = oauth_state.attempt_nonce.clone();
                    if ensure_callback_user_matches_state(auth_user.as_ref(), &oauth_state.user_id)
                        .is_err()
                    {
                        let claimed = claim_callback_launch(&state, &oauth_state, headers).await;
                        return session_mismatch_redirect(
                            &state,
                            auth_user.as_ref(),
                            &oauth_state,
                            claimed,
                        )
                        .await;
                    }
                    if !claim_callback_launch(&state, &oauth_state, headers).await {
                        let code = if normalized_oauth_error_code(error) == "access_denied" {
                            "access_denied"
                        } else {
                            "provider_error"
                        };
                        return connector_error_return(&state, &oauth_state, code, &msg);
                    }
                    let owner_id = oauth_state
                        .target_user_id
                        .as_deref()
                        .unwrap_or(&oauth_state.user_id);
                    if let Some(connect_link_id) = oauth_state.connect_link_id.as_deref() {
                        let stable_error =
                            format!("provider_{}", normalized_oauth_error_code(error));
                        match crate::services::connect_link_service::record_provider_error(
                            &state.db,
                            connect_link_id,
                            owner_id,
                            &stable_error,
                        )
                        .await
                        {
                            Ok(recorded) => connect_link_error_recorded = recorded,
                            Err(record_error) => tracing::warn!(
                                connect_link_id,
                                %record_error,
                                "failed to record connect-link provider decline"
                            ),
                        }
                    }
                    match fail_callback_placeholders(&state.db, &oauth_state, owner_id, &msg).await
                    {
                        Ok(count) => failed_placeholders = count,
                        Err(e) => state_lookup_error = Some(e.to_string()),
                    }
                }
                Err(e) => {
                    state_lookup_error = Some(e.to_string());
                    if let Some(nonce) =
                        user_token_service::chat_attempt_nonce_from_state(state_param)
                    {
                        completion_flow = Some(OAuthFlowKind::ChatConnect);
                        completion_nonce = Some(nonce.to_string());
                    }
                }
            }
        }

        audit_service::log_async(
            state.db.clone(),
            auth_user.as_ref().map(|u| u.user_id.to_string()),
            "provider_oauth_callback_failed".to_string(),
            Some(serde_json::json!({
                // Provider-controlled strings are normalized, never stored
                // raw (B6): the code collapses to a known RFC 6749 value and
                // the description is recorded as presence only.
                "error": normalized_oauth_error_code(error),
                "error_description_present": query.error_description.is_some(),
                "failed_placeholders": failed_placeholders,
                "connect_link_error_recorded": connect_link_error_recorded,
                "state_lookup_error": state_lookup_error,
            })),
            auth_user.as_ref().and_then(|u| u.ip_address.clone()),
            auth_user.as_ref().and_then(|u| u.user_agent.clone()),
            auth_user.as_ref().and_then(|u| u.api_key_id.clone()),
            auth_user.as_ref().and_then(|u| u.api_key_name.clone()),
        );
        if let Some(uri) = app_return_uri.as_deref() {
            let code = if normalized_oauth_error_code(error) == "access_denied" {
                "access_denied"
            } else {
                "provider_error"
            };
            if let Some(redirect) = app_return_redirect(&state.config, uri, Some(code)) {
                return redirect;
            }
        }
        if let Some(flow) = completion_flow {
            let code = if normalized_oauth_error_code(error) == "access_denied" {
                "access_denied"
            } else {
                "provider_error"
            };
            return redirect_to_oauth_completion(
                frontend_url,
                "error",
                flow.as_wire(),
                Some(code),
                completion_nonce.as_deref(),
            );
        }
        return if let Some(path) = redirect_path {
            redirect_to_path(frontend_url, &path, "error", Some(&msg))
        } else {
            redirect_callback(frontend_url, "error", Some(&msg))
        };
    }

    let code = match query.code.as_deref() {
        Some(c) if !c.is_empty() => c,
        _ => {
            if let Some(state_param) = query.state.as_deref().filter(|s| !s.is_empty())
                && let Ok(oauth_state) =
                    user_token_service::peek_oauth_state(&state.db, state_param).await
                && let Some(uri) = oauth_state.app_return_uri.as_deref()
                && let Some(redirect) =
                    app_return_redirect(&state.config, uri, Some("provider_error"))
            {
                return redirect;
            }
            if let Some(nonce) = query
                .state
                .as_deref()
                .and_then(user_token_service::chat_attempt_nonce_from_state)
            {
                return redirect_to_oauth_completion(
                    frontend_url,
                    "error",
                    OAuthFlowKind::ChatConnect.as_wire(),
                    Some("provider_error"),
                    Some(nonce),
                );
            }
            return redirect_callback(frontend_url, "error", Some("Missing authorization code"));
        }
    };
    let state_param = match query.state.as_deref() {
        Some(s) if !s.is_empty() => s,
        _ => {
            return redirect_callback(frontend_url, "error", Some("Missing state parameter"));
        }
    };

    // Peek at the OAuth state to find the provider_id and verify user ownership
    let oauth_state = match user_token_service::peek_oauth_state(&state.db, state_param).await {
        Ok(s) => s,
        Err(e) => {
            audit_service::log_async(
                state.db.clone(),
                auth_user.as_ref().map(|u| u.user_id.to_string()),
                "provider_oauth_callback_failed".to_string(),
                Some(serde_json::json!({ "error": e.to_string() })),
                auth_user.as_ref().and_then(|u| u.ip_address.clone()),
                auth_user.as_ref().and_then(|u| u.user_agent.clone()),
                auth_user.as_ref().and_then(|u| u.api_key_id.clone()),
                auth_user.as_ref().and_then(|u| u.api_key_name.clone()),
            );
            if let Some(nonce) = user_token_service::chat_attempt_nonce_from_state(state_param) {
                return redirect_to_oauth_completion(
                    frontend_url,
                    "error",
                    OAuthFlowKind::ChatConnect.as_wire(),
                    Some("state_invalid"),
                    Some(nonce),
                );
            }
            if state.config.browser_sso.cookie_namespace.is_some() {
                return continuation_page(&state, "unavailable");
            }
            return redirect_callback(
                frontend_url,
                "error",
                Some("Invalid or expired OAuth state"),
            );
        }
    };

    if ensure_callback_user_matches_state(auth_user.as_ref(), &oauth_state.user_id).is_err() {
        let claimed = claim_callback_launch(&state, &oauth_state, headers).await;
        return session_mismatch_redirect(&state, auth_user.as_ref(), &oauth_state, claimed).await;
    }

    let oauth_state = if !needs_web_sign_in(&state, &oauth_state, auth_user.as_ref())
        && let Some(proof) = connector_browser_proof(&state, &oauth_state, headers)
    {
        match connector_launch_service::claim_browser(&state.db, &oauth_state, &proof).await {
            Ok(claimed) => claimed,
            Err(_) => {
                let code = if oauth_state.expires_at <= chrono::Utc::now() {
                    "state_expired"
                } else if oauth_state.consumed {
                    "state_replayed"
                } else {
                    "state_invalid"
                };
                return connector_error_return(
                    &state,
                    &oauth_state,
                    code,
                    "Invalid or expired OAuth state",
                );
            }
        }
    } else {
        return match connector_launch_service::stage(
            &state.db,
            &state.encryption_keys,
            &oauth_state,
            code,
        )
        .await
        {
            Ok(id) => continuation_page(&state, &id),
            Err(_) => connector_error_return(
                &state,
                &oauth_state,
                "state_invalid",
                "Invalid or expired OAuth state",
            ),
        };
    };
    finish_connector_callback(&state, auth_user.as_ref(), &oauth_state, code).await
}

async fn session_mismatch_redirect(
    state: &AppState,
    auth_user: Option<&AuthUser>,
    oauth_state: &OAuthState,
    claimed: bool,
) -> axum::response::Redirect {
    let frontend_url = state.config.frontend_url.trim_end_matches('/');
    let provider_id = &oauth_state.provider_config_id;
    let completion_flow = completion_page_flow(oauth_state);
    let completion_nonce = oauth_state.attempt_nonce.as_deref();
    let browser_session_user_id = auth_user.map(|u| u.user_id.to_string());
    let browser_email = match browser_session_user_id.as_deref() {
        Some(user_id) => admin_user_service::get_user_email(&state.db, user_id)
            .await
            .ok()
            .flatten(),
        None => None,
    };
    let initiator_email = admin_user_service::get_user_email(&state.db, &oauth_state.user_id)
        .await
        .ok()
        .flatten();
    let advice = if state.config.browser_sso.cookie_namespace.is_some() {
        "Sign in with the account that started the connection and start again."
    } else {
        "Sign out of NyxID in this browser (or switch to the CLI account) and retry."
    };
    let message = match (initiator_email.as_deref(), browser_email.as_deref()) {
        (Some(cli_email), Some(browser_email)) => format!(
            "This OAuth flow was started by {}, but this browser is signed in as {}. {advice}",
            mask_email(cli_email),
            mask_email(browser_email)
        ),
        _ => format!("This OAuth flow was started by a different NyxID account. {advice}"),
    };
    let owner_id = oauth_state
        .target_user_id
        .as_deref()
        .unwrap_or(&oauth_state.user_id);
    let failed_placeholders = if claimed {
        match fail_callback_placeholders(&state.db, oauth_state, owner_id, &message).await {
            Ok(count) => Some(count),
            Err(error) => {
                tracing::warn!(
                    user_id = %owner_id,
                    provider_id = %provider_id,
                    error = %error,
                    "failed to mark OAuth placeholders as failed after session mismatch"
                );
                None
            }
        }
    } else {
        None
    };
    audit_service::log_async(
        state.db.clone(),
        Some(oauth_state.user_id.clone()),
        "provider_oauth_callback_failed".to_string(),
        Some(serde_json::json!({
            "provider_id": provider_id,
            // Use a fixed audit error so future detailed mismatch errors cannot leak identifiers.
            "error": "session mismatch",
            "reason": "session_mismatch",
            "browser_session_user_id": browser_session_user_id,
            "on_behalf_of": &oauth_state.target_user_id,
            "failed_placeholders": failed_placeholders,
        })),
        auth_user.and_then(|u| u.ip_address.clone()),
        auth_user.and_then(|u| u.user_agent.clone()),
        auth_user.and_then(|u| u.api_key_id.clone()),
        auth_user.and_then(|u| u.api_key_name.clone()),
    );
    if let Some(uri) = oauth_state.app_return_uri.as_deref()
        && let Some(redirect) = app_return_redirect(&state.config, uri, Some("session_mismatch"))
    {
        return redirect;
    }
    if let Some(flow) = completion_flow {
        return redirect_to_oauth_completion(
            frontend_url,
            "error",
            flow.as_wire(),
            Some("session_mismatch"),
            completion_nonce,
        );
    }
    redirect_callback(frontend_url, "error", Some(&message))
}

#[cfg(test)]
async fn generic_oauth_callback_impl(
    state: AppState,
    auth_user: Option<AuthUser>,
    query: GenericOAuthCallbackQuery,
) -> axum::response::Response {
    let mut headers = HeaderMap::new();
    if let Some(id) = query.state.as_deref() {
        let cookie = format!(
            "{}=test-launch-proof",
            connector_launch_service::cookie_name(id)
        );
        headers.insert(header::COOKIE, cookie.parse().unwrap());
    }
    generic_oauth_callback_with_headers(state, auth_user, query, &headers).await
}

async fn finish_connector_callback(
    state: &AppState,
    auth_user: Option<&AuthUser>,
    oauth_state: &OAuthState,
    code: &str,
) -> axum::response::Redirect {
    let frontend_url = state.config.frontend_url.trim_end_matches('/');
    let provider_id = &oauth_state.provider_config_id;
    let completion_flow = completion_page_flow(oauth_state);
    let completion_nonce = oauth_state.attempt_nonce.as_deref();
    let redirect_path = oauth_state.redirect_path.as_deref();
    match user_token_service::complete_claimed_oauth_callback(
        &state.db,
        &state.encryption_keys,
        &state.config.base_url,
        code,
        oauth_state,
    )
    .await
    {
        Ok(outcome) => {
            audit_service::log_async(
                state.db.clone(),
                Some(outcome.user_id.clone()),
                "provider_token_connected".to_string(),
                Some(serde_json::json!({
                    "provider_id": provider_id,
                    "token_type": "oauth2",
                    "on_behalf_of": &oauth_state.target_user_id,
                    "connection_id": &outcome.connection_id,
                })),
                auth_user.and_then(|u| u.ip_address.clone()),
                auth_user.and_then(|u| u.user_agent.clone()),
                auth_user.and_then(|u| u.api_key_id.clone()),
                auth_user.and_then(|u| u.api_key_name.clone()),
            );

            // Multi-connection writes already populated the UserApiKey
            // directly inside `handle_oauth_callback`. The legacy fan-out
            // sync only matters when the callback wrote to
            // `user_provider_tokens` (connection_id == None).
            if outcome.connection_id.is_some() {
                // Skip legacy sync but still wake the wizard if redirect was set.
                // (No further work needed; UserApiKey already active.)
                tracing::debug!(
                    user_id = %outcome.user_id,
                    provider_id = %provider_id,
                    connection_id = ?outcome.connection_id,
                    "Multi-connection callback complete; skipping legacy sync"
                );
            } else if let Err(error) = sync_provider_credentials_to_unified_keys(
                state,
                &outcome.user_id,
                provider_id,
                true,
                // NyxID#917: fresh OAuth callback — stamp `last_authorized_at`
                // on legacy keys so the manage-scopes wizard's polling
                // completion predicate fires instead of timing out at 5 min.
                true,
            )
            .await
            {
                let user_msg = safe_error_message(&error);
                let failed_placeholders = match fail_callback_placeholders(
                    &state.db,
                    oauth_state,
                    &outcome.user_id,
                    &user_msg,
                )
                .await
                {
                    Ok(count) => Some(count),
                    Err(e) => {
                        tracing::warn!(
                            user_id = %outcome.user_id,
                            provider_id = %provider_id,
                            error = %e,
                            "failed to mark OAuth placeholders as failed after sync error"
                        );
                        None
                    }
                };
                audit_service::log_async(
                    state.db.clone(),
                    Some(outcome.user_id.clone()),
                    "provider_oauth_callback_failed".to_string(),
                    Some(serde_json::json!({
                        "provider_id": provider_id,
                        "error": error.to_string(),
                        "reason": "failed_to_sync_unified_keys",
                        "failed_placeholders": failed_placeholders,
                    })),
                    auth_user.and_then(|u| u.ip_address.clone()),
                    auth_user.and_then(|u| u.user_agent.clone()),
                    auth_user.and_then(|u| u.api_key_id.clone()),
                    auth_user.and_then(|u| u.api_key_name.clone()),
                );
                if let Some(uri) = oauth_state.app_return_uri.as_deref()
                    && let Some(redirect) =
                        app_return_redirect(&state.config, uri, Some("exchange_failed"))
                {
                    return redirect;
                }
                if let Some(flow) = completion_flow {
                    return redirect_to_oauth_completion(
                        frontend_url,
                        "error",
                        flow.as_wire(),
                        Some("exchange_failed"),
                        completion_nonce,
                    );
                }
                if let Some(path) = redirect_path {
                    return redirect_to_path(frontend_url, path, "error", Some(&user_msg));
                }
                return redirect_callback(frontend_url, "error", Some(&user_msg));
            }

            if let (Some(connect_link_id), Some(connection_id)) = (
                oauth_state.connect_link_id.as_deref(),
                outcome.connection_id.as_deref(),
            ) {
                match crate::services::connect_link_service::complete_oauth_callback(
                    &state.db,
                    connect_link_id,
                    &outcome.user_id,
                    connection_id,
                )
                .await
                {
                    Ok(view) => {
                        audit_service::log_async(
                            state.db.clone(),
                            Some(outcome.user_id.clone()),
                            "connect_link_completed".to_string(),
                            Some(serde_json::json!({
                                "connect_link_id": &view.link.id,
                                "service_id": &view.link.service_id,
                                "service_slug": &view.link.service_slug,
                                "user_service_id": &view.link.completed_user_service_id,
                                "scopes": &view.link.scopes,
                            })),
                            auth_user.and_then(|user| user.ip_address.clone()),
                            auth_user.and_then(|user| user.user_agent.clone()),
                            auth_user.and_then(|user| user.api_key_id.clone()),
                            auth_user.and_then(|user| user.api_key_name.clone()),
                        );
                        crate::services::connect_link_service::dispatch_terminal_webhook_if_needed(
                            &state.db,
                            &state.developer_webhook_dispatcher,
                            &view.link.id,
                        )
                        .await;
                        // Correlate the hosted tab with the OAuth attempt that completed the link.
                        let receipt = crate::crypto::token::hash_token(&oauth_state.id);
                        let path = format!("/connect/return/{connect_link_id}#flow={receipt}");
                        return redirect_to_path(frontend_url, &path, "success", None);
                    }
                    Err(error) => {
                        crate::services::connect_link_service::dispatch_terminal_webhook_if_needed(
                            &state.db,
                            &state.developer_webhook_dispatcher,
                            connect_link_id,
                        )
                        .await;
                        tracing::warn!(
                            connect_link_id,
                            connection_id,
                            %error,
                            "OAuth connection succeeded but connect-link completion failed"
                        );
                    }
                }
            }

            if let Some(uri) = oauth_state.app_return_uri.as_deref()
                && let Some(redirect) = app_return_redirect(&state.config, uri, None)
            {
                redirect
            } else if let Some(flow) = completion_flow {
                redirect_to_oauth_completion(
                    frontend_url,
                    "complete",
                    flow.as_wire(),
                    None,
                    completion_nonce,
                )
            } else if let Some(path) = redirect_path {
                redirect_to_path(frontend_url, path, "success", None)
            } else {
                redirect_callback(frontend_url, "success", None)
            }
        }
        Err(e) => {
            let owner_id = oauth_state
                .target_user_id
                .as_deref()
                .unwrap_or(&oauth_state.user_id);
            let user_msg = safe_error_message(&e);
            let failed_placeholders =
                match fail_callback_placeholders(&state.db, oauth_state, owner_id, &user_msg).await
                {
                    Ok(count) => Some(count),
                    Err(error) => {
                        tracing::warn!(
                            user_id = %owner_id,
                            provider_id = %provider_id,
                            error = %error,
                            "failed to mark OAuth placeholders as failed"
                        );
                        None
                    }
                };
            audit_service::log_async(
                state.db.clone(),
                Some(oauth_state.user_id.clone()),
                "provider_oauth_callback_failed".to_string(),
                Some(serde_json::json!({
                    "provider_id": provider_id,
                    "error": e.to_string(),
                    "on_behalf_of": &oauth_state.target_user_id,
                    "failed_placeholders": failed_placeholders,
                })),
                auth_user.and_then(|u| u.ip_address.clone()),
                auth_user.and_then(|u| u.user_agent.clone()),
                auth_user.and_then(|u| u.api_key_id.clone()),
                auth_user.and_then(|u| u.api_key_name.clone()),
            );
            // Sanitize error for user-facing redirect -- never leak internal details
            if let Some(uri) = oauth_state.app_return_uri.as_deref()
                && let Some(redirect) =
                    app_return_redirect(&state.config, uri, Some("exchange_failed"))
            {
                redirect
            } else if let Some(flow) = completion_flow {
                let code = if oauth_state.expires_at < chrono::Utc::now() {
                    "state_expired"
                } else if oauth_state.consumed {
                    "state_replayed"
                } else if oauth_state.image_consent.is_some()
                    && matches!(&e, AppError::BadRequest(message) if message == user_token_service::IMAGE_REFRESH_REQUIRED)
                {
                    "image_refresh_required"
                } else {
                    "exchange_failed"
                };
                redirect_to_oauth_completion(
                    frontend_url,
                    "error",
                    flow.as_wire(),
                    Some(code),
                    completion_nonce,
                )
            } else if let Some(path) = redirect_path {
                redirect_to_path(frontend_url, path, "error", Some(&user_msg))
            } else {
                redirect_callback(frontend_url, "error", Some(&user_msg))
            }
        }
    }
}

fn validate_mobile_oauth_return(
    query: &OAuthInitiateQuery,
    configured_schemes: &[String],
) -> AppResult<()> {
    if let Some(uri) = query.app_return_uri.as_deref() {
        super::mobile_redirect::validate_app_return_uri(uri, configured_schemes)?;
        if query.redirect_path.is_some() || matches!(query.flow.as_deref(), Some("cc" | "wz")) {
            return Err(AppError::ValidationError(
                "app_return_uri cannot be combined with redirect_path or a completion-page flow"
                    .into(),
            ));
        }
    }
    Ok(())
}

/// Only fixed result tokens cross the native return boundary. Remove caller
/// query parameters too, so neither state nor credential material can be echoed.
fn app_return_redirect(
    config: &crate::config::AppConfig,
    uri: &str,
    error_code: Option<&str>,
) -> Option<axum::response::Redirect> {
    if super::mobile_redirect::validate_app_return_uri(uri, &config.mobile_app_return_schemes)
        .is_err()
    {
        tracing::warn!("stored OAuth app return URI failed validation; using frontend redirect");
        return None;
    }
    let Ok(mut url) = url::Url::parse(uri) else {
        tracing::warn!("stored OAuth app return URI could not be parsed; using frontend redirect");
        return None;
    };
    url.set_query(None);
    url.query_pairs_mut().append_pair(
        "status",
        if error_code.is_some() {
            "error"
        } else {
            "success"
        },
    );
    if let Some(code) = error_code {
        url.query_pairs_mut().append_pair("code", code);
    }
    Some(axum::response::Redirect::to(url.as_str()))
}

fn is_chat_connect_state(oauth_state: &OAuthState) -> bool {
    oauth_state.flow_kind.as_deref() == Some(OAuthFlowKind::ChatConnect.as_wire())
}

/// Flows whose callback lands on the standalone `/oauth-complete` page rather
/// than `redirect_path`: chat popups and CLI-started connections. CLI callers
/// keep sending `redirect_path` so older servers still have a destination.
fn completion_page_flow(oauth_state: &OAuthState) -> Option<OAuthFlowKind> {
    match oauth_state
        .flow_kind
        .as_deref()
        .and_then(OAuthFlowKind::parse)
    {
        Some(flow @ (OAuthFlowKind::ChatConnect | OAuthFlowKind::WizardConnect)) => Some(flow),
        _ => None,
    }
}

// Native returns and the CLI wizard can intentionally use a browser with
// no NyxID session. They still require launch proof or owner confirmation.
fn needs_web_sign_in(state: &AppState, oauth: &OAuthState, auth: Option<&AuthUser>) -> bool {
    if state.config.browser_sso.cookie_namespace.is_none() {
        return false;
    }
    let native = oauth.app_return_uri.as_deref().is_some_and(|uri| {
        super::mobile_redirect::validate_app_return_uri(
            uri,
            &state.config.mobile_app_return_schemes,
        )
        .is_ok()
    });
    !native
        && completion_page_flow(oauth) != Some(OAuthFlowKind::WizardConnect)
        && !auth.is_some_and(|user| {
            super::login_client_context::require_first_party_human(user).is_ok()
        })
}

fn continuation_page(state: &AppState, id: &str) -> axum::response::Redirect {
    let frontend = state.config.frontend_url.trim_end_matches('/');
    // Only a hint for displaying the recovery screen. The server always
    // checks the initiating account independently of the URL.
    let mode = if state.config.browser_sso.cookie_namespace.is_some() {
        "?recover=1"
    } else {
        ""
    };
    axum::response::Redirect::to(&format!("{frontend}/connector-continuation/{id}{mode}"))
}

fn connector_browser_proof(
    state: &AppState,
    oauth: &OAuthState,
    headers: &HeaderMap,
) -> Option<String> {
    let cookie = crate::mw::browser_cookies::read_cookie(
        headers,
        &connector_launch_service::cookie_name(&oauth.id),
        state.config.browser_sso.isolated_cookies,
    );
    connector_launch_service::matching_proof(oauth, cookie)
}

async fn claim_callback_launch(state: &AppState, oauth: &OAuthState, headers: &HeaderMap) -> bool {
    let Some(proof) = connector_browser_proof(state, oauth, headers) else {
        return false;
    };
    connector_launch_service::claim_browser(&state.db, oauth, &proof)
        .await
        .is_ok()
}

fn connector_error_return(
    state: &AppState,
    oauth: &OAuthState,
    code: &str,
    message: &str,
) -> axum::response::Redirect {
    let frontend = state.config.frontend_url.trim_end_matches('/');
    if let Some(uri) = oauth.app_return_uri.as_deref()
        && let Some(redirect) = app_return_redirect(&state.config, uri, Some(code))
    {
        return redirect;
    }
    if let Some(flow) = completion_page_flow(oauth) {
        return redirect_to_oauth_completion(
            frontend,
            "error",
            flow.as_wire(),
            Some(code),
            oauth.attempt_nonce.as_deref(),
        );
    }
    if state.config.browser_sso.cookie_namespace.is_some()
        && matches!(code, "state_invalid" | "state_expired" | "state_replayed")
    {
        return continuation_page(state, "unavailable");
    }
    if let Some(path) = oauth.redirect_path.as_deref() {
        return redirect_to_path(frontend, path, "error", Some(message));
    }
    redirect_callback(frontend, "error", Some(message))
}

#[derive(Deserialize)]
pub struct ConnectorConfirmation {
    confirm: bool,
}

#[derive(Serialize)]
pub struct ConnectorContinuationPreview {
    provider: String,
    account: String,
}

pub async fn resume_connector_continuation(
    State(state): State<AppState>,
    opt_auth_user: OptionalAuthUser,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> AppResult<axum::response::Response> {
    // The fallback includes this path segment in a Location header. Validate
    // before either lookup or redirect construction, including expired IDs.
    if id.len() != 36 || uuid::Uuid::parse_str(&id).is_err() {
        return Err(AppError::NotFound("Connection request not found".into()));
    }
    let fallback = || continuation_page(&state, &id).into_response();
    let unavailable = || {
        if state.config.browser_sso.cookie_namespace.is_some() {
            continuation_page(&state, "unavailable").into_response()
        } else {
            fallback()
        }
    };
    let oauth = match connector_launch_service::pending(&state.db, &id).await {
        Ok(oauth) => oauth,
        Err(AppError::NotFound(_)) => return Ok(unavailable()),
        Err(error) => return Err(error),
    };
    let proof = connector_browser_proof(&state, &oauth, &headers);
    if ensure_callback_user_matches_state(opt_auth_user.0.as_ref(), &oauth.user_id).is_err() {
        let claimed = if let Some(proof) = proof {
            connector_launch_service::confirm_by_launch_proof(
                &state.db,
                &state.encryption_keys,
                &id,
                &proof,
            )
            .await
            .is_ok()
        } else {
            false
        };
        let redirect =
            session_mismatch_redirect(&state, opt_auth_user.0.as_ref(), &oauth, claimed).await;
        return Ok(clear_connector_cookie(
            &state,
            Some(&connector_launch_service::cookie_name(&oauth.id)),
            redirect.into_response(),
        ));
    }
    let denial = oauth
        .pending_callback
        .as_ref()
        .is_some_and(|pending| pending.provider_error.is_some());
    let Some(proof) =
        proof.filter(|_| denial || !needs_web_sign_in(&state, &oauth, opt_auth_user.0.as_ref()))
    else {
        return Ok(clear_connector_cookie(
            &state,
            Some(&connector_launch_service::cookie_name(&oauth.id)),
            fallback(),
        ));
    };
    let response = match connector_launch_service::confirm_by_launch_proof(
        &state.db,
        &state.encryption_keys,
        &id,
        &proof,
    )
    .await
    {
        Ok((pending, code)) => {
            finish_staged_connector_callback(&state, opt_auth_user.0.as_ref(), &pending, &code)
                .await
                .into_response()
        }
        Err(AppError::NotFound(_)) => unavailable(),
        Err(error) => error.into_response(),
    };
    Ok(clear_connector_cookie(
        &state,
        Some(&connector_launch_service::cookie_name(&oauth.id)),
        response,
    ))
}

async fn finish_staged_connector_callback(
    state: &AppState,
    auth: Option<&AuthUser>,
    oauth: &OAuthState,
    code: &str,
) -> axum::response::Redirect {
    if let Some(error) = oauth
        .pending_callback
        .as_ref()
        .and_then(|pending| pending.provider_error.as_deref())
    {
        let message = safe_provider_error_message(error, None);
        let owner = oauth.target_user_id.as_deref().unwrap_or(&oauth.user_id);
        if let Some(id) = oauth.connect_link_id.as_deref()
            && let Err(error) = crate::services::connect_link_service::record_provider_error(
                &state.db,
                id,
                owner,
                &format!("provider_{error}"),
            )
            .await
        {
            tracing::warn!(connect_link_id = id, %error, "failed to record connect-link provider decline");
        }
        let failed = match fail_callback_placeholders(&state.db, oauth, owner, &message).await {
            Ok(count) => Some(count),
            Err(error) => {
                tracing::warn!(%error, "failed to mark staged OAuth placeholders as failed");
                None
            }
        };
        audit_service::log_async(
            state.db.clone(),
            Some(oauth.user_id.clone()),
            "provider_oauth_callback_failed".into(),
            Some(serde_json::json!({"error": error, "failed_placeholders": failed})),
            auth.and_then(|user| user.ip_address.clone()),
            auth.and_then(|user| user.user_agent.clone()),
            auth.and_then(|user| user.api_key_id.clone()),
            auth.and_then(|user| user.api_key_name.clone()),
        );
        connector_error_return(
            state,
            oauth,
            if error == "access_denied" {
                "access_denied"
            } else {
                "provider_error"
            },
            &message,
        )
    } else {
        finish_connector_callback(state, auth, oauth, code).await
    }
}

pub async fn preview_connector_continuation(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<ConnectorContinuationPreview>> {
    super::login_client_context::require_first_party_human(&auth_user)?;
    let user_id = auth_user.user_id.to_string();
    let pending = connector_launch_service::preview(&state.db, &id, &user_id).await?;
    let provider = provider_service::get_provider(&state.db, &pending.provider_config_id).await?;
    let account = admin_user_service::get_user_email(&state.db, &user_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Connection request unavailable".into()))?;
    Ok(Json(ConnectorContinuationPreview {
        provider: provider.name,
        account,
    }))
}

pub async fn confirm_connector_continuation(
    State(state): State<AppState>,
    auth_user: Result<AuthUser, AppError>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Form(body): Form<ConnectorConfirmation>,
) -> AppResult<axum::response::Response> {
    // A form navigation must remain recoverable if the session or the
    // continuation expired while the user was reading the preview.
    let navigation = state.config.browser_sso.cookie_namespace.is_some()
        && headers
            .get("sec-fetch-mode")
            .is_some_and(|v| v == "navigate");
    let auth_user = match auth_user {
        Err(AppError::Unauthorized(_) | AppError::TokenExpired) if navigation => {
            let id = uuid::Uuid::parse_str(&id)
                .map_or_else(|_| "unavailable".to_owned(), |id| id.to_string());
            return Ok(continuation_page(&state, &id).into_response());
        }
        result => result?,
    };
    super::login_client_context::require_first_party_human(&auth_user)?;
    if !body.confirm {
        return Err(AppError::ValidationError(
            "Confirm the connection to continue".into(),
        ));
    }
    let user_id = auth_user.user_id.to_string();
    let (pending, code) =
        match connector_launch_service::confirm(&state.db, &state.encryption_keys, &id, &user_id)
            .await
        {
            Err(AppError::NotFound(_)) if navigation => {
                return Ok(continuation_page(&state, "unavailable").into_response());
            }
            result => result?,
        };
    let response = finish_staged_connector_callback(&state, Some(&auth_user), &pending, &code)
        .await
        .into_response();
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| url::Url::parse(value).ok());
    let frontend =
        url::Url::parse(&state.config.frontend_url).expect("configured frontend URL should parse");
    let return_url = location
        .filter(|location| {
            if location.origin() == frontend.origin() {
                return true;
            }
            let mut base = location.clone();
            base.set_query(None);
            base.set_fragment(None);
            pending.app_return_uri.as_deref() == Some(base.as_str())
                && super::mobile_redirect::validate_app_return_uri(
                    base.as_str(),
                    &state.config.mobile_app_return_schemes,
                )
                .is_ok()
        })
        .unwrap_or_else(|| {
            frontend
                .join("/providers/callback?status=error")
                .expect("local URL")
        });
    // End the form submission before a custom-scheme or cross-origin
    // navigation. The interstitial rechecks the destination at the sink.
    Ok(clear_connector_cookie(
        &state,
        Some(&connector_launch_service::cookie_name(&pending.id)),
        super::oauth_consent_response::redirect_interstitial(
            return_url.as_str(),
            "Returning to the application",
            "Redirecting to the application…",
            0,
        ),
    ))
}

async fn fail_callback_placeholders(
    db: &mongodb::Database,
    oauth_state: &OAuthState,
    owner_id: &str,
    error_message: &str,
) -> AppResult<u64> {
    if let Some(consent) = &oauth_state.image_consent {
        return user_api_key_service::clear_image_attempt(
            db,
            owner_id,
            &consent.key_id,
            &oauth_state.id,
        )
        .await;
    }
    if is_chat_connect_state(oauth_state) {
        let (Some(connection_id), Some(attempt_nonce)) = (
            oauth_state.connection_id.as_deref(),
            oauth_state.attempt_nonce.as_deref(),
        ) else {
            return Ok(0);
        };
        user_api_key_service::fail_chat_oauth_placeholder(
            db,
            connection_id,
            attempt_nonce,
            error_message,
        )
        .await
    } else {
        user_api_key_service::fail_oauth_placeholders(
            db,
            owner_id,
            &oauth_state.provider_config_id,
            oauth_state.connection_id.as_deref(),
            error_message,
        )
        .await
    }
}

/// POST /api/v1/providers/callback
///
/// Handles OAuth callbacks from providers that use response_mode=form_post (e.g., Apple).
/// Reads code and state from the form body instead of query params. Session
/// cookies are optional here because cross-site POST callbacks may omit Lax cookies.
pub async fn generic_oauth_callback_post(
    State(state): State<AppState>,
    opt_auth_user: OptionalAuthUser,
    headers: HeaderMap,
    Form(params): Form<HashMap<String, String>>,
) -> axum::response::Response {
    let query = GenericOAuthCallbackQuery {
        code: params.get("code").cloned(),
        state: params.get("state").cloned(),
        error: params.get("error").cloned(),
        error_description: params.get("error_description").cloned(),
    };
    connector_callback_response(state, opt_auth_user.0, query, &headers, true).await
}

/// Build a redirect URL to the frontend callback page with status params.
fn redirect_callback(
    frontend_url: &str,
    status: &str,
    message: Option<&str>,
) -> axum::response::Redirect {
    let mut url = url::Url::parse(&format!("{frontend_url}/providers/callback"))
        .expect("frontend_url should be a valid URL");
    url.query_pairs_mut().append_pair("status", status);
    if let Some(msg) = message {
        url.query_pairs_mut().append_pair("message", msg);
    }
    axum::response::Redirect::to(url.as_str())
}

/// Build a redirect URL to a custom frontend path with provider_status params.
/// Used for admin-on-behalf flows that redirect back to the SA detail page.
fn redirect_to_path(
    frontend_url: &str,
    path: &str,
    status: &str,
    message: Option<&str>,
) -> axum::response::Redirect {
    let mut url = url::Url::parse(&format!("{frontend_url}{path}"))
        .expect("frontend_url + path should be a valid URL");
    url.query_pairs_mut().append_pair("provider_status", status);
    if let Some(msg) = message {
        url.query_pairs_mut().append_pair("message", msg);
    }
    axum::response::Redirect::to(url.as_str())
}

/// Build the popup completion redirect from fixed tokens and an opaque nonce.
fn redirect_to_oauth_completion(
    frontend_url: &str,
    status: &str,
    flow: &str,
    code: Option<&str>,
    nonce: Option<&str>,
) -> axum::response::Redirect {
    let mut url = url::Url::parse(&format!("{frontend_url}/oauth-complete"))
        .expect("frontend_url should be a valid URL");
    let mut query = url.query_pairs_mut();
    query
        .append_pair("status", status)
        .append_pair("flow", flow);
    if let Some(code) = code {
        query.append_pair("code", code);
    }
    if let Some(nonce) = nonce {
        query.append_pair("nonce", nonce);
    }
    drop(query);
    axum::response::Redirect::to(url.as_str())
}

/// DELETE /api/v1/providers/{provider_id}/disconnect
///
/// Audit primary `user_id` is the affected token owner (`effective_user_id`);
/// org-targeted calls add `on_behalf_of` when the caller differs, matching OAuth callback events.
#[utoipa::path(
    delete,
    path = "/api/v1/providers/{provider_id}/disconnect",
    params(
        ("provider_id" = String, Path, description = "Provider configuration ID"),
        ("target_org_id" = Option<String>, Query, description = "Operate on an organization-owned provider token"),
        ("cascade_grant" = Option<bool>, Query, description = "Confirm deletion of all same-owner connections sharing an upstream OAuth grant"),
        ("grant_scope" = Option<String>, Query, description = "Set to token to remove the provider connection without revoking the upstream grant")
    ),
    responses(
        (status = 200, description = "Provider disconnected", body = DisconnectProviderResponse),
        (status = 400, description = "Invalid or conflicting revocation options", body = crate::errors::ErrorResponse),
        (status = 401, description = "Unauthorized", body = crate::errors::ErrorResponse),
        (status = 404, description = "Provider token not found", body = crate::errors::ErrorResponse),
        (status = 409, description = "OAuth grant cascade confirmation required", body = crate::errors::ErrorResponse)
    ),
    tag = "Providers"
)]
pub async fn disconnect_provider(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    Path(provider_id): Path<String>,
    Query(query): Query<DisconnectProviderQuery>,
) -> AppResult<Json<DisconnectProviderResponse>> {
    let user_id_str = auth_user.user_id.to_string();
    let options = unified_key_service::DisconnectOptions {
        cascade_grant: query.cascade_grant.unwrap_or(false),
        grant_scope: query.grant_scope,
    };
    options.validate()?;
    let target_org_user_id =
        resolve_oauth_target_org(&state, &user_id_str, query.target_org_id.as_deref(), true)
            .await?;
    let effective_user_id = target_org_user_id.as_deref().unwrap_or(&user_id_str);

    let audit_actor = audit_service::AuditActor::from_auth_user(&auth_user);
    let result = unified_key_service::disconnect_credentials(
        &state.db,
        &state.encryption_keys,
        effective_user_id,
        &audit_actor,
        unified_key_service::DisconnectTarget::Provider(&provider_id),
        options,
    )
    .await?;
    for event in &result.deleted_services {
        crate::telemetry::observe_and_emit(
            &state,
            &user_id_str,
            auth_user.api_key_id.as_deref(),
            &tele,
            TelemetryEvent::KeyDeleted {
                source: event.source.clone(),
            },
        )
        .await;
    }

    let mut event_data = serde_json::json!({ "provider_id": &provider_id });
    if effective_user_id != user_id_str {
        event_data["on_behalf_of"] = serde_json::Value::String(effective_user_id.to_string());
    }

    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "provider_token_disconnected",
        Some(event_data),
    );

    Ok(Json(DisconnectProviderResponse {
        status: "disconnected".to_string(),
        message: "Provider disconnected and credentials removed".to_string(),
        upstream_revocation_scheduled: result.upstream_revocation_scheduled,
    }))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProviderTokenAuthorizationEvidenceResponse {
    pub provider_id: String,
    pub status: String,
    pub state_version: i64,
    pub updated_at: String,
}

/// GET /api/v1/providers/{provider_id}/authorization
///
/// Secret-free projection of the caller's legacy provider-token state.
pub async fn get_provider_token_authorization(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(provider_id): Path<String>,
) -> AppResult<Json<ProviderTokenAuthorizationEvidenceResponse>> {
    let user_id = auth_user.user_id.to_string();
    let token = state
        .db
        .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
        .find_one(doc! {
            "user_id": &user_id,
            "provider_config_id": &provider_id,
        })
        .sort(doc! { "updated_at": -1_i32 })
        .await?
        .ok_or_else(|| AppError::NotFound("Provider token not found".to_string()))?;
    Ok(Json(ProviderTokenAuthorizationEvidenceResponse {
        provider_id: token.provider_config_id,
        status: token.status,
        state_version: token.state_version,
        updated_at: token.updated_at.to_rfc3339(),
    }))
}

/// POST /api/v1/providers/{provider_id}/refresh
///
/// Audit primary `user_id` is the affected token owner (`effective_user_id`);
/// org-targeted calls add `on_behalf_of` when the caller differs, matching OAuth callback events.
pub async fn manual_refresh(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(provider_id): Path<String>,
    Query(query): Query<ProviderTokenTargetQuery>,
) -> AppResult<Json<ConnectResponse>> {
    let user_id_str = auth_user.user_id.to_string();
    let target_org_user_id =
        resolve_oauth_target_org(&state, &user_id_str, query.target_org_id.as_deref(), true)
            .await?;
    let effective_user_id = target_org_user_id.as_deref().unwrap_or(&user_id_str);

    // Attempt to get active token (which triggers lazy refresh for expired OAuth tokens)
    user_token_service::get_active_token(
        &state.db,
        &state.encryption_keys,
        effective_user_id,
        &provider_id,
        Some(&state.connection_expiry_notifier),
    )
    .await?;
    sync_refreshed_credentials_to_unified_keys(&state, effective_user_id, &provider_id).await?;

    let mut event_data = serde_json::json!({ "provider_id": &provider_id });
    if effective_user_id != user_id_str {
        event_data["on_behalf_of"] = serde_json::Value::String(effective_user_id.to_string());
    }

    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "provider_token_refreshed",
        Some(event_data),
    );

    Ok(Json(ConnectResponse {
        status: "refreshed".to_string(),
        message: "Token refreshed successfully".to_string(),
    }))
}

/// POST /api/v1/providers/{provider_id}/connect/device-code/initiate
///
/// RFC 8628 Step 1: Request a device code from the provider.
/// Returns user_code & verification_uri for the user to authenticate in their browser.
pub async fn request_device_code(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(provider_id): Path<String>,
    Query(query): Query<DeviceCodeInitiateQuery>,
) -> AppResult<Json<DeviceCodeInitiateResponse>> {
    let user_id_str = auth_user.user_id.to_string();
    let additional_scopes = user_token_service::parse_additional_scopes(query.scope.as_deref())?;
    // Scope-picker override (NyxID#917) — see the matching block in the OAuth
    // initiate handler. Present (even empty) → replaces default-merge.
    let scope_override = match query.scope_override.as_deref() {
        Some(raw) => Some(user_token_service::parse_additional_scopes(Some(raw))?),
        None => None,
    };

    // See `initiate_oauth_connect` for the org-targeting contract.
    let target_org_user_id =
        resolve_oauth_target_org(&state, &user_id_str, query.target_org_id.as_deref(), false)
            .await?;

    // Multi-connection: thread the placeholder's `connection_id` (if the
    // wizard passed `key_id`) so the device-code completion writes the
    // token onto that key. `None` keeps the legacy `user_provider_tokens`
    // path. See `initiate_oauth_connect` for the full rationale.
    let effective_owner = target_org_user_id.as_deref().unwrap_or(&user_id_str);
    let flow_key = resolve_api_key_for_auth_flow(
        &state,
        &user_id_str,
        effective_owner,
        query.key_id.as_deref(),
    )
    .await?;
    let connection_id = flow_key.as_ref().and_then(|key| key.connection_id.clone());

    let result = user_token_service::request_device_code(
        &state.db,
        &state.encryption_keys,
        &user_id_str,
        &provider_id,
        target_org_user_id.as_deref(),
        &additional_scopes,
        scope_override.as_deref(),
        connection_id.as_deref(),
    )
    .await?;

    if let Some(key) = flow_key.as_ref()
        && matches!(
            key.status.as_str(),
            "failed" | "refresh_failed" | "expired" | "pending_auth"
        )
    {
        user_api_key_service::mark_provider_connection_pending(
            &state.db,
            effective_owner,
            &key.id,
            "oauth2",
        )
        .await?;
    }

    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "provider_device_code_initiated",
        Some(serde_json::json!({
            "provider_id": &provider_id,
            "additional_scope_count": additional_scopes.len(),
        })),
    );

    Ok(Json(DeviceCodeInitiateResponse {
        user_code: result.user_code,
        verification_uri: result.verification_uri,
        state: result.state,
        expires_in: result.expires_in,
        interval: result.interval,
    }))
}

/// POST /api/v1/providers/{provider_id}/connect/device-code/poll
///
/// RFC 8628 Step 3: Poll for token completion after user authenticates.
/// Returns status: "pending", "slow_down", "expired", "denied", or "complete".
///
/// Audit primary `user_id` is the affected token owner (`effective_user_id`);
/// org-targeted completions add `on_behalf_of` when the caller differs, matching OAuth callback events.
pub async fn poll_device_code(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(provider_id): Path<String>,
    Json(body): Json<DeviceCodePollRequest>,
) -> AppResult<Json<DeviceCodePollResponse>> {
    let user_id_str = auth_user.user_id.to_string();

    let result = user_token_service::poll_device_code(
        &state.db,
        &state.encryption_keys,
        &user_id_str,
        &provider_id,
        &body.state,
    )
    .await?;

    if result.status == "complete" {
        let effective_user_id = result.effective_user_id.as_deref().unwrap_or(&user_id_str);
        sync_provider_credentials_to_unified_keys(
            &state,
            effective_user_id,
            &provider_id,
            true,
            false,
        )
        .await?;
        let mut event_data = serde_json::json!({
            "provider_id": &provider_id,
            "token_type": "device_code",
        });
        if effective_user_id != user_id_str {
            event_data["on_behalf_of"] = serde_json::Value::String(effective_user_id.to_string());
        }
        audit_service::log_for_user(
            state.db.clone(),
            &auth_user,
            "provider_token_connected",
            Some(event_data),
        );
    }

    Ok(Json(DeviceCodePollResponse {
        status: result.status,
        interval: result.interval,
    }))
}

// --- Telegram Login Widget types & handlers ---

#[derive(Debug, Serialize)]
pub struct TelegramConnectConfigResponse {
    pub bot_username: String,
}

/// GET /api/v1/providers/{provider_id}/connect/telegram
///
/// Returns the Telegram bot username needed to render the Login Widget on the
/// frontend.
pub async fn get_telegram_connect_config(
    State(state): State<AppState>,
    _auth_user: AuthUser,
    Path(provider_id): Path<String>,
) -> AppResult<Json<TelegramConnectConfigResponse>> {
    let bot_username =
        user_token_service::get_telegram_connect_bot_username(&state.db, &provider_id).await?;

    Ok(Json(TelegramConnectConfigResponse { bot_username }))
}

/// POST /api/v1/providers/{provider_id}/connect/telegram/callback
///
/// Receives Telegram Login Widget data, verifies the HMAC-SHA256 signature,
/// and stores the verified identity as a `telegram_identity` token.
pub async fn telegram_callback(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(provider_id): Path<String>,
    Json(body): Json<crate::crypto::telegram::TelegramLoginData>,
) -> AppResult<Json<ConnectResponse>> {
    let user_id_str = auth_user.user_id.to_string();

    user_token_service::connect_telegram_widget(
        &state.db,
        &state.encryption_keys,
        &user_id_str,
        &provider_id,
        &body,
    )
    .await?;

    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "provider_token_connected",
        Some(serde_json::json!({
            "provider_id": &provider_id,
            "token_type": "telegram_identity",
            "telegram_user_id": body.id,
        })),
    );

    Ok(Json(ConnectResponse {
        status: "connected".to_string(),
        message: "Telegram identity verified and stored".to_string(),
    }))
}

/// Return a user-safe error message for redirects, matching the sanitization
/// applied by `AppError::into_response` for JSON errors. Internal/database
/// errors are replaced with a generic message so implementation details never
/// leak through URL query parameters.
fn safe_error_message(e: &AppError) -> String {
    match e {
        AppError::Internal(_) | AppError::DatabaseError(_) => {
            "An internal error occurred".to_string()
        }
        other => other.to_string(),
    }
}

fn mask_email(email: &str) -> String {
    let Some((local, domain)) = email.split_once('@') else {
        return "***".to_string();
    };
    let Some(first) = local.chars().next() else {
        return "***".to_string();
    };
    if domain.is_empty() {
        return "***".to_string();
    }

    format!("{first}***@{domain}")
}

fn safe_provider_error_message(error: &str, error_description: Option<&str>) -> String {
    let message = error_description.unwrap_or(error);
    safe_error_message(&AppError::BadRequest(message.to_string()))
}

/// RFC 6749 §4.1.2.1 error codes we recognize from provider callbacks.
/// Audit rows persist only this normalized code — `error` and
/// `error_description` are provider-controlled strings and must never be
/// stored raw (docs/ONE_CLICK_OAUTH_CONNECTORS_SPEC.md B6).
fn normalized_oauth_error_code(error: &str) -> &'static str {
    match error {
        "access_denied" => "access_denied",
        "invalid_request" => "invalid_request",
        "unauthorized_client" => "unauthorized_client",
        "unsupported_response_type" => "unsupported_response_type",
        "invalid_scope" => "invalid_scope",
        "server_error" => "server_error",
        "temporarily_unavailable" => "temporarily_unavailable",
        "invalid_client" => "invalid_client",
        "invalid_grant" => "invalid_grant",
        _ => "unrecognized",
    }
}

async fn sync_refreshed_credentials_to_unified_keys(
    state: &AppState,
    user_id: &str,
    provider_id: &str,
) -> AppResult<()> {
    user_api_key_service::sync_refreshed_provider_token_to_api_keys(
        &state.db,
        &state.encryption_keys,
        user_id,
        provider_id,
    )
    .await?;
    let db = state.db.clone();
    let enc = state.encryption_keys.clone();
    let ws = state.node_ws_manager.clone();
    let uid = user_id.to_string();
    let pid = provider_id.to_string();
    crate::services::shutdown::process().spawn(async move {
        credential_push_service::push_oauth_credential_to_nodes(&db, &enc, &ws, &uid, &pid).await;
    });
    Ok(())
}

async fn sync_provider_credentials_to_unified_keys(
    state: &AppState,
    user_id: &str,
    provider_id: &str,
    push_to_nodes: bool,
    fresh_authorization: bool,
) -> AppResult<()> {
    // NyxID#917: only the fresh-OAuth-callback path stamps
    // `last_authorized_at`. The manage-scopes wizard polls for this stamp to
    // advance as its completion signal; stamping on refresh / disconnect /
    // manual-credential sync would let the wizard falsely complete on flows
    // the user didn't initiate.
    if fresh_authorization {
        user_api_key_service::sync_provider_token_to_api_keys_after_authorization(
            &state.db,
            &state.encryption_keys,
            user_id,
            provider_id,
        )
        .await?;
    } else {
        user_api_key_service::sync_provider_token_to_api_keys(
            &state.db,
            &state.encryption_keys,
            user_id,
            provider_id,
        )
        .await?;
    }

    if push_to_nodes {
        let db = state.db.clone();
        let enc = state.encryption_keys.clone();
        let ws = state.node_ws_manager.clone();
        let uid = user_id.to_string();
        let pid = provider_id.to_string();
        crate::services::shutdown::process().spawn(async move {
            credential_push_service::push_oauth_credential_to_nodes(&db, &enc, &ws, &uid, &pid)
                .await;
        });
    }

    Ok(())
}

fn validate_redirect_path(path: &str) -> AppResult<()> {
    if path.is_empty() || !path.starts_with('/') || path.starts_with("//") {
        return Err(AppError::ValidationError(
            "redirect_path must be a frontend path beginning with '/'".to_string(),
        ));
    }
    if path.contains('\r') || path.contains('\n') {
        return Err(AppError::ValidationError(
            "redirect_path must not contain control characters".to_string(),
        ));
    }

    Ok(())
}

fn ensure_callback_user_matches_state(
    auth_user: Option<&AuthUser>,
    oauth_state_user_id: &str,
) -> AppResult<()> {
    if let Some(auth_user) = auth_user
        && auth_user.user_id.to_string() != oauth_state_user_id
    {
        return Err(AppError::BadRequest("Session mismatch".to_string()));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    mod image_consent;
    mod legacy_device_codes;
    mod session_recovery;

    use super::*;
    use crate::crypto::aes::EncryptionKeys;
    use crate::handlers::credential_record_fixtures::set_provider_client;
    use crate::models::audit_log::{AuditLog, COLLECTION_NAME as AUDIT_LOG};
    use crate::models::connect_link::{
        COLLECTION_NAME as CONNECT_LINKS, ConnectLink, ConnectLinkStatus,
    };
    use crate::models::oauth_state::{COLLECTION_NAME as OAUTH_STATES, OAuthState};
    use crate::models::org_membership::COLLECTION_NAME as ORG_MEMBERSHIPS;
    use crate::models::provider_config::{
        COLLECTION_NAME as PROVIDER_CONFIGS, ProviderConfig, RevocationConfig,
    };
    use crate::models::user::{COLLECTION_NAME as USERS, UserType};
    use crate::models::user_api_key::{COLLECTION_NAME as USER_API_KEYS, UserApiKey};
    use crate::models::user_endpoint::COLLECTION_NAME as USER_ENDPOINTS;
    use crate::models::user_provider_token::{
        COLLECTION_NAME as USER_PROVIDER_TOKENS, UserProviderToken,
    };
    use crate::models::user_service::COLLECTION_NAME as USER_SERVICES;
    use crate::mw::auth::AuthMethod;
    use crate::services::credential_record_service;
    use crate::test_utils::{
        connect_test_database, test_app_state, test_membership, test_user, test_user_endpoint,
        test_user_service,
    };
    use axum::http::header::LOCATION;
    use axum::response::IntoResponse;
    use chrono::{Duration, Utc};
    use mongodb::bson::doc;
    use uuid::Uuid;

    fn test_auth_user() -> AuthUser {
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
            api_key_purpose: crate::models::api_key::ApiKeyPurpose::General,
            rate_limit_per_second: None,
            rate_limit_burst: None,
            ip_address: None,
            user_agent: None,
        }
    }

    fn test_provider_config(provider_id: &str) -> ProviderConfig {
        let now = Utc::now();
        ProviderConfig {
            apex_profile: None,
            client_assertion: None,
            client_signing_key_encrypted: None,
            apex_api_key_encrypted: None,
            secret_context_versions: Default::default(),
            id: provider_id.to_string(),
            slug: "github".to_string(),
            name: "GitHub".to_string(),
            description: None,
            provider_type: "oauth2".to_string(),
            authorization_url: Some("https://github.com/login/oauth/authorize".to_string()),
            token_url: Some("https://github.com/login/oauth/access_token".to_string()),
            revocation_url: None,
            revocation: None,
            default_scopes: Some(vec!["read:user".to_string()]),
            client_id_encrypted: None,
            client_secret_encrypted: Some(vec![1, 2, 3]),
            supports_pkce: false,
            device_code_url: None,
            device_token_url: None,
            device_verification_url: None,
            hosted_callback_url: None,
            api_key_instructions: None,
            api_key_url: None,
            icon_url: None,
            documentation_url: None,
            is_active: true,
            credential_mode: "admin".to_string(),
            token_endpoint_auth_method: "client_secret_post".to_string(),
            token_request_encoding: None,
            oauth_request_headers: Default::default(),
            supports_oauth_scopes: true,
            extra_auth_params: None,
            device_code_format: "rfc8628".to_string(),
            client_id_param_name: None,
            authorization_nonce_required: false,
            requires_gateway_url: false,
            created_by: "system".to_string(),
            revocation_seed_version: 0,
            created_at: now,
            updated_at: now,
        }
    }

    async fn set_provider_tokens(
        keys: &EncryptionKeys,
        token: &mut UserProviderToken,
        access: &str,
        refresh: &str,
    ) {
        let (versions, access, refresh) = credential_record_service::oauth_token_fields(
            keys,
            &token.id,
            &token.user_id,
            Some(token),
            access,
            Some(refresh),
        )
        .await
        .unwrap();
        token.secret_context_versions = versions;
        token.access_token_encrypted = Some(access);
        token.refresh_token_encrypted = refresh;
    }

    fn test_provider_token(token_id: &str, user_id: &str, provider_id: &str) -> UserProviderToken {
        let now = Utc::now();
        UserProviderToken {
            secret_context_versions: Default::default(),
            id: token_id.to_string(),
            user_id: user_id.to_string(),
            provider_config_id: provider_id.to_string(),
            connection_id: None,
            credential_user_id: None,
            token_type: "oauth2".to_string(),
            access_token_encrypted: Some(vec![1, 2, 3]),
            refresh_token_encrypted: Some(vec![4, 5, 6]),
            token_scopes: Some("read:user".to_string()),
            expires_at: None,
            api_key_encrypted: None,
            status: "active".to_string(),
            state_version: 1,
            last_refreshed_at: None,
            last_used_at: None,
            error_message: None,
            label: None,
            metadata: None,
            gateway_url: None,
            created_at: now,
            updated_at: now,
        }
    }

    fn test_oauth_state(state_id: &str, user_id: &str, provider_id: &str) -> OAuthState {
        let now = Utc::now();
        OAuthState {
            image_consent: None,
            apex_issuing_app: None,
            apex_revision: None,
            launch_proof_hash: Some(crate::crypto::token::hash_token("test-launch-proof")),
            pending_callback: None,
            history_context: crate::services::service_history::context::current(),
            id: state_id.to_string(),
            user_id: user_id.to_string(),
            provider_config_id: provider_id.to_string(),
            code_verifier: None,
            device_code_encrypted: None,
            user_code_encrypted: None,
            poll_interval: None,
            last_polled_at: None,
            target_user_id: None,
            credential_user_id: None,
            redirect_path: None,
            app_return_uri: None,
            flow_kind: None,
            attempt_nonce: None,
            connection_id: None,
            connect_link_id: None,
            authorization_nonce: None,
            consumed: false,
            expires_at: now + Duration::minutes(10),
            created_at: now,
        }
    }

    fn test_pending_oauth_api_key(key_id: &str, user_id: &str, provider_id: &str) -> UserApiKey {
        let now = Utc::now();
        UserApiKey {
            secret_context_versions: Default::default(),
            oauth_app_observation: None,
            credential_source: None,
            id: key_id.to_string(),
            user_id: user_id.to_string(),
            label: "GitHub OAuth".to_string(),
            credential_type: "oauth2".to_string(),
            credential_encrypted: None,
            access_token_encrypted: None,
            refresh_token_encrypted: None,
            token_scopes: None,
            expires_at: None,
            provider_config_id: Some(provider_id.to_string()),
            connection_id: None,
            oauth_attempt_nonce: None,
            user_oauth_client_id_encrypted: None,
            user_oauth_client_secret_encrypted: None,
            status: "pending_auth".to_string(),
            last_used_at: None,
            last_authorized_at: None,
            error_message: None,
            source: Some("user_created".to_string()),
            source_id: None,
            credential_epoch: 1,
            created_at: now,
            updated_at: now,
        }
    }

    async fn get_api_key(db: &mongodb::Database, key_id: &str) -> UserApiKey {
        db.collection::<UserApiKey>(USER_API_KEYS)
            .find_one(mongodb::bson::doc! { "_id": key_id })
            .await
            .unwrap()
            .unwrap()
    }

    fn redirect_location(redirect: impl IntoResponse) -> String {
        let response = redirect.into_response();
        assert!(response.status().is_redirection());
        response
            .headers()
            .get(LOCATION)
            .expect("redirect location")
            .to_str()
            .expect("valid redirect location")
            .to_string()
    }

    fn redirect_query_param(location: &str, key: &str) -> Option<String> {
        url::Url::parse(location)
            .expect("valid redirect URL")
            .query_pairs()
            .find_map(|(name, value)| (name == key).then(|| value.into_owned()))
    }

    async fn wait_for_session_mismatch_audit(
        db: &mongodb::Database,
        browser_user_id: &str,
    ) -> Option<AuditLog> {
        for _ in 0..100 {
            let found = db
                .collection::<AuditLog>(AUDIT_LOG)
                .find_one(doc! {
                    "event_type": "provider_oauth_callback_failed",
                    "event_data.reason": "session_mismatch",
                    "event_data.browser_session_user_id": browser_user_id,
                })
                .await
                .expect("query audit log");
            if found.is_some() {
                return found;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        None
    }

    async fn spawn_oauth_token_server() -> (String, tokio::task::JoinHandle<()>) {
        let app = axum::Router::new().route(
            "/token",
            axum::routing::post(|| async {
                axum::Json(serde_json::json!({
                    "access_token": "test-access-token",
                    "refresh_token": "test-refresh-token",
                    "expires_in": 3600,
                    "scope": "read:user",
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}/token"), handle)
    }

    async fn spawn_device_code_server() -> (String, tokio::task::JoinHandle<()>) {
        let app = axum::Router::new().route(
            "/device",
            axum::routing::post(|| async {
                axum::Json(serde_json::json!({
                    "device_code": "test-device-code",
                    "user_code": "ABCD-EFGH",
                    "verification_uri": "https://provider.example/device",
                    "expires_in": 900,
                    "interval": 5,
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}/device"), handle)
    }

    async fn insert_failed_oauth_service(
        db: &mongodb::Database,
        user_id: &str,
        provider_id: &str,
    ) -> (String, String) {
        let endpoint_id = Uuid::new_v4().to_string();
        let key_id = Uuid::new_v4().to_string();
        let service_id = Uuid::new_v4().to_string();
        let connection_id = Uuid::new_v4().to_string();

        db.collection(USER_ENDPOINTS)
            .insert_one(crate::test_utils::test_user_endpoint(
                &endpoint_id,
                user_id,
                "Endpoint",
                "https://api.example.com",
                None,
                None,
            ))
            .await
            .unwrap();

        let mut key = test_pending_oauth_api_key(&key_id, user_id, provider_id);
        key.status = "failed".to_string();
        key.error_message = Some("previous failure".to_string());
        key.connection_id = Some(connection_id);
        db.collection::<UserApiKey>(USER_API_KEYS)
            .insert_one(key)
            .await
            .unwrap();

        let mut service = crate::test_utils::test_user_service(
            &service_id,
            user_id,
            "oauth-service",
            &endpoint_id,
            None,
            None,
        );
        service.api_key_id = Some(key_id.clone());
        service.auth_method = "oauth2".to_string();
        service.auth_key_name = "Authorization".to_string();
        db.collection(USER_SERVICES)
            .insert_one(service)
            .await
            .unwrap();

        (service_id, key_id)
    }

    #[test]
    fn callback_state_allows_missing_session_cookie() {
        assert!(ensure_callback_user_matches_state(None, "user-123").is_ok());
    }

    #[test]
    fn callback_state_accepts_matching_session_user() {
        let auth_user = test_auth_user();
        assert!(
            ensure_callback_user_matches_state(Some(&auth_user), &auth_user.user_id.to_string())
                .is_ok()
        );
    }

    #[test]
    fn callback_state_rejects_mismatched_session_user() {
        let auth_user = test_auth_user();
        let err = ensure_callback_user_matches_state(Some(&auth_user), "other-user")
            .expect_err("mismatched session should fail");

        assert!(matches!(err, AppError::BadRequest(message) if message == "Session mismatch"));
    }

    #[test]
    fn mask_email_masks_local_part() {
        assert_eq!(mask_email("alice@example.com"), "a***@example.com");
        assert_eq!(mask_email("not-an-email"), "***");
        assert_eq!(mask_email(""), "***");
        assert_eq!(mask_email("a@example.com"), "a***@example.com");
        assert_eq!(mask_email("a@b@c.com"), "a***@b@c.com");
    }

    #[test]
    fn user_token_response_serializes_telegram_metadata() {
        let mut metadata = HashMap::new();
        metadata.insert("telegram_user_id".to_string(), "12345".to_string());
        metadata.insert("first_name".to_string(), "Nyx".to_string());
        metadata.insert("username".to_string(), "nyx_user".to_string());
        metadata.insert(
            "photo_url".to_string(),
            "https://t.me/i/userpic/photo.jpg".to_string(),
        );

        let response = UserTokenResponse {
            provider_id: "provider-1".to_string(),
            provider_name: "Telegram".to_string(),
            provider_slug: "telegram".to_string(),
            provider_type: "telegram_widget".to_string(),
            status: "active".to_string(),
            label: None,
            gateway_url: None,
            expires_at: None,
            last_used_at: None,
            connected_at: "2026-01-01T00:00:00Z".to_string(),
            metadata: Some(metadata),
        };

        let json = serde_json::to_value(&response).expect("serialization");

        assert_eq!(json["provider_type"], "telegram_widget");
        assert_eq!(json["metadata"]["telegram_user_id"], "12345");
        assert_eq!(json["metadata"]["username"], "nyx_user");
        assert_eq!(
            json["metadata"]["photo_url"],
            "https://t.me/i/userpic/photo.jpg"
        );
        assert_eq!(json["metadata"]["first_name"], "Nyx");
    }

    #[test]
    fn user_token_response_omits_metadata_when_none() {
        let response = UserTokenResponse {
            provider_id: "provider-1".to_string(),
            provider_name: "GitHub".to_string(),
            provider_slug: "github".to_string(),
            provider_type: "oauth2".to_string(),
            status: "active".to_string(),
            label: None,
            gateway_url: None,
            expires_at: None,
            last_used_at: None,
            connected_at: "2026-01-01T00:00:00Z".to_string(),
            metadata: None,
        };

        let json = serde_json::to_value(&response).expect("serialization");

        assert!(json.get("metadata").is_none());
    }

    #[tokio::test]
    async fn provider_auth_flow_checks_exact_service_scope_and_never_falls_back_on_denial() {
        use crate::models::org_membership::{COLLECTION_NAME as MEMBERS, OrgMembership, OrgRole};
        use crate::models::user::User;
        let db = connect_test_database("casa_provider_scope")
            .await
            .expect("MongoDB required");
        let org = Uuid::new_v4().to_string();
        let actor = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_many([
                test_user(&org, UserType::Org),
                test_user(&actor, UserType::Person),
            ])
            .await
            .unwrap();
        let mut ids = Vec::new();
        let mut keys = Vec::new();
        for label in ["allowed", "hidden"] {
            let key = test_pending_oauth_api_key(&Uuid::new_v4().to_string(), &org, "provider");
            let mut service = crate::test_utils::test_user_service(
                &Uuid::new_v4().to_string(),
                &org,
                label,
                &Uuid::new_v4().to_string(),
                None,
                None,
            );
            service.api_key_id = Some(key.id.clone());
            ids.push(service.id.clone());
            keys.push(key.id.clone());
            db.collection::<crate::models::user_service::UserService>(
                crate::models::user_service::COLLECTION_NAME,
            )
            .insert_one(service)
            .await
            .unwrap();
            db.collection::<UserApiKey>(USER_API_KEYS)
                .insert_one(key)
                .await
                .unwrap();
        }
        db.collection::<OrgMembership>(MEMBERS)
            .insert_one(crate::test_utils::test_membership(
                &org,
                &actor,
                OrgRole::Admin,
                Some(vec![ids[0].clone()]),
            ))
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        assert_eq!(
            resolve_api_key_for_auth_flow(&state, &actor, &org, Some(&ids[0]))
                .await
                .unwrap()
                .unwrap()
                .id,
            keys[0]
        );
        for id in [&ids[1], &keys[1], &Uuid::new_v4().to_string()] {
            assert!(
                resolve_api_key_for_auth_flow(&state, &actor, &org, Some(id))
                    .await
                    .is_err()
            );
        }
        assert!(
            resolve_api_key_for_auth_flow(&state, &actor, &org, None)
                .await
                .is_err()
        );
        assert!(
            resolve_oauth_target_org(&state, &actor, Some(&org), true)
                .await
                .is_err()
        );
        assert_eq!(get_api_key(&db, &keys[1]).await.status, "pending_auth");
    }

    #[tokio::test]
    async fn list_my_tokens_accepts_target_org_id_for_admins() {
        let Some(db) = connect_test_database("provider_tokens_org_list").await else {
            eprintln!(
                "skipping provider token handler integration test: no local MongoDB available"
            );
            return;
        };
        let state = test_app_state(db.clone());
        let admin_id = Uuid::new_v4().to_string();
        let org_user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();
        let token_id = Uuid::new_v4().to_string();

        db.collection(USERS)
            .insert_one(test_user(&org_user_id, UserType::Org))
            .await
            .unwrap();
        db.collection(ORG_MEMBERSHIPS)
            .insert_one(test_membership(
                &org_user_id,
                &admin_id,
                crate::models::org_membership::OrgRole::Admin,
                None,
            ))
            .await
            .unwrap();
        db.collection(PROVIDER_CONFIGS)
            .insert_one(test_provider_config(&provider_id))
            .await
            .unwrap();
        db.collection(USER_PROVIDER_TOKENS)
            .insert_one(test_provider_token(&token_id, &org_user_id, &provider_id))
            .await
            .unwrap();

        let Json(response) = list_my_tokens(
            State(state),
            crate::test_utils::test_auth_user(&admin_id),
            Query(ProviderTokenTargetQuery {
                target_org_id: Some(org_user_id),
            }),
        )
        .await
        .unwrap();

        assert_eq!(response.tokens.len(), 1);
        assert_eq!(response.tokens[0].provider_id, provider_id);
        assert_eq!(response.tokens[0].provider_name, "GitHub");
    }

    #[tokio::test]
    async fn initiate_oauth_with_key_id_resets_failed_service_to_pending() {
        let Some(db) = connect_test_database("oauth_reconnect_resets_failed").await else {
            eprintln!(
                "skipping provider token handler integration test: no local MongoDB available"
            );
            return;
        };
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();

        let mut provider = test_provider_config(&provider_id);
        set_provider_client(
            &state.encryption_keys,
            &mut provider,
            "test-client-id",
            Some("test-client-secret"),
        )
        .await;
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(provider)
            .await
            .unwrap();
        let (service_id, key_id) = insert_failed_oauth_service(&db, &user_id, &provider_id).await;
        let before = get_api_key(&db, &key_id).await;
        let connection_id = before.connection_id.clone().expect("connection id");
        assert_eq!(before.status, "failed");

        let (_, Json(response)) = initiate_oauth_connect(
            State(state),
            crate::test_utils::test_auth_user(&user_id),
            Path(provider_id.clone()),
            Query(OAuthInitiateQuery {
                redirect_path: Some(format!("/keys/{service_id}")),
                key_id: Some(service_id.clone()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();

        crate::api_docs::contract_tests::check_json(
            "/api/v1/providers/{provider_id}/connect/oauth",
            "get",
            "200",
            &serde_json::to_value(&response).unwrap(),
        );
        assert!(response.attempt_nonce.is_none());
        let response_json = serde_json::to_value(&response).expect("serialize initiate response");
        assert!(
            !response_json
                .as_object()
                .unwrap()
                .contains_key("attempt_nonce")
        );

        let auth_url = url::Url::parse(&response.authorization_url).expect("authorization URL");
        let state_id = auth_url
            .query_pairs()
            .find_map(|(name, value)| (name == "state").then(|| value.into_owned()))
            .expect("state query param");
        let oauth_state = db
            .collection::<OAuthState>(OAUTH_STATES)
            .find_one(doc! { "_id": state_id })
            .await
            .unwrap()
            .expect("OAuthState");
        assert_eq!(
            oauth_state.connection_id.as_deref(),
            Some(connection_id.as_str())
        );
        assert_eq!(
            oauth_state.redirect_path.as_deref(),
            Some(format!("/keys/{service_id}").as_str())
        );
        assert!(oauth_state.flow_kind.is_none());
        assert!(oauth_state.attempt_nonce.is_none());

        let after = get_api_key(&db, &key_id).await;
        assert_eq!(after.status, "pending_auth");
        assert_eq!(after.credential_type, "oauth2");
        assert!(after.error_message.is_none());
        assert_eq!(after.connection_id.as_deref(), Some(connection_id.as_str()));
    }

    #[tokio::test]
    async fn initiate_oauth_chat_stores_and_returns_attempt_nonce() {
        let Some(db) = connect_test_database("oauth_chat_initiate_nonce").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();
        let mut provider = test_provider_config(&provider_id);
        set_provider_client(
            &state.encryption_keys,
            &mut provider,
            "test-client-id",
            Some("test-client-secret"),
        )
        .await;
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(provider)
            .await
            .unwrap();
        let (service_id, key_id) = insert_failed_oauth_service(&db, &user_id, &provider_id).await;

        let (_, Json(response)) = initiate_oauth_connect(
            State(state),
            crate::test_utils::test_auth_user(&user_id),
            Path(provider_id),
            Query(OAuthInitiateQuery {
                flow: Some("cc".to_string()),
                key_id: Some(service_id),
                ..Default::default()
            }),
        )
        .await
        .unwrap();

        let nonce = response.attempt_nonce.expect("chat attempt nonce");
        let auth_url = url::Url::parse(&response.authorization_url).unwrap();
        let state_id = auth_url
            .query_pairs()
            .find_map(|(key, value)| (key == "state").then(|| value.into_owned()))
            .expect("state param");
        assert_eq!(
            user_token_service::chat_attempt_nonce_from_state(&state_id),
            Some(nonce.as_str())
        );
        let oauth_state = db
            .collection::<OAuthState>(OAUTH_STATES)
            .find_one(doc! { "_id": state_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(oauth_state.flow_kind.as_deref(), Some("cc"));
        assert_eq!(oauth_state.attempt_nonce.as_deref(), Some(nonce.as_str()));
        let key = get_api_key(&db, &key_id).await;
        assert_eq!(key.status, "pending_auth");
        assert_eq!(key.oauth_attempt_nonce.as_deref(), Some(nonce.as_str()));
    }

    #[tokio::test]
    async fn initiate_oauth_rejects_unknown_flow_before_provider_lookup() {
        let Some(db) = connect_test_database("oauth_unknown_flow").await else {
            return;
        };
        let user_id = Uuid::new_v4().to_string();
        let err = initiate_oauth_connect(
            State(test_app_state(db)),
            crate::test_utils::test_auth_user(&user_id),
            Path(Uuid::new_v4().to_string()),
            Query(OAuthInitiateQuery {
                flow: Some("zz".to_string()),
                ..Default::default()
            }),
        )
        .await
        .expect_err("unknown flow must be rejected");
        assert!(
            matches!(err, AppError::ValidationError(message) if message == "unknown flow kind")
        );
    }

    #[tokio::test]
    async fn request_device_code_with_key_id_resets_failed_service_to_pending() {
        let Some(db) = connect_test_database("device_reconnect_resets_failed").await else {
            eprintln!(
                "skipping provider token handler integration test: no local MongoDB available"
            );
            return;
        };
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();
        let (device_url, server) = spawn_device_code_server().await;

        let mut provider = test_provider_config(&provider_id);
        provider.provider_type = "device_code".to_string();
        provider.authorization_url = None;
        provider.token_url = None;
        provider.device_code_url = Some(device_url);
        provider.device_verification_url = Some("https://provider.example/device".to_string());
        set_provider_client(
            &state.encryption_keys,
            &mut provider,
            "test-client-id",
            None,
        )
        .await;
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(provider)
            .await
            .unwrap();
        let (service_id, key_id) = insert_failed_oauth_service(&db, &user_id, &provider_id).await;
        let before = get_api_key(&db, &key_id).await;
        let connection_id = before.connection_id.clone().expect("connection id");

        let Json(response) = request_device_code(
            State(state),
            crate::test_utils::test_auth_user(&user_id),
            Path(provider_id),
            Query(DeviceCodeInitiateQuery {
                key_id: Some(service_id),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        server.abort();

        assert_eq!(response.user_code, "ABCD-EFGH");
        assert_eq!(response.verification_uri, "https://provider.example/device");
        let oauth_state = db
            .collection::<OAuthState>(OAUTH_STATES)
            .find_one(doc! { "_id": response.state })
            .await
            .unwrap()
            .expect("OAuthState");
        assert_eq!(
            oauth_state.connection_id.as_deref(),
            Some(connection_id.as_str())
        );

        let after = get_api_key(&db, &key_id).await;
        assert_eq!(after.status, "pending_auth");
        assert_eq!(after.credential_type, "oauth2");
        assert!(after.error_message.is_none());
        assert_eq!(after.connection_id.as_deref(), Some(connection_id.as_str()));
    }

    #[tokio::test]
    async fn generic_oauth_callback_denial_marks_placeholder_failed() {
        let Some(db) =
            connect_test_database("oauth_callback_denial_marks_placeholder_failed").await
        else {
            eprintln!(
                "skipping provider token handler integration test: no local MongoDB available"
            );
            return;
        };
        let state = test_app_state(db.clone());
        let expected_legacy_location = redirect_location(redirect_callback(
            state.config.frontend_url.trim_end_matches('/'),
            "error",
            Some(safe_provider_error_message("access_denied", None).as_str()),
        ));
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();
        let state_id = Uuid::new_v4().to_string();
        let key_id = Uuid::new_v4().to_string();

        db.collection::<OAuthState>(OAUTH_STATES)
            .insert_one(test_oauth_state(&state_id, &user_id, &provider_id))
            .await
            .unwrap();
        db.collection::<UserApiKey>(USER_API_KEYS)
            .insert_one(test_pending_oauth_api_key(&key_id, &user_id, &provider_id))
            .await
            .unwrap();

        let redirect = generic_oauth_callback_impl(
            state,
            None,
            GenericOAuthCallbackQuery {
                code: None,
                state: Some(state_id),
                error: Some("access_denied".to_string()),
                error_description: None,
            },
        )
        .await;

        let location = redirect_location(redirect);
        assert!(location.contains("/providers/callback"));
        assert_eq!(
            redirect_query_param(&location, "status").as_deref(),
            Some("error")
        );
        assert_eq!(
            redirect_query_param(&location, "message").as_deref(),
            Some(safe_provider_error_message("access_denied", None).as_str())
        );
        let api_key = get_api_key(&db, &key_id).await;
        assert_eq!(api_key.status, "failed");
        assert_eq!(
            api_key.error_message.as_deref(),
            Some(safe_provider_error_message("access_denied", None).as_str())
        );
        assert_eq!(location, expected_legacy_location);
    }

    #[tokio::test]
    async fn generic_oauth_callback_denial_chat_is_guarded_and_popup_routed() {
        let Some(db) = connect_test_database("oauth_callback_chat_denial").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let frontend_url = state.config.frontend_url.clone();
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();
        let nonce = Uuid::new_v4().to_string();
        let state_id = format!("{}{}", user_token_service::CHAT_CONNECT_STATE_PREFIX, nonce);
        let key_id = Uuid::new_v4().to_string();
        let connection_id = Uuid::new_v4().to_string();
        let mut oauth_state = test_oauth_state(&state_id, &user_id, &provider_id);
        oauth_state.flow_kind = Some(OAuthFlowKind::ChatConnect.as_wire().to_string());
        oauth_state.attempt_nonce = Some(nonce.clone());
        oauth_state.connection_id = Some(connection_id.clone());
        let mut key = test_pending_oauth_api_key(&key_id, &user_id, &provider_id);
        key.connection_id = Some(connection_id);
        key.oauth_attempt_nonce = Some(nonce.clone());
        db.collection::<OAuthState>(OAUTH_STATES)
            .insert_one(oauth_state)
            .await
            .unwrap();
        db.collection::<UserApiKey>(USER_API_KEYS)
            .insert_one(key)
            .await
            .unwrap();

        let location = redirect_location(
            generic_oauth_callback_impl(
                state,
                None,
                GenericOAuthCallbackQuery {
                    code: None,
                    state: Some(state_id),
                    error: Some("access_denied".to_string()),
                    error_description: Some("provider-controlled text".to_string()),
                },
            )
            .await,
        );

        assert!(location.starts_with(&format!(
            "{}/oauth-complete?",
            frontend_url.trim_end_matches('/')
        )));
        assert_eq!(
            redirect_query_param(&location, "status").as_deref(),
            Some("error")
        );
        assert_eq!(
            redirect_query_param(&location, "flow").as_deref(),
            Some("cc")
        );
        assert_eq!(
            redirect_query_param(&location, "code").as_deref(),
            Some("access_denied")
        );
        assert_eq!(
            redirect_query_param(&location, "nonce").as_deref(),
            Some(nonce.as_str())
        );
        assert!(redirect_query_param(&location, "message").is_none());
        assert_eq!(get_api_key(&db, &key_id).await.status, "failed");
    }

    #[tokio::test]
    async fn generic_oauth_callback_missing_code_chat_needs_no_state_row() {
        let Some(db) = connect_test_database("oauth_callback_chat_missing_code").await else {
            return;
        };
        let nonce = Uuid::new_v4().to_string();
        let location = redirect_location(
            generic_oauth_callback_impl(
                test_app_state(db),
                None,
                GenericOAuthCallbackQuery {
                    code: None,
                    state: Some(format!(
                        "{}{}",
                        user_token_service::CHAT_CONNECT_STATE_PREFIX,
                        nonce
                    )),
                    error: None,
                    error_description: None,
                },
            )
            .await,
        );
        assert_eq!(
            redirect_query_param(&location, "flow").as_deref(),
            Some("cc")
        );
        assert_eq!(
            redirect_query_param(&location, "code").as_deref(),
            Some("provider_error")
        );
        assert_eq!(
            redirect_query_param(&location, "nonce").as_deref(),
            Some(nonce.as_str())
        );
    }

    #[tokio::test]
    async fn generic_oauth_callback_denial_chat_with_reaped_state_stays_popup_routed() {
        let Some(db) = connect_test_database("oauth_callback_chat_denial_reaped_state").await
        else {
            return;
        };
        let frontend_url = test_app_state(db.clone()).config.frontend_url.clone();
        let nonce = Uuid::new_v4().to_string();
        let state_id = format!("{}{}", user_token_service::CHAT_CONNECT_STATE_PREFIX, nonce);
        assert!(
            db.collection::<OAuthState>(OAUTH_STATES)
                .find_one(doc! { "_id": &state_id })
                .await
                .unwrap()
                .is_none()
        );

        let location = redirect_location(
            generic_oauth_callback_impl(
                test_app_state(db),
                None,
                GenericOAuthCallbackQuery {
                    code: None,
                    state: Some(state_id),
                    error: Some("access_denied".to_string()),
                    error_description: None,
                },
            )
            .await,
        );

        assert!(location.starts_with(&format!(
            "{}/oauth-complete?",
            frontend_url.trim_end_matches('/')
        )));
        assert_eq!(
            redirect_query_param(&location, "status").as_deref(),
            Some("error")
        );
        assert_eq!(
            redirect_query_param(&location, "flow").as_deref(),
            Some("cc")
        );
        assert_eq!(
            redirect_query_param(&location, "code").as_deref(),
            Some("access_denied")
        );
        assert_eq!(
            redirect_query_param(&location, "nonce").as_deref(),
            Some(nonce.as_str())
        );
        assert!(!location.contains("/providers/callback"));
    }

    #[test]
    fn completion_page_flow_covers_chat_and_cli_wizard_only() {
        let mut oauth_state = test_oauth_state("state", "user", "provider");
        assert_eq!(completion_page_flow(&oauth_state), None);
        for (token, expected) in [
            ("cc", Some(OAuthFlowKind::ChatConnect)),
            ("wz", Some(OAuthFlowKind::WizardConnect)),
            ("kc", None),
            ("pc", None),
            ("sa", None),
            ("sl", None),
            ("unknown", None),
        ] {
            oauth_state.flow_kind = Some(token.to_string());
            assert_eq!(completion_page_flow(&oauth_state), expected, "{token}");
        }
    }

    #[tokio::test]
    async fn generic_oauth_callback_denial_cli_wizard_lands_on_completion_page() {
        let Some(db) = connect_test_database("oauth_callback_cli_wizard_denial").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let frontend_url = state.config.frontend_url.clone();
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();
        let state_id = Uuid::new_v4().to_string();
        let key_id = Uuid::new_v4().to_string();
        let mut oauth_state = test_oauth_state(&state_id, &user_id, &provider_id);
        oauth_state.flow_kind = Some(OAuthFlowKind::WizardConnect.as_wire().to_string());
        oauth_state.redirect_path = Some(format!("/keys/{key_id}"));
        db.collection::<OAuthState>(OAUTH_STATES)
            .insert_one(oauth_state)
            .await
            .unwrap();
        db.collection::<UserApiKey>(USER_API_KEYS)
            .insert_one(test_pending_oauth_api_key(&key_id, &user_id, &provider_id))
            .await
            .unwrap();

        let location = redirect_location(
            generic_oauth_callback_impl(
                state,
                None,
                GenericOAuthCallbackQuery {
                    code: None,
                    state: Some(state_id),
                    error: Some("access_denied".to_string()),
                    error_description: Some("provider-controlled text".to_string()),
                },
            )
            .await,
        );

        assert!(location.starts_with(&format!(
            "{}/oauth-complete?",
            frontend_url.trim_end_matches('/')
        )));
        assert_eq!(
            redirect_query_param(&location, "status").as_deref(),
            Some("error")
        );
        assert_eq!(
            redirect_query_param(&location, "flow").as_deref(),
            Some("wz")
        );
        assert_eq!(
            redirect_query_param(&location, "code").as_deref(),
            Some("access_denied")
        );
        assert!(redirect_query_param(&location, "nonce").is_none());
        assert!(redirect_query_param(&location, "message").is_none());
        assert!(!location.contains("/keys/"));
        // The CLI reads the failure from the placeholder, not the browser.
        let api_key = get_api_key(&db, &key_id).await;
        assert_eq!(api_key.status, "failed");
        assert_eq!(
            api_key.error_message.as_deref(),
            Some(
                safe_provider_error_message("access_denied", Some("provider-controlled text"))
                    .as_str()
            )
        );
    }

    #[tokio::test]
    async fn generic_oauth_callback_session_mismatch_cli_wizard_lands_on_completion_page() {
        let Some(db) = connect_test_database("oauth_callback_cli_wizard_session_mismatch").await
        else {
            return;
        };
        let state = test_app_state(db.clone());
        let frontend_url = state.config.frontend_url.clone();
        let cli_user_id = Uuid::new_v4().to_string();
        let browser_user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();
        let state_id = Uuid::new_v4().to_string();
        let key_id = Uuid::new_v4().to_string();
        let mut oauth_state = test_oauth_state(&state_id, &cli_user_id, &provider_id);
        oauth_state.flow_kind = Some(OAuthFlowKind::WizardConnect.as_wire().to_string());
        oauth_state.redirect_path = Some(format!("/keys/{key_id}"));
        db.collection::<OAuthState>(OAUTH_STATES)
            .insert_one(oauth_state)
            .await
            .unwrap();
        db.collection::<UserApiKey>(USER_API_KEYS)
            .insert_one(test_pending_oauth_api_key(
                &key_id,
                &cli_user_id,
                &provider_id,
            ))
            .await
            .unwrap();
        let mut auth_user = test_auth_user();
        auth_user.user_id = Uuid::parse_str(&browser_user_id).unwrap();

        let location = redirect_location(
            generic_oauth_callback_impl(
                state,
                Some(auth_user),
                GenericOAuthCallbackQuery {
                    code: Some("oauth-code".to_string()),
                    state: Some(state_id),
                    error: None,
                    error_description: None,
                },
            )
            .await,
        );

        assert!(location.starts_with(&format!(
            "{}/oauth-complete?",
            frontend_url.trim_end_matches('/')
        )));
        assert_eq!(
            redirect_query_param(&location, "flow").as_deref(),
            Some("wz")
        );
        assert_eq!(
            redirect_query_param(&location, "code").as_deref(),
            Some("session_mismatch")
        );
        assert!(redirect_query_param(&location, "message").is_none());
        let api_key = get_api_key(&db, &key_id).await;
        assert_eq!(api_key.status, "failed");
        assert!(
            api_key
                .error_message
                .as_deref()
                .is_some_and(|msg| msg.starts_with("This OAuth flow was started by"))
        );
    }

    #[tokio::test]
    async fn generic_oauth_callback_denial_preserves_custom_return_path() {
        let Some(db) = connect_test_database("oauth_callback_denial_custom_return").await else {
            return;
        };
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();
        let state_id = Uuid::new_v4().to_string();
        let link_id = Uuid::new_v4().to_string();
        let mut oauth_state = test_oauth_state(&state_id, &user_id, &provider_id);
        oauth_state.redirect_path = Some(format!("/connect/return/{link_id}"));
        oauth_state.connect_link_id = Some(link_id.clone());
        db.collection::<OAuthState>(OAUTH_STATES)
            .insert_one(oauth_state)
            .await
            .unwrap();
        let now = Utc::now();
        db.collection::<ConnectLink>(CONNECT_LINKS)
            .insert_one(ConnectLink {
                handover: None,
                handover_invitation: None,
                custom: None,
                assistant_intent_locked: false,
                scopes: Vec::new(),
                id: link_id.clone(),
                user_id: user_id.clone(),
                service_slug: "provider-service".to_string(),
                use_platform_key: None,
                service_id: Uuid::new_v4().to_string(),
                label: None,
                endpoint_url: None,
                requested_by: None,
                requesting_app_id: None,
                requesting_app_name: None,
                token_hash: "ab".repeat(32),
                status: ConnectLinkStatus::Pending,
                callback_url: None,
                created_at: now,
                completed_at: None,
                expires_at: now + Duration::minutes(15),
                completed_user_service_id: None,
                completion_claim_id: None,
                completion_claim_at: None,
                last_error: None,
                last_error_at: None,
                webhook_event_reserved_at: None,
                webhook_event_id: None,
                webhook_event_status: None,
                webhook_event_attempts: 0,
                webhook_event_delivered_at: None,
            })
            .await
            .expect("insert connect link");

        let redirect = generic_oauth_callback_impl(
            state,
            None,
            GenericOAuthCallbackQuery {
                code: None,
                state: Some(state_id),
                error: Some("access_denied".to_string()),
                error_description: None,
            },
        )
        .await;

        let location = redirect_location(redirect);
        assert!(location.contains(&format!("/connect/return/{link_id}")));
        assert_eq!(
            redirect_query_param(&location, "provider_status").as_deref(),
            Some("error")
        );
        let link = db
            .collection::<ConnectLink>(CONNECT_LINKS)
            .find_one(doc! { "_id": &link_id })
            .await
            .expect("read connect link")
            .expect("connect link remains");
        assert_eq!(link.status, ConnectLinkStatus::Pending);
        assert_eq!(link.last_error.as_deref(), Some("provider_access_denied"));
        assert!(link.last_error_at.is_some());
    }

    #[tokio::test]
    async fn generic_oauth_callback_session_mismatch_marks_placeholder_failed() {
        let Some(db) =
            connect_test_database("oauth_callback_session_mismatch_marks_placeholder_failed").await
        else {
            eprintln!(
                "skipping provider token handler integration test: no local MongoDB available"
            );
            return;
        };
        let state = test_app_state(db.clone());
        let cli_user_id = Uuid::new_v4().to_string();
        let browser_user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();
        let state_id = Uuid::new_v4().to_string();
        let key_id = Uuid::new_v4().to_string();

        let mut cli_user = test_user(&cli_user_id, UserType::Person);
        cli_user.email = "alice@example.com".to_string();
        let mut browser_user = test_user(&browser_user_id, UserType::Person);
        browser_user.email = "bob@example.com".to_string();

        db.collection(USERS).insert_one(cli_user).await.unwrap();
        db.collection(USERS).insert_one(browser_user).await.unwrap();
        db.collection::<OAuthState>(OAUTH_STATES)
            .insert_one(test_oauth_state(&state_id, &cli_user_id, &provider_id))
            .await
            .unwrap();
        db.collection::<UserApiKey>(USER_API_KEYS)
            .insert_one(test_pending_oauth_api_key(
                &key_id,
                &cli_user_id,
                &provider_id,
            ))
            .await
            .unwrap();

        let mut auth_user = test_auth_user();
        auth_user.user_id = Uuid::parse_str(&browser_user_id).unwrap();

        let redirect = generic_oauth_callback_impl(
            state,
            Some(auth_user),
            GenericOAuthCallbackQuery {
                code: Some("oauth-code".to_string()),
                state: Some(state_id),
                error: None,
                error_description: None,
            },
        )
        .await;

        let location = redirect_location(redirect);
        assert_eq!(
            redirect_query_param(&location, "status").as_deref(),
            Some("error")
        );
        let message = redirect_query_param(&location, "message").expect("message query param");
        assert!(message.starts_with("This OAuth flow was started by"));
        assert!(message.contains("a***@example.com"));
        assert!(message.contains("b***@example.com"));

        let api_key = get_api_key(&db, &key_id).await;
        assert_eq!(api_key.status, "failed");
        assert!(
            api_key
                .error_message
                .as_deref()
                .is_some_and(|msg| !msg.is_empty())
        );

        let audit = wait_for_session_mismatch_audit(&db, &browser_user_id)
            .await
            .expect("session mismatch audit log");
        assert_eq!(audit.user_id.as_deref(), Some(cli_user_id.as_str()));
        assert_eq!(audit.event_type, "provider_oauth_callback_failed");
        let event_data = audit.event_data.expect("audit event data");
        assert_eq!(
            event_data.get("reason").and_then(|v| v.as_str()),
            Some("session_mismatch")
        );
        assert_eq!(
            event_data.get("error").and_then(|v| v.as_str()),
            Some("session mismatch")
        );
        assert_eq!(
            event_data
                .get("browser_session_user_id")
                .and_then(|v| v.as_str()),
            Some(browser_user_id.as_str())
        );
    }

    #[tokio::test]
    async fn generic_oauth_callback_session_mismatch_soft_miss_uses_fallback_message() {
        let Some(db) = connect_test_database("oauth_callback_session_mismatch_soft_miss").await
        else {
            eprintln!(
                "skipping provider token handler integration test: no local MongoDB available"
            );
            return;
        };
        let state = test_app_state(db.clone());
        let cli_user_id = Uuid::new_v4().to_string();
        let browser_user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();
        let state_id = Uuid::new_v4().to_string();
        let key_id = Uuid::new_v4().to_string();

        let mut cli_user = test_user(&cli_user_id, UserType::Person);
        cli_user.email = "alice@example.com".to_string();

        db.collection(USERS).insert_one(cli_user).await.unwrap();
        db.collection::<OAuthState>(OAUTH_STATES)
            .insert_one(test_oauth_state(&state_id, &cli_user_id, &provider_id))
            .await
            .unwrap();
        db.collection::<UserApiKey>(USER_API_KEYS)
            .insert_one(test_pending_oauth_api_key(
                &key_id,
                &cli_user_id,
                &provider_id,
            ))
            .await
            .unwrap();

        let mut auth_user = test_auth_user();
        auth_user.user_id = Uuid::parse_str(&browser_user_id).unwrap();

        let redirect = generic_oauth_callback_impl(
            state,
            Some(auth_user),
            GenericOAuthCallbackQuery {
                code: Some("oauth-code".to_string()),
                state: Some(state_id),
                error: None,
                error_description: None,
            },
        )
        .await;

        let location = redirect_location(redirect);
        assert_eq!(
            redirect_query_param(&location, "status").as_deref(),
            Some("error")
        );
        assert_eq!(
            redirect_query_param(&location, "message").as_deref(),
            Some(
                "This OAuth flow was started by a different NyxID account. Sign out of NyxID in this browser (or switch to the CLI account) and retry."
            )
        );

        let api_key = get_api_key(&db, &key_id).await;
        assert_eq!(api_key.status, "failed");
        assert!(
            api_key
                .error_message
                .as_deref()
                .is_some_and(|msg| !msg.is_empty())
        );
    }

    #[tokio::test]
    async fn generic_oauth_callback_sync_failure_marks_placeholder_failed() {
        let Some(db) =
            connect_test_database("oauth_callback_sync_failure_marks_placeholder_failed").await
        else {
            eprintln!(
                "skipping provider token handler integration test: no local MongoDB available"
            );
            return;
        };
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();
        let state_id = Uuid::new_v4().to_string();
        let key_id = Uuid::new_v4().to_string();
        let (token_url, token_server) = spawn_oauth_token_server().await;

        let mut provider = test_provider_config(&provider_id);
        provider.token_url = Some(token_url);
        set_provider_client(
            &state.encryption_keys,
            &mut provider,
            "test-client-id",
            Some("test-client-secret"),
        )
        .await;

        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(provider)
            .await
            .unwrap();
        db.collection::<OAuthState>(OAUTH_STATES)
            .insert_one(test_oauth_state(&state_id, &user_id, &provider_id))
            .await
            .unwrap();
        db.collection::<UserApiKey>(USER_API_KEYS)
            .insert_one(test_pending_oauth_api_key(&key_id, &user_id, &provider_id))
            .await
            .unwrap();
        // Simulate a production MongoDB write rejection during sync:
        // token exchange succeeds, then the UserApiKey active-state update fails.
        db.run_command(mongodb::bson::doc! {
            "collMod": USER_API_KEYS,
            "validator": { "status": { "$ne": "active" } },
            "validationLevel": "strict",
            "validationAction": "error",
        })
        .await
        .unwrap();

        let redirect = generic_oauth_callback_impl(
            state,
            None,
            GenericOAuthCallbackQuery {
                code: Some("oauth-code".to_string()),
                state: Some(state_id),
                error: None,
                error_description: None,
            },
        )
        .await;
        token_server.abort();

        let location = redirect_location(redirect);
        assert_eq!(
            redirect_query_param(&location, "status").as_deref(),
            Some("error")
        );
        assert_eq!(
            redirect_query_param(&location, "message").as_deref(),
            Some("An internal error occurred")
        );
        let api_key = get_api_key(&db, &key_id).await;
        assert_eq!(api_key.status, "failed");
        assert_eq!(
            api_key.error_message.as_deref(),
            Some("An internal error occurred")
        );
    }

    #[test]
    fn validate_redirect_path_rejects_empty() {
        assert!(validate_redirect_path("").is_err());
    }

    #[test]
    fn validate_redirect_path_rejects_double_slash() {
        assert!(validate_redirect_path("//evil.com").is_err());
    }

    #[test]
    fn validate_redirect_path_rejects_control_chars() {
        assert!(validate_redirect_path("/path\r\ninjection").is_err());
    }

    #[test]
    fn validate_redirect_path_accepts_valid_path() {
        assert!(validate_redirect_path("/keys/detail?tab=settings").is_ok());
    }

    #[tokio::test]
    async fn list_my_tokens_returns_empty_when_no_tokens() {
        let Some(db) = connect_test_database("user_tokens_ext_list_empty").await else {
            eprintln!(
                "skipping provider token handler integration test: no local MongoDB available"
            );
            return;
        };
        let state = test_app_state(db);
        let actor_id = Uuid::new_v4().to_string();

        let Json(response) = list_my_tokens(
            State(state),
            crate::test_utils::test_auth_user(&actor_id),
            Query(ProviderTokenTargetQuery {
                target_org_id: None,
            }),
        )
        .await
        .unwrap();

        assert!(response.tokens.is_empty());
    }

    #[tokio::test]
    async fn connect_api_key_rejects_empty_key() {
        let Some(db) = connect_test_database("user_tokens_ext_connect_empty").await else {
            eprintln!(
                "skipping provider token handler integration test: no local MongoDB available"
            );
            return;
        };
        let state = test_app_state(db);
        let provider_id = Uuid::new_v4().to_string();

        let err = connect_api_key(
            State(state),
            crate::test_utils::test_auth_user(&Uuid::new_v4().to_string()),
            Path(provider_id),
            Json(ConnectApiKeyRequest {
                api_key: String::new(),
                label: None,
                gateway_url: None,
            }),
        )
        .await
        .expect_err("should reject empty key");

        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn connect_api_key_rejects_oversized_key() {
        let Some(db) = connect_test_database("user_tokens_ext_connect_long").await else {
            eprintln!(
                "skipping provider token handler integration test: no local MongoDB available"
            );
            return;
        };
        let state = test_app_state(db);
        let provider_id = Uuid::new_v4().to_string();

        let err = connect_api_key(
            State(state),
            crate::test_utils::test_auth_user(&Uuid::new_v4().to_string()),
            Path(provider_id),
            Json(ConnectApiKeyRequest {
                api_key: "x".repeat(4097),
                label: None,
                gateway_url: None,
            }),
        )
        .await
        .expect_err("should reject oversized key");

        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn connect_api_key_rejects_empty_gateway_url() {
        let Some(db) = connect_test_database("user_tokens_ext_connect_empty_gw").await else {
            eprintln!(
                "skipping provider token handler integration test: no local MongoDB available"
            );
            return;
        };
        let state = test_app_state(db);
        let provider_id = Uuid::new_v4().to_string();

        let err = connect_api_key(
            State(state),
            crate::test_utils::test_auth_user(&Uuid::new_v4().to_string()),
            Path(provider_id),
            Json(ConnectApiKeyRequest {
                api_key: "valid-key".to_string(),
                label: None,
                gateway_url: Some(String::new()),
            }),
        )
        .await
        .expect_err("should reject empty gateway_url");

        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn disconnect_provider_rejects_org_member() {
        let Some(db) = connect_test_database("user_tokens_ext_disconnect_member").await else {
            eprintln!(
                "skipping provider token handler integration test: no local MongoDB available"
            );
            return;
        };
        let state = test_app_state(db.clone());
        let member_id = Uuid::new_v4().to_string();
        let org_id = Uuid::new_v4().to_string();

        db.collection(USERS)
            .insert_one(test_user(&org_id, UserType::Org))
            .await
            .unwrap();
        db.collection(ORG_MEMBERSHIPS)
            .insert_one(test_membership(
                &org_id,
                &member_id,
                crate::models::org_membership::OrgRole::Member,
                None,
            ))
            .await
            .unwrap();

        let err = disconnect_provider(
            State(state),
            crate::test_utils::test_auth_user(&member_id),
            TelemetryContext::default(),
            Path(Uuid::new_v4().to_string()),
            Query(DisconnectProviderQuery {
                target_org_id: Some(org_id),
                ..Default::default()
            }),
        )
        .await
        .expect_err("member should not disconnect org tokens");

        assert!(matches!(err, AppError::OrgRoleInsufficient(_)));
    }

    #[tokio::test]
    async fn disconnect_provider_uses_grant_cascade_contract() {
        let Some(db) = connect_test_database("user_tokens_disconnect_cascade").await else {
            return;
        };
        let auth_user = test_auth_user();
        let user_id = auth_user.user_id.to_string();
        let provider_id = Uuid::new_v4().to_string();
        let token_id = Uuid::new_v4().to_string();
        let key_id = Uuid::new_v4().to_string();
        let service_id = Uuid::new_v4().to_string();
        let endpoint_id = Uuid::new_v4().to_string();
        let state = test_app_state(db.clone());
        let remote = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("DELETE"))
            .and(wiremock::matchers::path("/applications/test-app/grant"))
            .respond_with(wiremock::ResponseTemplate::new(204))
            .expect(1)
            .mount(&remote)
            .await;
        let mut provider = test_provider_config(&provider_id);
        set_provider_client(
            &state.encryption_keys,
            &mut provider,
            "test-app",
            Some("test-secret"),
        )
        .await;
        provider.revocation = Some(RevocationConfig {
            effect_scope: None,
            request_encoding: "form".to_string(),
            style: "github".to_string(),
            url: format!("{}/applications", remote.uri()),
            auth: "basic".to_string(),
            revokes_grant: true,
        });
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(provider)
            .await
            .unwrap();
        let mut token = test_provider_token(&token_id, &user_id, &provider_id);
        set_provider_tokens(
            &state.encryption_keys,
            &mut token,
            "provider-access",
            "provider-refresh",
        )
        .await;
        db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .insert_one(token)
            .await
            .unwrap();
        let mut key = test_pending_oauth_api_key(&key_id, &user_id, &provider_id);
        key.status = "active".to_string();
        key.connection_id = Some(Uuid::new_v4().to_string());
        key.credential_source = Some("platform".to_string());
        db.collection::<UserApiKey>(USER_API_KEYS)
            .insert_one(key)
            .await
            .unwrap();
        db.collection::<crate::models::user_endpoint::UserEndpoint>(USER_ENDPOINTS)
            .insert_one(test_user_endpoint(
                &endpoint_id,
                &user_id,
                "GitHub",
                "https://api.github.com",
                None,
                None,
            ))
            .await
            .unwrap();
        let mut service =
            test_user_service(&service_id, &user_id, "github", &endpoint_id, None, None);
        service.api_key_id = Some(key_id.clone());
        service.auth_method = "bearer".to_string();
        db.collection::<crate::models::user_service::UserService>(USER_SERVICES)
            .insert_one(service)
            .await
            .unwrap();
        let err = disconnect_provider(
            State(state.clone()),
            auth_user.clone(),
            TelemetryContext::default(),
            Path(provider_id.clone()),
            Query(DisconnectProviderQuery::default()),
        )
        .await
        .expect_err("legacy provider disconnect must require cascade confirmation");
        assert!(matches!(err, AppError::GrantCascadeConfirmationRequired(_)));
        assert!(
            db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
                .find_one(doc! { "_id": &token_id, "status": "active" })
                .await
                .unwrap()
                .is_some()
        );

        let Json(response) = disconnect_provider(
            State(state.clone()),
            auth_user,
            TelemetryContext::default(),
            Path(provider_id),
            Query(DisconnectProviderQuery {
                target_org_id: None,
                cascade_grant: Some(true),
                grant_scope: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(response.status, "disconnected");
        assert!(response.upstream_revocation_scheduled);
        let effects = crate::services::personal_erasure_service::provider::EFFECTS;
        for _ in 0..100 {
            crate::services::personal_erasure_service::provider::drain_one(
                &db,
                &state.encryption_keys,
            )
            .await
            .unwrap();
            if db
                .collection::<bson::Document>(effects)
                .count_documents(doc! {
                    "user_id":&user_id,"kind":"oauth_disconnect","status":"complete"
                })
                .await
                .unwrap()
                == 1
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(
            db.collection::<bson::Document>(effects)
                .count_documents(doc! {
                    "user_id":&user_id,"kind":"oauth_disconnect","status":"complete",
                    "capability_encrypted":{"$exists":false}
                })
                .await
                .unwrap(),
            1
        );
        assert_eq!(remote.received_requests().await.unwrap().len(), 1);
        remote.verify().await;
        assert!(
            db.collection::<UserApiKey>(USER_API_KEYS)
                .find_one(doc! { "_id": key_id })
                .await
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn safe_error_message_hides_internal_details() {
        let internal = safe_error_message(&AppError::Internal("db crash".to_string()));
        assert_eq!(internal, "An internal error occurred");
    }

    #[test]
    fn safe_error_message_passes_through_user_errors() {
        let msg = safe_error_message(&AppError::BadRequest("bad input".to_string()));
        assert!(msg.contains("bad input"));
    }

    #[tokio::test]
    async fn generic_oauth_callback_denial_without_state_redirects_only() {
        let Some(db) = connect_test_database("oauth_callback_denial_without_state").await else {
            eprintln!(
                "skipping provider token handler integration test: no local MongoDB available"
            );
            return;
        };
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();
        let key_id = Uuid::new_v4().to_string();

        db.collection::<UserApiKey>(USER_API_KEYS)
            .insert_one(test_pending_oauth_api_key(&key_id, &user_id, &provider_id))
            .await
            .unwrap();

        let redirect = generic_oauth_callback_impl(
            state,
            None,
            GenericOAuthCallbackQuery {
                code: None,
                state: None,
                error: Some("access_denied".to_string()),
                error_description: None,
            },
        )
        .await;

        let location = redirect_location(redirect);
        assert_eq!(
            redirect_query_param(&location, "status").as_deref(),
            Some("error")
        );
        assert_eq!(
            redirect_query_param(&location, "message").as_deref(),
            Some(safe_provider_error_message("access_denied", None).as_str())
        );
        assert_eq!(get_api_key(&db, &key_id).await.status, "pending_auth");
    }

    #[tokio::test]
    async fn generic_oauth_callback_denial_with_invalid_state_redirects_only() {
        let Some(db) = connect_test_database("oauth_callback_denial_invalid_state").await else {
            eprintln!(
                "skipping provider token handler integration test: no local MongoDB available"
            );
            return;
        };
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();
        let key_id = Uuid::new_v4().to_string();

        db.collection::<UserApiKey>(USER_API_KEYS)
            .insert_one(test_pending_oauth_api_key(&key_id, &user_id, &provider_id))
            .await
            .unwrap();

        let redirect = generic_oauth_callback_impl(
            state,
            None,
            GenericOAuthCallbackQuery {
                code: None,
                state: Some("bogus-state".to_string()),
                error: Some("access_denied".to_string()),
                error_description: None,
            },
        )
        .await;

        let location = redirect_location(redirect);
        assert_eq!(
            redirect_query_param(&location, "status").as_deref(),
            Some("error")
        );
        assert_eq!(
            redirect_query_param(&location, "message").as_deref(),
            Some(safe_provider_error_message("access_denied", None).as_str())
        );
        assert_eq!(get_api_key(&db, &key_id).await.status, "pending_auth");
    }
    #[tokio::test]
    async fn service_history_get_oauth_initiation_and_callbacks_preserve_normal_and_admin_actor() {
        use crate::models::service_change_event::ServiceChangeEvent;
        use crate::services::{role_service, service_account_service};
        use axum::{
            body::{Body, to_bytes},
            http::{Request, StatusCode},
        };
        use futures::TryStreamExt;
        use tower::ServiceExt;
        let db = crate::test_utils::connect_transaction_test_database("history_get_oauth").await;
        role_service::seed_system_roles(&db).await.unwrap();
        let state = test_app_state(db.clone());
        let actor = Uuid::new_v4();
        let mut user = test_user(&actor.to_string(), UserType::Person);
        user.display_name = Some("Initiating admin".into());
        user.role_ids.push(
            role_service::get_platform_role_ids(&db)
                .await
                .unwrap()
                .admin,
        );
        db.collection(USERS).insert_one(user).await.unwrap();
        let token = crate::crypto::jwt::generate_access_token(
            &state.jwt_keys,
            &state.config,
            &actor,
            "openid",
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let (_, private) = crate::routes::build_router();
        let private = private.with_state(state.clone());
        let (sa, _) = service_account_service::create_service_account(
            &db,
            "History bot",
            None,
            "proxy",
            &[],
            None,
            &actor.to_string(),
        )
        .await
        .unwrap();
        let (token_url, server) = spawn_oauth_token_server().await;
        for admin_flow in [false, true] {
            let owner = if admin_flow {
                sa.id.clone()
            } else {
                actor.to_string()
            };
            let provider_id = Uuid::new_v4().to_string();
            let service_id = Uuid::new_v4().to_string();
            let key_id = Uuid::new_v4().to_string();
            let mut provider = test_provider_config(&provider_id);
            provider.token_url = Some(token_url.clone());
            set_provider_client(
                &state.encryption_keys,
                &mut provider,
                "client",
                Some("secret"),
            )
            .await;
            db.collection(PROVIDER_CONFIGS)
                .insert_one(provider)
                .await
                .unwrap();
            db.collection(USER_API_KEYS)
                .insert_one(test_pending_oauth_api_key(&key_id, &owner, &provider_id))
                .await
                .unwrap();
            let mut service =
                test_user_service(&service_id, &owner, "oauth-history", "endpoint", None, None);
            service.api_key_id = Some(key_id.clone());
            db.collection(USER_SERVICES)
                .insert_one(service)
                .await
                .unwrap();
            let url = if admin_flow {
                format!(
                    "/api/v1/admin/service-accounts/{}/providers/{provider_id}/connect/oauth",
                    sa.id
                )
            } else {
                format!("/api/v1/providers/{provider_id}/connect/oauth")
            };
            let response = private
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(url)
                        .header("authorization", format!("Bearer {token}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let (response, body) = response.into_parts();
            let body = to_bytes(body, 1024 * 1024).await.unwrap();
            assert_eq!(
                response.status,
                StatusCode::OK,
                "{}",
                String::from_utf8_lossy(&body)
            );
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            let url = url::Url::parse(body["authorization_url"].as_str().unwrap()).unwrap();
            let state_id = url
                .query_pairs()
                .find(|(k, _)| k == "state")
                .unwrap()
                .1
                .into_owned();
            let saved = db
                .collection::<OAuthState>(OAUTH_STATES)
                .find_one(doc! { "_id": &state_id })
                .await
                .unwrap()
                .unwrap();
            let context = saved.history_context.unwrap();
            assert_eq!(context.actor.id, actor.to_string());
            assert_eq!(context.actor.name, "Initiating admin");
            // #3017 binds immediate code exchange to the initiating browser's launch cookie.
            let launch_cookie = response.headers[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap();
            let response = private
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(format!(
                            "/api/v1/providers/callback?state={state_id}&code=authorization"
                        ))
                        .header(header::COOKIE, launch_cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert!(response.status().is_redirection());
            let events: Vec<_> = db
                .collection::<ServiceChangeEvent>(
                    crate::models::service_change_event::COLLECTION_NAME,
                )
                .find(doc! { "service_id": &service_id })
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
            assert_eq!(
                events.len(),
                1,
                "callback must capture the legacy unified-key write"
            );
            assert_eq!(events[0].actor.id, actor.to_string());
            assert_eq!(events[0].owner_id, owner);
            assert_eq!(events[0].change_group_id, context.change_group_id);
            assert_eq!(events[0].action, "service.credential_reauthorized");
            assert!(
                !serde_json::to_string(&events)
                    .unwrap()
                    .contains("test-access-token")
            );
        }
        server.abort();
    }

    #[tokio::test]
    async fn service_history_manual_provider_replacement_and_legacy_device_completion_are_not_refreshes()
     {
        use crate::models::service_change_event::{COLLECTION_NAME as HISTORY, ServiceChangeEvent};
        use crate::services::service_history::context;
        use futures::TryStreamExt;
        let db =
            crate::test_utils::connect_transaction_test_database("history_provider_writers").await;
        let state = test_app_state(db.clone());
        let owner = Uuid::new_v4().to_string();
        db.collection(USERS)
            .insert_one(test_user(&owner, UserType::Person))
            .await
            .unwrap();
        let provider_id = Uuid::new_v4().to_string();
        let key_id = Uuid::new_v4().to_string();
        let service_id = Uuid::new_v4().to_string();
        let mut provider = test_provider_config(&provider_id);
        provider.provider_type = "api_key".into();
        provider.client_secret_encrypted = None;
        db.collection(PROVIDER_CONFIGS)
            .insert_one(provider)
            .await
            .unwrap();
        let mut key = test_pending_oauth_api_key(&key_id, &owner, &provider_id);
        key.credential_type = "api_key".into();
        key.status = "active".into();
        db.collection(USER_API_KEYS).insert_one(key).await.unwrap();
        let mut service = test_user_service(
            &service_id,
            &owner,
            "manual-history",
            "endpoint",
            None,
            None,
        );
        service.api_key_id = Some(key_id.clone());
        db.collection(USER_SERVICES)
            .insert_one(service)
            .await
            .unwrap();
        let context = context::system("test_manual_request");
        context::scope(context.clone(), async {
            let _ = super::connect_api_key(
                State(state.clone()),
                crate::test_utils::test_auth_user(&owner),
                Path(provider_id.clone()),
                Json(ConnectApiKeyRequest {
                    api_key: "same-secret".into(),
                    gateway_url: None,
                    label: None,
                }),
            )
            .await
            .unwrap();
            let _ = super::connect_api_key(
                State(state.clone()),
                crate::test_utils::test_auth_user(&owner),
                Path(provider_id.clone()),
                Json(ConnectApiKeyRequest {
                    api_key: "same-secret".into(),
                    gateway_url: None,
                    label: None,
                }),
            )
            .await
            .unwrap();
        })
        .await;
        let events: Vec<_> = db
            .collection::<ServiceChangeEvent>(HISTORY)
            .find(doc! { "service_id": &service_id })
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(events.len(), 2);
        assert!(
            events
                .iter()
                .all(|e| e.action == "service.credential_replaced")
        );
        let epochs = get_api_key(&db, &key_id).await.credential_epoch;
        assert!(epochs >= 1);
        let (token_url, server) = spawn_oauth_token_server().await;
        let mut set = doc! { "provider_type": "device_code", "device_token_url": token_url };
        let field = "client_id_encrypted";
        let client_id = credential_record_service::encrypt(
            &state.encryption_keys,
            PROVIDER_CONFIGS,
            &provider_id,
            credential_record_service::PLATFORM_OWNER,
            field,
            b"client",
        )
        .await
        .unwrap();
        set.insert(
            field,
            bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes: client_id,
            },
        );
        let mut unset = bson::Document::new();
        credential_record_service::mark_classic_update(
            &mut set,
            &mut unset,
            &state.encryption_keys,
            field,
        );
        db.collection::<bson::Document>(PROVIDER_CONFIGS)
            .update_one(
                doc! { "_id": &provider_id },
                doc! { "$set": set, "$unset": unset },
            )
            .await
            .unwrap();
        let state_id = Uuid::new_v4().to_string();
        let mut oauth = test_oauth_state(&state_id, &owner, &provider_id);
        oauth.device_code_encrypted = Some(legacy_device_codes::DEVICE_CODE.into());
        oauth.user_code_encrypted = Some(legacy_device_codes::USER_CODE.into());
        oauth.history_context = Some(context.clone());
        db.collection(OAUTH_STATES).insert_one(oauth).await.unwrap();
        context::scope(context::system("polling_request"), async {
            let Json(response) = super::poll_device_code(
                State(state.clone()),
                crate::test_utils::test_auth_user(&owner),
                Path(provider_id.clone()),
                Json(DeviceCodePollRequest { state: state_id }),
            )
            .await
            .unwrap();
            assert_eq!(response.status, "complete");
        })
        .await;
        let rows: Vec<_> = db
            .collection::<ServiceChangeEvent>(HISTORY)
            .find(doc! { "service_id": &service_id })
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(rows.len(), 3);
        assert!(
            rows.iter()
                .all(|e| e.change_group_id == context.change_group_id)
        );
        let before = rows.len();
        context::scope(context::system("refresh"), async {
            sync_refreshed_credentials_to_unified_keys(&state, &owner, &provider_id)
                .await
                .unwrap();
        })
        .await;
        assert_eq!(
            db.collection::<ServiceChangeEvent>(HISTORY)
                .count_documents(doc! { "service_id": &service_id })
                .await
                .unwrap() as usize,
            before
        );
        server.abort();
    }

    #[tokio::test]
    async fn service_history_placeholder_recovery_is_system_and_restores_human_context() {
        use crate::models::service_change_event::{
            COLLECTION_NAME as HISTORY, HistoryActor, HistoryActorKind, HistoryContext,
            ServiceChangeEvent,
        };
        use crate::services::service_history::{collection, context};
        use futures::TryStreamExt;
        let db =
            crate::test_utils::connect_transaction_test_database("history_placeholder_actor").await;
        let owner = Uuid::new_v4().to_string();
        let provider = Uuid::new_v4().to_string();
        let key_id = Uuid::new_v4().to_string();
        let service_id = Uuid::new_v4().to_string();
        let mut key = test_pending_oauth_api_key(&key_id, &owner, &provider);
        key.updated_at = Utc::now() - Duration::seconds(10);
        db.collection(USER_API_KEYS).insert_one(key).await.unwrap();
        let keys = crate::test_utils::test_encryption_keys();
        let mut token = test_provider_token(&Uuid::new_v4().to_string(), &owner, &provider);
        set_provider_tokens(&keys, &mut token, "recovered-access", "recovered-refresh").await;
        db.collection(USER_PROVIDER_TOKENS)
            .insert_one(token)
            .await
            .unwrap();
        let mut service =
            test_user_service(&service_id, &owner, "recovery", "endpoint", None, None);
        service.api_key_id = Some(key_id.clone());
        db.collection(USER_SERVICES)
            .insert_one(service)
            .await
            .unwrap();
        let human = HistoryContext {
            actor: HistoryActor {
                kind: HistoryActorKind::Person,
                id: owner.clone(),
                name: "Human editor".into(),
                person_id: Some(owner.clone()),
                api_key_id: None,
                app_id: None,
            },
            change_group_id: Uuid::new_v4().to_string(),
            operation: "manual_edit".into(),
        };
        context::scope(human.clone(), async {
            user_api_key_service::reconcile_pending_oauth_placeholder(
                &db,
                &crate::test_utils::test_encryption_keys(),
                &owner,
                &key_id,
            )
            .await
            .unwrap();
            assert_eq!(context::current().unwrap().actor.id, owner);
            collection::<bson::Document>(&db, USER_SERVICES)
                .update_one(
                    doc! { "_id": &service_id },
                    doc! { "$set": { "admin_only": true } },
                )
                .await
                .unwrap();
        })
        .await;
        let events: Vec<_> = db
            .collection::<ServiceChangeEvent>(HISTORY)
            .find(doc! { "service_id": &service_id })
            .sort(doc! { "service_sequence": 1 })
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].actor.kind, HistoryActorKind::System);
        assert_eq!(events[0].actor.id, "oauth_placeholder_reconciliation");
        assert_eq!(events[1].actor.kind, HistoryActorKind::Person);
        assert_eq!(events[1].change_group_id, human.change_group_id);
    }
    #[test]
    fn mobile_return_query_validation_and_unknown_fields() {
        for flow in ["cc", "wz"] {
            let query = OAuthInitiateQuery {
                app_return_uri: Some("nyxid://services/oauth-return".into()),
                flow: Some(flow.into()),
                ..Default::default()
            };
            assert!(validate_mobile_oauth_return(&query, &[]).is_err());
        }
        let query: OAuthInitiateQuery = serde_json::from_value(serde_json::json!({
            "app_return_uri": "nyxid://services/oauth-return", "future_client_option": true
        }))
        .unwrap();
        assert!(validate_mobile_oauth_return(&query, &[]).is_ok());
        let query = OAuthInitiateQuery {
            redirect_path: Some("/keys".into()),
            ..query
        };
        assert!(validate_mobile_oauth_return(&query, &[]).is_err());
        let query: OAuthInitiateQuery =
            serde_json::from_value(serde_json::json!({ "future_client_option": "ignored" }))
                .unwrap();
        assert!(query.app_return_uri.is_none());
        let mut doc = bson::to_document(&test_oauth_state("state", "user", "provider")).unwrap();
        doc.remove("app_return_uri");
        doc.insert("future_state_option", true);
        let legacy: OAuthState = bson::from_document(doc).unwrap();
        assert!(legacy.app_return_uri.is_none());
        assert!(
            !bson::to_document(&legacy)
                .unwrap()
                .contains_key("app_return_uri")
        );
    }

    #[test]
    fn corrupted_stored_app_return_uri_falls_back_to_frontend_redirect() {
        assert!(
            app_return_redirect(
                &crate::test_utils::test_app_config(),
                "://corrupted",
                Some("provider_error")
            )
            .is_none()
        );
    }

    #[tokio::test]
    async fn corrupted_stored_app_return_uri_uses_frontend_callback() {
        for (suffix, uri) in [
            ("malformed", "://corrupted"),
            ("https", "https://evil.example/x"),
            ("exp", "exp://127.0.0.1:8081/--/services/oauth-return"),
            ("custom", "acme-nyx://services/oauth-return"),
        ] {
            let db = connect_test_database(&format!("mobile_callback_corrupted_uri_{suffix}"))
                .await
                .expect("MongoDB");
            let state = test_app_state(db.clone());
            let state_id = Uuid::new_v4().to_string();
            let mut oauth_state = test_oauth_state(
                &state_id,
                &Uuid::new_v4().to_string(),
                &Uuid::new_v4().to_string(),
            );
            oauth_state.app_return_uri = Some(uri.into());
            db.collection::<OAuthState>(OAUTH_STATES)
                .insert_one(oauth_state)
                .await
                .unwrap();

            let location = redirect_location(
                generic_oauth_callback_impl(
                    state,
                    None,
                    GenericOAuthCallbackQuery {
                        code: None,
                        state: Some(state_id),
                        error: None,
                        error_description: None,
                    },
                )
                .await,
            );
            assert!(location.starts_with("http://localhost:3000/providers/callback"));
            assert!(!location.contains(uri));
        }
    }

    #[tokio::test]
    async fn mobile_oauth_initiate_persists_return_with_backend_ttl() {
        let db = connect_test_database("mobile_oauth_initiate")
            .await
            .expect("MongoDB");
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();
        let mut provider = test_provider_config(&provider_id);
        set_provider_client(
            &state.encryption_keys,
            &mut provider,
            "client",
            Some("secret"),
        )
        .await;
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(provider)
            .await
            .unwrap();
        let (_, Json(response)) = initiate_oauth_connect(
            State(state),
            crate::test_utils::test_auth_user(&user_id),
            Path(provider_id),
            Query(OAuthInitiateQuery {
                app_return_uri: Some("nyxid://services/oauth-return".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        let state_id = redirect_query_param(&response.authorization_url, "state").unwrap();
        let saved = db
            .collection::<OAuthState>(OAUTH_STATES)
            .find_one(doc! { "_id": state_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            saved.app_return_uri.as_deref(),
            Some("nyxid://services/oauth-return")
        );
        assert_eq!((saved.expires_at - saved.created_at).num_seconds(), 600);
    }

    #[tokio::test]
    async fn connector_resume_rejects_malformed_ids_before_redirect_or_database_access() {
        let state = crate::test_utils::test_app_state_no_db().await;
        for id in [
            "invalid",
            "\n",
            "invalid\r\nLocation: https://other.example",
        ] {
            let result = resume_connector_continuation(
                State(state.clone()),
                OptionalAuthUser(None),
                Path(id.to_owned()),
                HeaderMap::new(),
            )
            .await;
            assert!(matches!(result, Err(AppError::NotFound(_))));
        }
    }

    #[tokio::test]
    async fn isolated_connector_callbacks_clear_launch_proof_and_resume_post_results() {
        let db =
            crate::test_utils::connect_transaction_test_database("isolated_connector_resume").await;
        let mut state = test_app_state(db.clone());
        state.config.frontend_url = "https://browser.example.test".into();
        state.config.base_url = "https://api.example.test".into();
        state.config.browser_sso.isolated_cookies = true;
        let user = Uuid::new_v4().to_string();
        let rows = db.collection::<OAuthState>(OAUTH_STATES);
        for scenario in [
            "code",
            "denial",
            "mismatch",
            "no_proof",
            "duplicate",
            "expired",
            "invalid_payload",
        ] {
            let id = Uuid::new_v4().to_string();
            let oauth = test_oauth_state(&id, &user, &Uuid::new_v4().to_string());
            rows.insert_one(&oauth).await.unwrap();
            let name = format!("__Host-{}", connector_launch_service::cookie_name(&id));
            let mut headers = HeaderMap::new();
            if scenario != "no_proof" {
                headers.append(
                    header::COOKIE,
                    format!("{name}=test-launch-proof").parse().unwrap(),
                );
            }
            if scenario == "duplicate" {
                headers.append(
                    header::COOKIE,
                    format!("{name}=test-launch-proof").parse().unwrap(),
                );
                assert!(connector_browser_proof(&state, &oauth, &headers).is_none());
            }
            let posted = connector_callback_response(
                state.clone(),
                None,
                GenericOAuthCallbackQuery {
                    code: (scenario != "denial").then(|| "provider-code".into()),
                    state: Some(id.clone()),
                    error: (scenario == "denial").then(|| "access_denied".into()),
                    error_description: Some("never persist this description".into()),
                },
                &HeaderMap::new(),
                true,
            )
            .await;
            let resume_url = redirect_location(posted);
            let pending_id = resume_url.rsplit('/').nth(1).unwrap();
            assert!(resume_url.contains("/continuation/") && resume_url.ends_with("/resume"));
            if scenario == "expired" {
                rows.update_one(
                    doc! {"_id": &id},
                    doc! {"$set": {"pending_callback.expires_at": bson::DateTime::from_millis(0)}},
                )
                .await
                .unwrap();
            }
            if scenario == "invalid_payload" {
                rows.update_one(
                    doc! {"_id": &id},
                    doc! {"$set": {"pending_callback.encrypted_code": "00"}},
                )
                .await
                .unwrap();
            }
            let auth = (scenario == "mismatch")
                .then(|| crate::test_utils::test_auth_user(&Uuid::new_v4().to_string()));
            let resumed = resume_connector_continuation(
                State(state.clone()),
                OptionalAuthUser(auth),
                Path(pending_id.to_owned()),
                headers,
            )
            .await
            .unwrap();
            if scenario == "invalid_payload" {
                assert!(resumed.status().is_client_error() || resumed.status().is_server_error());
                assert!(
                    resumed.headers()[header::SET_COOKIE]
                        .to_str()
                        .unwrap()
                        .contains("Max-Age=0")
                );
                assert!(
                    rows.find_one(doc! {"_id": &id})
                        .await
                        .unwrap()
                        .unwrap()
                        .consumed
                );
                continue;
            }
            let location = resumed.headers()[header::LOCATION].to_str().unwrap();
            let completed = matches!(scenario, "code" | "denial" | "mismatch");
            assert_eq!(
                location.contains("/connector-continuation/"),
                !completed,
                "{scenario}"
            );
            if completed {
                assert!(
                    resumed.headers()[header::SET_COOKIE]
                        .to_str()
                        .unwrap()
                        .contains("Max-Age=0")
                );
            }
            let saved = rows.find_one(doc! {"_id": &id}).await.unwrap().unwrap();
            assert_eq!(saved.consumed, completed, "{scenario}");
            if completed {
                assert!(saved.pending_callback.is_none());
                let replay = resume_connector_continuation(
                    State(state.clone()),
                    OptionalAuthUser(None),
                    Path(pending_id.to_owned()),
                    HeaderMap::new(),
                )
                .await
                .unwrap();
                assert!(redirect_location(replay).contains("/connector-continuation/"));
            }
        }
        for error in [None, Some("access_denied")] {
            let id = Uuid::new_v4().to_string();
            let oauth = test_oauth_state(&id, &user, &Uuid::new_v4().to_string());
            rows.insert_one(&oauth).await.unwrap();
            let mut headers = HeaderMap::new();
            headers.insert(
                header::COOKIE,
                format!(
                    "__Host-{}=test-launch-proof",
                    connector_launch_service::cookie_name(&id)
                )
                .parse()
                .unwrap(),
            );
            let response = generic_oauth_callback_with_headers(
                state.clone(),
                None,
                GenericOAuthCallbackQuery {
                    code: Some("provider-code".into()),
                    state: Some(id.clone()),
                    error: error.map(str::to_owned),
                    error_description: None,
                },
                &headers,
            )
            .await;
            assert!(
                !response.headers()[header::LOCATION]
                    .to_str()
                    .unwrap()
                    .contains("/connector-continuation/")
            );
            assert!(
                response.headers()[header::SET_COOKIE]
                    .to_str()
                    .unwrap()
                    .contains("Max-Age=0")
            );
            assert!(
                rows.find_one(doc! {"_id": &id})
                    .await
                    .unwrap()
                    .unwrap()
                    .consumed
            );
        }
    }

    #[tokio::test]
    async fn isolated_legacy_connector_callbacks_clear_proof_on_denial_and_invalid_state() {
        let db =
            crate::test_utils::connect_transaction_test_database("legacy_connector_cleanup").await;
        let mut state = test_app_state(db.clone());
        state.config.frontend_url = "https://browser.example.test".into();
        state.config.base_url = "https://api.example.test".into();
        state.config.browser_sso.isolated_cookies = true;
        for scenario in ["denial", "wrong_provider", "missing_state"] {
            let id = Uuid::new_v4().to_string();
            let oauth = test_oauth_state(
                &id,
                &Uuid::new_v4().to_string(),
                &Uuid::new_v4().to_string(),
            );
            if scenario != "missing_state" {
                db.collection::<OAuthState>(OAUTH_STATES)
                    .insert_one(&oauth)
                    .await
                    .unwrap();
            }
            let mut headers = HeaderMap::new();
            headers.insert(
                header::COOKIE,
                format!(
                    "__Host-{}=test-launch-proof",
                    connector_launch_service::cookie_name(&id)
                )
                .parse()
                .unwrap(),
            );
            let provider = if scenario == "wrong_provider" {
                Uuid::new_v4().to_string()
            } else {
                oauth.provider_config_id.clone()
            };
            let response = oauth_callback(
                State(state.clone()),
                OptionalAuthUser(None),
                Path(provider),
                Query(GenericOAuthCallbackQuery {
                    code: None,
                    state: Some(id),
                    error: Some("access_denied".into()),
                    error_description: None,
                }),
                headers,
            )
            .await
            .unwrap();
            let expected = match scenario {
                "denial" => axum::http::StatusCode::SEE_OTHER,
                "wrong_provider" => axum::http::StatusCode::NOT_FOUND,
                _ => axum::http::StatusCode::BAD_REQUEST,
            };
            assert_eq!(response.status(), expected);
            assert!(
                response.headers()[header::SET_COOKIE]
                    .to_str()
                    .unwrap()
                    .contains("Max-Age=0")
            );
        }
    }

    #[tokio::test]
    async fn connector_continuation_preserves_mobile_result_and_requires_the_initiator() {
        let db =
            crate::test_utils::connect_transaction_test_database("connector_mobile_continue").await;
        let state = test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let provider_id = Uuid::new_v4().to_string();
        let state_id = Uuid::new_v4().to_string();
        let mut oauth_state = test_oauth_state(&state_id, &user_id, &provider_id);
        oauth_state.app_return_uri = Some("nyxid://services/oauth-return".into());
        let collection = db.collection::<OAuthState>(OAUTH_STATES);
        collection.insert_one(&oauth_state).await.unwrap();

        let location = redirect_location(
            generic_oauth_callback_with_headers(
                state.clone(),
                None,
                GenericOAuthCallbackQuery {
                    code: Some("test-provider-code".into()),
                    state: Some(state_id.clone()),
                    error: None,
                    error_description: None,
                },
                &HeaderMap::new(),
            )
            .await,
        );
        let id = location
            .strip_prefix("http://localhost:3000/connector-continuation/")
            .unwrap();
        let saved = collection
            .find_one(doc! { "_id": &state_id })
            .await
            .unwrap()
            .unwrap();
        assert!(!saved.consumed);
        assert_eq!(saved.pending_callback.unwrap().id, id);
        assert!(!location.contains("test-provider-code"));

        let other_user = crate::test_utils::test_auth_user(&Uuid::new_v4().to_string());
        let denied = confirm_connector_continuation(
            State(state.clone()),
            Ok(other_user),
            Path(id.to_string()),
            HeaderMap::new(),
            Form(ConnectorConfirmation { confirm: true }),
        )
        .await;
        assert!(matches!(denied, Err(AppError::NotFound(_))));

        // The provider is intentionally absent. The original mobile client
        // must get the fixed exchange error when the initiator confirms.
        let completed = confirm_connector_continuation(
            State(state),
            Ok(crate::test_utils::test_auth_user(&user_id)),
            Path(id.to_string()),
            HeaderMap::new(),
            Form(ConnectorConfirmation { confirm: true }),
        )
        .await
        .unwrap();
        assert_eq!(completed.status(), axum::http::StatusCode::OK);
        assert_eq!(completed.headers()[header::CACHE_CONTROL], "no-store");
        let html = axum::body::to_bytes(completed.into_body(), 16_384)
            .await
            .unwrap();
        let html = std::str::from_utf8(&html).unwrap();
        assert!(
            html.contains("nyxid://services/oauth-return?status=error&amp;code=exchange_failed")
        );
        assert!(!html.contains("test-provider-code"));
    }

    #[tokio::test]
    async fn mobile_oauth_callback_terminal_redirect_matrix() {
        for scenario in [
            "success",
            "access_denied",
            "provider_error",
            "session_mismatch",
            "exchange_failed",
            "write_failed",
            "missing_code",
        ] {
            let db = connect_test_database(&format!("mobile_callback_{scenario}"))
                .await
                .expect("MongoDB");
            let state = test_app_state(db.clone());
            let user_id = Uuid::new_v4().to_string();
            let provider_id = Uuid::new_v4().to_string();
            let state_id = Uuid::new_v4().to_string();
            let key_id = Uuid::new_v4().to_string();
            let mut oauth_state = test_oauth_state(&state_id, &user_id, &provider_id);
            oauth_state.app_return_uri = Some("nyxid://services/oauth-return".into());
            db.collection::<OAuthState>(OAUTH_STATES)
                .insert_one(oauth_state)
                .await
                .unwrap();
            db.collection::<UserApiKey>(USER_API_KEYS)
                .insert_one(test_pending_oauth_api_key(&key_id, &user_id, &provider_id))
                .await
                .unwrap();
            let mut server = None;
            if matches!(scenario, "success" | "write_failed") {
                let (token_url, handle) = spawn_oauth_token_server().await;
                server = Some(handle);
                let mut provider = test_provider_config(&provider_id);
                provider.token_url = Some(token_url);
                set_provider_client(
                    &state.encryption_keys,
                    &mut provider,
                    "client",
                    Some("secret"),
                )
                .await;
                db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
                    .insert_one(provider)
                    .await
                    .unwrap();
            }
            if scenario == "write_failed" {
                db.run_command(doc! { "collMod": USER_API_KEYS, "validator": { "status": { "$ne": "active" } }, "validationLevel": "strict", "validationAction": "error" }).await.unwrap();
            }
            let auth_user = (scenario == "session_mismatch").then(test_auth_user);
            let error = match scenario {
                "access_denied" => Some("access_denied".into()),
                "provider_error" => Some("attacker_error<script>".into()),
                _ => None,
            };
            let location = redirect_location(
                generic_oauth_callback_impl(
                    state,
                    auth_user,
                    GenericOAuthCallbackQuery {
                        code: (scenario != "missing_code").then(|| "oauth-code".into()),
                        state: Some(state_id),
                        error,
                        error_description: Some(
                            "<script>tokens=private; state=private</script>".into(),
                        ),
                    },
                )
                .await,
            );
            if let Some(server) = server {
                server.abort();
            }
            let parsed = url::Url::parse(&location).unwrap();
            assert_eq!(parsed.scheme(), "nyxid", "{scenario}");
            assert_eq!(parsed.host_str(), Some("services"));
            assert_eq!(parsed.path(), "/oauth-return");
            let expected_code = match scenario {
                "success" => None,
                "write_failed" => Some("exchange_failed"),
                "missing_code" => Some("provider_error"),
                other => Some(other),
            };
            assert_eq!(
                redirect_query_param(&location, "status").as_deref(),
                Some(if expected_code.is_some() {
                    "error"
                } else {
                    "success"
                }),
                "{scenario}"
            );
            assert_eq!(
                redirect_query_param(&location, "code").as_deref(),
                expected_code,
                "{scenario}"
            );
            assert_eq!(
                parsed.query_pairs().count(),
                if expected_code.is_some() { 2 } else { 1 }
            );
            assert!(
                parsed
                    .query_pairs()
                    .all(|(key, _)| matches!(key.as_ref(), "status" | "code"))
            );
            assert!(!location.contains("private"));
            assert!(!location.contains("script"));
        }
    }
}
