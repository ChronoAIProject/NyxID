use std::net::{IpAddr, SocketAddr};

use axum::{
    Json,
    extract::{ConnectInfo, Path, State},
    http::HeaderMap,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::models::connect_link::ConnectLinkStatus;
use crate::mw::auth::AuthUser;
use crate::services::{
    audit_service, connect_link_service, user_api_key_service, user_token_service,
};

#[derive(Deserialize, ToSchema)]
pub struct CreateConnectLinkRequest {
    #[serde(default)]
    pub assistant_personal: bool,
    pub service_slug: String,
    pub use_platform_key: Option<bool>,
    /// Additional OAuth scopes requested on top of the provider defaults.
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub endpoint_url: Option<String>,
    #[serde(default)]
    pub requested_by: Option<String>,
    #[serde(default)]
    pub callback_url: Option<String>,
    #[serde(default)]
    pub expires_in: Option<i64>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CustomHttpConnection {
    pub name: String,
    pub endpoint_url: String,
    /// bearer, basic, header, query or none
    pub auth_method: String,
    /// Required only for header and query.
    pub auth_key_name: Option<String>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateCustomLinkRequest {
    pub custom: CustomHttpConnection,
    /// Accepted only so a body naming both shapes is refused instead of
    /// being read as a catalog request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(ignore)]
    pub service_slug: Option<String>,
    pub requested_by: Option<String>,
    pub callback_url: Option<String>,
    pub expires_in: Option<i64>,
}

/// The custom shape is tried first: the catalog shape ignores unknown
/// fields, so it would otherwise accept a body that also names `custom`.
#[derive(Deserialize, ToSchema)]
#[serde(untagged)]
pub enum HostedLinkRequest {
    Custom(CreateCustomLinkRequest),
    Catalog(CreateConnectLinkRequest),
}

#[derive(Serialize, ToSchema)]
pub struct CreateConnectLinkResponse {
    pub id: String,
    pub connect_url: String,
    pub expires_at: String,
}

#[derive(Deserialize, ToSchema)]
pub struct PreviewConnectLinkRequest {
    pub token: String,
}

impl std::fmt::Debug for PreviewConnectLinkRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreviewConnectLinkRequest")
            .field("token", &"[REDACTED]")
            .finish()
    }
}

#[derive(Serialize, ToSchema)]
pub struct PreviewConnectLinkResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub auth_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub requesting_app_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub requesting_app_name: Option<String>,
    pub assistant_intent_locked: bool,
    pub service_name: String,
    pub service_slug: String,
    #[schema(required)]
    pub use_platform_key: Option<bool>,
    pub scopes: Vec<String>,
    #[schema(required)]
    pub label: Option<String>,
    #[schema(required)]
    pub requested_by: Option<String>,
    pub created_at: String,
    pub expires_at: String,
    pub status: String,
    pub connect_method: String,
    pub auth_key_name: String,
    #[schema(required)]
    pub token_exchange_credential_fields:
        Option<Vec<crate::models::downstream_service::CredentialFieldSpec>>,
    #[schema(required)]
    pub endpoint_url: Option<String>,
    #[schema(required)]
    pub credential_mode: Option<String>,
    pub has_platform_oauth_credentials: bool,
    pub requires_gateway_url: bool,
    #[schema(required)]
    pub api_key_url: Option<String>,
    #[schema(required)]
    pub api_key_instructions: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub callback_url: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ConnectedServiceResponse {
    pub id: String,
    pub slug: String,
}

#[derive(Serialize, ToSchema)]
pub struct ConnectLinkStatusResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub handover_invitation: Option<String>,
    /// Present on hosted decline responses when this request's transition is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub cancelled_here: Option<bool>,
    pub id: String,
    pub status: String,
    pub service_name: String,
    pub service_slug: String,
    pub scopes: Vec<String>,
    pub expires_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub completed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub connected_service: Option<ConnectedServiceResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub callback_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub requesting_app_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub requesting_app_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub last_error_at: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct CancelHostedConnectLinkRequest {
    pub token: String,
}

impl std::fmt::Debug for CancelHostedConnectLinkRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancelHostedConnectLinkRequest")
            .field("token", &"[REDACTED]")
            .finish()
    }
}

#[derive(Deserialize, ToSchema)]
pub struct CompleteConnectLinkRequest {
    /// Optional edited display name for a custom connection.
    pub name: Option<String>,
    pub token: String,
    #[serde(default)]
    pub credential: Option<String>,
    pub use_platform_key: Option<bool>,
    #[serde(default)]
    pub endpoint_url: Option<String>,
    #[serde(default)]
    pub oauth_client_id: Option<String>,
    #[serde(default)]
    pub oauth_client_secret: Option<String>,
    #[serde(default)]
    pub device_state: Option<String>,
}

impl std::fmt::Debug for CompleteConnectLinkRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompleteConnectLinkRequest")
            .field("token", &"[REDACTED]")
            .field(
                "credential",
                &self.credential.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "endpoint_url",
                &self.endpoint_url.as_ref().map(|value| value.len()),
            )
            .field(
                "oauth_client_id",
                &self.oauth_client_id.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "oauth_client_secret",
                &self.oauth_client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "device_state",
                &self.device_state.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

#[derive(Serialize, ToSchema)]
pub struct CompleteConnectLinkResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub handover_invitation: Option<String>,
    #[schema(required)]
    pub credential_verification: Option<crate::services::credential_verification::VerificationView>,
    pub id: String,
    pub status: String,
    pub service_slug: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub user_service_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub authorization_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub device_user_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub device_verification_uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub device_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub device_interval: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub device_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub callback_url: Option<String>,
}

#[utoipa::path(
    post,
    path = "/api/v1/connect-links",
    description = "Idempotency-Key applies only to custom links. A catalog link returns a random token in connect_url once. The server retains only its hash, so retrying a catalog request can create a second link.",
    request_body = HostedLinkRequest,
    params(("Idempotency-Key" = Option<String>, Header, description = "Reuse for retries of one custom connection request")),
    responses((status = 200, body = CreateConnectLinkResponse),
        (status = 400, description = "Invalid catalog or custom connection request"),
        (status = 422, description = "Body matches neither the catalog nor the custom shape"),
        (status = 409, description = "Idempotency-Key reused with a different custom request")),
    tag = "Connect Links"
)]
pub async fn create_hosted_link(
    State(state): State<AppState>,
    auth_user: AuthUser,
    headers: HeaderMap,
    Json(request): Json<HostedLinkRequest>,
) -> AppResult<Json<CreateConnectLinkResponse>> {
    let body = match request {
        HostedLinkRequest::Catalog(body) => {
            return create_connect_link(State(state), auth_user, Json(body)).await;
        }
        HostedLinkRequest::Custom(body) => body,
    };
    if body.service_slug.is_some() {
        return Err(AppError::ValidationError(
            "Choose either service_slug or custom".into(),
        ));
    }
    let request_digest = crate::crypto::token::hash_token(
        &serde_json::to_string(&body)
            .map_err(|_| AppError::ValidationError("Invalid connection request".into()))?,
    );
    check_create_limit(&state, &auth_user).await?;
    let mut keys = headers.get_all("idempotency-key").iter();
    let key = keys
        .next()
        .map(|h| h.to_str())
        .transpose()
        .map_err(|_| AppError::ValidationError("Invalid Idempotency-Key".into()))?;
    if keys.next().is_some() {
        return Err(AppError::ValidationError(
            "Supply only one Idempotency-Key".into(),
        ));
    }
    let created = connect_link_service::create_custom(
        &state.db,
        connect_link_service::CreateInput {
            user_id: auth_user.user_id.to_string(),
            service_slug: String::new(),
            use_platform_key: None,
            assistant_intent_locked: false,
            scopes: vec![],
            label: Some(body.custom.name),
            endpoint_url: Some(body.custom.endpoint_url),
            requested_by: auth_user.api_key_name.clone().or(body.requested_by),
            callback_url: body.callback_url,
            ttl_secs: body.expires_in,
            oauth_client_id: auth_user.oauth_client_id.clone(),
        },
        connect_link_service::CustomInput {
            auth_method: body.custom.auth_method,
            auth_key_name: body.custom.auth_key_name,
            request_digest,
        },
        state.config.is_production(),
        key,
        auth_user.api_key_id.as_deref(),
        state.cli_pairing_hmac_key.as_slice(),
    )
    .await?;
    created_response(&state, &auth_user, created)
}

pub async fn create_connect_link(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<CreateConnectLinkRequest>,
) -> AppResult<Json<CreateConnectLinkResponse>> {
    let actor_id = auth_user.user_id.to_string();
    if body.assistant_personal {
        super::login_client_context::require_first_party_human(&auth_user)?;
    }
    let locked = body.assistant_personal
        && crate::services::feature_flag_service::personal_flag_enabled(
            &state.db,
            &actor_id,
            crate::services::feature_flag_service::HOSTED_CONNECT_INTENT_FLAG_KEY,
        )
        .await?;
    check_create_limit(&state, &auth_user).await?;

    let created = connect_link_service::create(
        &state.db,
        connect_link_service::CreateInput {
            assistant_intent_locked: locked,
            user_id: actor_id,
            service_slug: body.service_slug,
            use_platform_key: if body.assistant_personal {
                Some(false)
            } else {
                body.use_platform_key
            },
            scopes: body.scopes,
            label: body.label,
            endpoint_url: body.endpoint_url,
            requested_by: auth_user.api_key_name.clone().or(body.requested_by),
            callback_url: body.callback_url,
            ttl_secs: body.expires_in,
            oauth_client_id: auth_user.oauth_client_id.clone(),
        },
    )
    .await?;
    created_response(&state, &auth_user, created)
}

async fn check_create_limit(state: &AppState, auth_user: &AuthUser) -> AppResult<()> {
    let rate_key = auth_user.api_key_id.as_deref().map_or_else(
        || format!("user:{}", auth_user.user_id),
        |id| format!("api-key:{id}"),
    );
    if !state
        .connect_link_create_limiter
        .check_shared(&rate_key)
        .await?
    {
        return Err(AppError::ConnectLinkRateLimited);
    }
    Ok(())
}

fn created_response(
    state: &AppState,
    auth_user: &AuthUser,
    created: connect_link_service::CreatedLink,
) -> AppResult<Json<CreateConnectLinkResponse>> {
    let connect_url =
        connect_link_service::build_connect_url(&state.config.frontend_url, &created.raw_token)?;

    if !created.replayed {
        audit_service::log_for_user(
            state.db.clone(),
            auth_user,
            "connect_link_created",
            Some(serde_json::json!({
                "host": endpoint_host(&created.link),
                "auth_method": created.link.custom.as_ref().map(|c| &c.auth_method),
                "connect_link_id": &created.link.id,
                "service_id": &created.link.service_id,
                "service_slug": &created.link.service_slug,
                "scopes": &created.link.scopes,
                "expires_at": created.link.expires_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                "has_callback_url": created.link.callback_url.is_some(),
            })),
        );
    }
    Ok(Json(CreateConnectLinkResponse {
        id: created.link.id,
        connect_url,
        expires_at: created
            .link
            .expires_at
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    }))
}

#[utoipa::path(
    get,
    path = "/api/v1/connect-links/{id}",
    params(("id" = String, Path)),
    responses((status = 200, body = ConnectLinkStatusResponse)),
    tag = "Connect Links"
)]
pub async fn get_connect_link(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<ConnectLinkStatusResponse>> {
    let view =
        connect_link_service::get_for_actor(&state.db, &auth_user.user_id.to_string(), &id).await?;
    connect_link_service::dispatch_terminal_webhook_if_needed(
        &state.db,
        &state.developer_webhook_dispatcher,
        &view.link.id,
    )
    .await;
    Ok(Json(status_response(view)?))
}

#[utoipa::path(
    post,
    path = "/api/v1/connect-links/{id}/cancel",
    params(("id" = String, Path)),
    responses((status = 200, body = ConnectLinkStatusResponse)),
    tag = "Connect Links"
)]
pub async fn cancel_connect_link(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<ConnectLinkStatusResponse>> {
    let view =
        match connect_link_service::cancel(&state.db, &auth_user.user_id.to_string(), &id).await {
            Ok(view) => view,
            Err(error) => {
                if matches!(
                    &error,
                    AppError::ConnectLinkExpired | AppError::ConnectLinkAlreadyCompleted
                ) {
                    connect_link_service::dispatch_terminal_webhook_if_needed(
                        &state.db,
                        &state.developer_webhook_dispatcher,
                        &id,
                    )
                    .await;
                }
                return Err(error);
            }
        };
    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "connect_link_cancelled",
        Some(serde_json::json!({
            "connect_link_id": &view.link.id,
            "service_id": &view.link.service_id,
            "service_slug": &view.link.service_slug,
        })),
    );
    connect_link_service::dispatch_terminal_webhook_if_needed(
        &state.db,
        &state.developer_webhook_dispatcher,
        &view.link.id,
    )
    .await;
    Ok(Json(status_response(view)?))
}

async fn resolve_chat_token(
    state: &AppState,
    auth: &AuthUser,
    reference: &str,
) -> AppResult<String> {
    if crate::mw::auth::require_first_party_human(auth).is_err() {
        return Err(AppError::ConnectLinkNotFound);
    }
    connect_link_service::resolve_chat_reference(
        &state.db,
        &auth.user_id.to_string(),
        reference,
        state.cli_pairing_hmac_key.as_slice(),
    )
    .await
}

#[utoipa::path(
    post,
    path = "/api/v1/connect-links/preview",
    request_body = PreviewConnectLinkRequest,
    responses((status = 200, body = PreviewConnectLinkResponse)),
    tag = "Connect Links"
)]
pub async fn preview_connect_link(
    State(state): State<AppState>,
    auth: Result<crate::mw::auth::OptionalAuthUser, AppError>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<PreviewConnectLinkRequest>,
) -> AppResult<Json<PreviewConnectLinkResponse>> {
    let client_ip = resolve_client_ip(&headers, addr, &state)?;
    if !state
        .connect_link_preview_limiter
        .check_shared(client_ip)
        .await?
    {
        return Err(AppError::ConnectLinkRateLimited);
    }
    let token = if body.token.starts_with(connect_link_service::CHAT_PREFIX) {
        let user = auth
            .ok()
            .and_then(|optional| optional.0)
            .ok_or(AppError::ConnectLinkNotFound)?;
        resolve_chat_token(&state, &user, &body.token).await?
    } else {
        body.token
    };
    let view = connect_link_service::preview(&state.db, &token).await?;
    connect_link_service::dispatch_terminal_webhook_if_needed(
        &state.db,
        &state.developer_webhook_dispatcher,
        &view.link.id,
    )
    .await;
    let callback_url = connect_link_service::terminal_callback_url(&view.link)?;
    let custom = view.link.custom.as_ref();
    let connect_method = if custom.is_some() {
        "custom"
    } else {
        view.service.connect_method()
    }
    .to_string();
    Ok(Json(PreviewConnectLinkResponse {
        auth_method: custom.map(|c| c.auth_method.clone()),
        requesting_app_id: custom.and(view.link.requesting_app_id),
        requesting_app_name: custom.and(view.link.requesting_app_name),
        assistant_intent_locked: view.link.assistant_intent_locked,
        service_name: view.service.service_name,
        service_slug: view.service.service_slug,
        use_platform_key: view.link.use_platform_key,
        scopes: view.link.scopes,
        label: view.link.label,
        requested_by: view.link.requested_by,
        created_at: view
            .link
            .created_at
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        expires_at: view
            .link
            .expires_at
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        status: status_name(view.link.status).to_string(),
        connect_method,
        auth_key_name: view.service.auth_key_name,
        token_exchange_credential_fields: view.service.token_exchange_credential_fields,
        endpoint_url: view.link.endpoint_url,
        credential_mode: view.service.credential_mode,
        has_platform_oauth_credentials: view.service.has_platform_oauth_credentials,
        requires_gateway_url: view.service.requires_gateway_url,
        api_key_url: view.service.api_key_url,
        api_key_instructions: view.service.api_key_instructions,
        callback_url,
    }))
}

#[utoipa::path(
    post,
    path = "/api/v1/connect-links/cancel",
    request_body = CancelHostedConnectLinkRequest,
    responses((status = 200, body = ConnectLinkStatusResponse)),
    tag = "Connect Links"
)]
pub async fn cancel_hosted_connect_link(
    State(state): State<AppState>,
    auth_user: AuthUser,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<CancelHostedConnectLinkRequest>,
) -> AppResult<Json<ConnectLinkStatusResponse>> {
    let client_ip = resolve_client_ip(&headers, addr, &state)?;
    if !state
        .connect_link_complete_limiter
        .check_shared(client_ip)
        .await?
    {
        return Err(AppError::ConnectLinkRateLimited);
    }
    let mut body = body;
    if body.token.starts_with(connect_link_service::CHAT_PREFIX) {
        body.token = resolve_chat_token(&state, &auth_user, &body.token).await?;
    }
    let (view, cancelled_here) = match connect_link_service::cancel_by_token(
        &state.db,
        &auth_user.user_id.to_string(),
        &body.token,
    )
    .await
    {
        Ok(view) => view,
        Err(error) => {
            if matches!(
                &error,
                AppError::ConnectLinkExpired | AppError::ConnectLinkAlreadyCompleted
            ) {
                connect_link_service::dispatch_terminal_webhook_by_token_if_needed(
                    &state.db,
                    &state.developer_webhook_dispatcher,
                    &body.token,
                )
                .await;
            }
            return Err(error);
        }
    };
    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "connect_link_cancelled",
        Some(serde_json::json!({
            "connect_link_id": &view.link.id,
            "service_id": &view.link.service_id,
            "service_slug": &view.link.service_slug,
        })),
    );
    connect_link_service::dispatch_terminal_webhook_if_needed(
        &state.db,
        &state.developer_webhook_dispatcher,
        &view.link.id,
    )
    .await;
    let mut response = status_response(view)?;
    response.cancelled_here = Some(cancelled_here);
    Ok(Json(response))
}

#[utoipa::path(
    post,
    path = "/api/v1/connect-links/complete",
    request_body = CompleteConnectLinkRequest,
    responses((status = 200, body = CompleteConnectLinkResponse)),
    tag = "Connect Links"
)]
pub async fn complete_connect_link(
    State(state): State<AppState>,
    auth_user: AuthUser,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<CompleteConnectLinkRequest>,
) -> AppResult<(HeaderMap, Json<CompleteConnectLinkResponse>)> {
    let client_ip = resolve_client_ip(&headers, addr, &state)?;
    if !state
        .connect_link_complete_limiter
        .check_shared(client_ip)
        .await?
    {
        return Err(AppError::ConnectLinkRateLimited);
    }
    let actor_id = auth_user.user_id.to_string();
    let mut body = body;
    if body.token.starts_with(connect_link_service::CHAT_PREFIX) {
        body.token = resolve_chat_token(&state, &auth_user, &body.token).await?;
    }
    if crate::mw::auth::require_first_party_human(&auth_user).is_err()
        || auth_user.session_id.is_none()
    {
        connect_link_service::require_unbound(&state.db, &body.token).await?;
    }
    let result = match connect_link_service::complete(
        &state.db,
        &state.encryption_keys,
        &actor_id,
        &body.token,
        connect_link_service::CompleteInput {
            name: body.name.as_deref(),
            credential: body.credential.as_deref(),
            use_platform_key: body.use_platform_key,
            endpoint_url: body.endpoint_url.as_deref(),
            oauth_client_id: body.oauth_client_id.as_deref(),
            oauth_client_secret: body.oauth_client_secret.as_deref(),
        },
        state.config.is_production(),
    )
    .await
    {
        Ok(result) => result,
        Err(error) => {
            connect_link_service::dispatch_terminal_webhook_by_token_if_needed(
                &state.db,
                &state.developer_webhook_dispatcher,
                &body.token,
            )
            .await;
            return Err(error);
        }
    };

    match result {
        connect_link_service::CompleteResult::Completed(view) => {
            audit_completed(&state, &auth_user, &view);
            connect_link_service::dispatch_terminal_webhook_if_needed(
                &state.db,
                &state.developer_webhook_dispatcher,
                &view.link.id,
            )
            .await;
            let verification = match view.link.completed_user_service_id.as_deref() {
                Some(id) => {
                    super::credential_verification::after_save(&state, &auth_user, id).await
                }
                None => None,
            };
            let mut response = completion_response(view, "completed")?;
            response.credential_verification = verification;
            Ok((HeaderMap::new(), Json(response)))
        }
        connect_link_service::CompleteResult::OauthRequired {
            view,
            provider_id,
            connection_id,
        } => {
            let redirect_path = format!("/connect/return/{}", view.link.id);
            let on_behalf_of =
                (view.link.user_id != actor_id).then_some(view.link.user_id.as_str());
            let initiate_result = user_token_service::initiate_oauth_connect(
                &state.db,
                &state.encryption_keys,
                &state.config.base_url,
                &actor_id,
                &provider_id,
                on_behalf_of,
                Some(&redirect_path),
                &view.link.scopes,
                None,
                Some(&connection_id),
                Some(&view.link.id),
                None, // hosted connect links use redirect-path routing, not popup flows
                None,
            )
            .await?;
            user_api_key_service::mark_provider_connection_pending_by_connection_id(
                &state.db,
                &view.link.user_id,
                &connection_id,
                "oauth2",
            )
            .await?;
            let mut response = completion_response(view, "oauth_required")?;
            let launch_headers = super::user_tokens::connector_launch_headers(
                &state,
                &auth_user,
                &initiate_result.state_id,
                &initiate_result.launch_proof,
            )?;
            response.authorization_url = Some(initiate_result.authorization_url);
            Ok((launch_headers, Json(response)))
        }
        connect_link_service::CompleteResult::DeviceCodeRequired {
            view,
            provider_id,
            connection_id,
        } => {
            if let Some(device_state) = body.device_state.as_deref() {
                let poll = user_token_service::poll_device_code(
                    &state.db,
                    &state.encryption_keys,
                    &actor_id,
                    &provider_id,
                    device_state,
                )
                .await?;
                return match poll.status.as_str() {
                    "complete" => {
                        let completed = match connect_link_service::complete_oauth_callback(
                            &state.db,
                            &view.link.id,
                            &view.link.user_id,
                            &connection_id,
                        )
                        .await
                        {
                            Ok(completed) => completed,
                            Err(error) => {
                                connect_link_service::dispatch_terminal_webhook_if_needed(
                                    &state.db,
                                    &state.developer_webhook_dispatcher,
                                    &view.link.id,
                                )
                                .await;
                                return Err(error);
                            }
                        };
                        audit_completed(&state, &auth_user, &completed);
                        connect_link_service::dispatch_terminal_webhook_if_needed(
                            &state.db,
                            &state.developer_webhook_dispatcher,
                            &completed.link.id,
                        )
                        .await;
                        Ok((
                            HeaderMap::new(),
                            Json(completion_response(completed, "completed")?),
                        ))
                    }
                    "pending" | "slow_down" => {
                        let mut response = completion_response(view, "device_code_required")?;
                        response.device_state = Some(device_state.to_string());
                        response.device_interval = poll.interval;
                        response.device_status = Some(poll.status);
                        Ok((HeaderMap::new(), Json(response)))
                    }
                    "expired" | "denied" => Err(AppError::BadRequest(format!(
                        "Provider device authorization {}",
                        poll.status
                    ))),
                    _ => Err(AppError::Internal(
                        "Provider returned an unknown device authorization status".to_string(),
                    )),
                };
            }
            let on_behalf_of =
                (view.link.user_id != actor_id).then_some(view.link.user_id.as_str());
            let device = user_token_service::request_device_code(
                &state.db,
                &state.encryption_keys,
                &actor_id,
                &provider_id,
                on_behalf_of,
                &view.link.scopes,
                None,
                Some(&connection_id),
            )
            .await?;
            let mut response = completion_response(view, "device_code_required")?;
            response.device_user_code = Some(device.user_code);
            response.device_verification_uri = Some(device.verification_uri);
            response.device_state = Some(device.state);
            response.device_interval = Some(device.interval);
            response.device_status = Some("pending".to_string());
            Ok((HeaderMap::new(), Json(response)))
        }
    }
}

fn endpoint_host(link: &crate::models::connect_link::ConnectLink) -> Option<String> {
    link.custom.as_ref()?;
    url::Url::parse(link.endpoint_url.as_deref()?)
        .ok()?
        .host_str()
        .map(str::to_owned)
}

fn audit_completed(state: &AppState, auth_user: &AuthUser, view: &connect_link_service::LinkView) {
    audit_service::log_for_user(
        state.db.clone(),
        auth_user,
        "connect_link_completed",
        Some(serde_json::json!({
            "host": endpoint_host(&view.link),
            "auth_method": view.link.custom.as_ref().map(|c| &c.auth_method),
            "connect_link_id": &view.link.id,
            "service_id": &view.link.service_id,
            "service_slug": &view.link.service_slug,
            "user_service_id": &view.link.completed_user_service_id,
            "scopes": &view.link.scopes,
        })),
    );
}

fn completion_response(
    view: connect_link_service::LinkView,
    status: &str,
) -> AppResult<CompleteConnectLinkResponse> {
    let callback_url = connect_link_service::terminal_callback_url(&view.link)?;
    Ok(CompleteConnectLinkResponse {
        handover_invitation: view.link.handover_invitation,
        credential_verification: None,
        id: view.link.id,
        status: status.to_string(),
        service_slug: view
            .completed_service_slug
            .unwrap_or(view.service.service_slug),
        user_service_id: view.link.completed_user_service_id,
        authorization_url: None,
        device_user_code: None,
        device_verification_uri: None,
        device_state: None,
        device_interval: None,
        device_status: None,
        callback_url,
    })
}

fn status_response(view: connect_link_service::LinkView) -> AppResult<ConnectLinkStatusResponse> {
    let callback_url = connect_link_service::terminal_callback_url(&view.link)?;
    let connected_service = match (
        view.link.completed_user_service_id.as_ref(),
        view.completed_service_slug,
    ) {
        (Some(id), Some(slug)) => Some(ConnectedServiceResponse {
            id: id.clone(),
            slug,
        }),
        _ => None,
    };
    Ok(ConnectLinkStatusResponse {
        handover_invitation: view.link.handover_invitation,
        cancelled_here: None,
        id: view.link.id,
        status: status_name(view.link.status).to_string(),
        service_name: view.service.service_name,
        service_slug: view.service.service_slug,
        scopes: view.link.scopes,
        expires_at: view
            .link
            .expires_at
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        completed_at: view
            .link
            .completed_at
            .map(|date| date.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
        connected_service,
        callback_url,
        requesting_app_id: view.link.requesting_app_id,
        requesting_app_name: view.link.requesting_app_name,
        last_error: view.link.last_error,
        last_error_at: view
            .link
            .last_error_at
            .map(|date| date.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
    })
}

fn status_name(status: ConnectLinkStatus) -> &'static str {
    match status {
        ConnectLinkStatus::Pending => "pending",
        ConnectLinkStatus::Completed => "completed",
        ConnectLinkStatus::Expired => "expired",
        ConnectLinkStatus::Cancelled => "cancelled",
    }
}

fn resolve_client_ip(headers: &HeaderMap, addr: SocketAddr, state: &AppState) -> AppResult<IpAddr> {
    crate::mw::rate_limit::resolve_client_ip_for_rate_limit(
        headers,
        Some(addr),
        &state.config.trusted_proxy_ips,
    )
    .or_else(|| Some(addr.ip()))
    .ok_or_else(|| AppError::Internal("unable to resolve client IP".to_string()))
}

#[cfg(test)]
mod custom_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::credential_record_fixtures::set_catalog_credential;
    use crate::models::connect_link::{COLLECTION_NAME as CONNECT_LINKS, ConnectLink};
    use crate::models::downstream_service::{
        COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService, test_helpers::dummy_service,
    };
    use crate::models::oauth_client::{COLLECTION_NAME as OAUTH_CLIENTS, OauthClient};
    use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};
    use crate::test_utils::{connect_test_database, test_app_state, test_auth_user};
    use mongodb::bson::doc;

    #[test]
    fn completion_request_debug_redacts_all_secret_inputs() {
        let request = CompleteConnectLinkRequest {
            name: None,
            token: "nyx_clk_secret".to_string(),
            credential: Some("api-secret".to_string()),
            use_platform_key: None,
            endpoint_url: Some("https://gateway.example.test".to_string()),
            oauth_client_id: Some("client-id".to_string()),
            oauth_client_secret: Some("client-secret".to_string()),
            device_state: Some("device-state".to_string()),
        };
        let debug = format!("{request:?}");
        for secret in [
            "nyx_clk_secret",
            "api-secret",
            "client-id",
            "client-secret",
            "device-state",
        ] {
            assert!(!debug.contains(secret));
        }
    }

    #[test]
    fn preview_request_debug_redacts_token() {
        let request = PreviewConnectLinkRequest {
            token: "nyx_clk_preview-secret".to_string(),
        };
        assert!(!format!("{request:?}").contains("preview-secret"));
    }

    #[test]
    fn hosted_cancel_request_debug_redacts_token() {
        let request = CancelHostedConnectLinkRequest {
            token: "nyx_clk_cancel-secret".to_string(),
        };
        assert!(!format!("{request:?}").contains("cancel-secret"));
    }

    #[test]
    fn status_names_are_wire_stable() {
        assert_eq!(status_name(ConnectLinkStatus::Pending), "pending");
        assert_eq!(status_name(ConnectLinkStatus::Completed), "completed");
        assert_eq!(status_name(ConnectLinkStatus::Expired), "expired");
        assert_eq!(status_name(ConnectLinkStatus::Cancelled), "cancelled");
    }

    #[tokio::test]
    async fn plugins_personal_intent_lock_is_first_party_only_and_readiness_gated() {
        use crate::services::feature_flag_service as flags;
        let f = crate::services::assistant_authority_tests::orchestrator_fixture(
            "plugins_hosted_intent",
        )
        .await;
        let mut catalog = dummy_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.slug = "plugins-personal".into();
        catalog.visibility = "public".into();
        catalog.requires_user_credential = true;
        // Credentialed HTTP catalog: a no-auth row takes the no-auth platform path.
        catalog.auth_method = "bearer".into();
        catalog.auth_key_name = "Authorization".into();
        catalog.platform_key = Some(crate::models::downstream_service::PlatformKeyConfig {
            purpose: Default::default(),
            enabled: true,
            audience: crate::models::downstream_service::PlatformKeyAudience::Public,
            ..Default::default()
        });
        set_catalog_credential(
            &f.state.encryption_keys,
            &mut catalog,
            b"fixture-platform-key",
        )
        .await;
        f.state
            .db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();
        let input = |assistant_personal| CreateConnectLinkRequest {
            assistant_personal,
            service_slug: catalog.slug.clone(),
            use_platform_key: Some(true),
            scopes: vec![],
            label: None,
            endpoint_url: None,
            requested_by: None,
            callback_url: None,
            expires_in: None,
        };
        for (enabled, assistant_personal, expected_lock) in [
            (false, true, false),
            (true, true, true),
            (true, false, false),
        ] {
            flags::set_platform_override(
                &f.state.db,
                flags::HOSTED_CONNECT_INTENT_FLAG_KEY,
                &flags::FlagTarget::User(f.owner.clone()),
                enabled,
                &f.owner,
            )
            .await
            .unwrap();
            let Json(created) = create_connect_link(
                State(f.state.clone()),
                test_auth_user(&f.owner),
                Json(input(assistant_personal)),
            )
            .await
            .unwrap();
            let stored = f
                .state
                .db
                .collection::<ConnectLink>(CONNECT_LINKS)
                .find_one(doc! {"_id":created.id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(stored.assistant_intent_locked, expected_lock);
            assert_eq!(stored.use_platform_key, Some(!assistant_personal));
        }
        let mut api = test_auth_user(&f.owner);
        api.auth_method = crate::mw::auth::AuthMethod::ApiKey;
        api.api_key_id = Some(f.chat.api_key_id.clone());
        assert!(
            create_connect_link(State(f.state.clone()), api, Json(input(true)))
                .await
                .is_err()
        );
        assert_eq!(
            f.state
                .db
                .collection::<ConnectLink>(CONNECT_LINKS)
                .count_documents(doc! {})
                .await
                .unwrap(),
            3
        );
        f.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn create_and_public_preview_handler_round_trip() {
        let Some(db) = connect_test_database("connect_link_handler_round_trip").await else {
            return;
        };
        let mut service: DownstreamService = dummy_service();
        service.id = uuid::Uuid::new_v4().to_string();
        service.slug = format!("connect-handler-{}", uuid::Uuid::new_v4());
        service.name = "Handler Test Service".to_string();
        service.requires_user_credential = true;
        service.token_exchange_config =
            Some(crate::services::channel_adapters::lark::lark_family_token_exchange_config());
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .expect("insert service");
        let state = test_app_state(db);
        let actor_id = uuid::Uuid::new_v4().to_string();

        let Json(created) = create_connect_link(
            State(state.clone()),
            test_auth_user(&actor_id),
            Json(CreateConnectLinkRequest {
                assistant_personal: false,
                scopes: Vec::new(),
                service_slug: service.slug.clone(),
                use_platform_key: None,
                label: Some("Agent setup".to_string()),
                endpoint_url: Some("https://gateway.example.test".to_string()),
                requested_by: Some("handler-test".to_string()),
                callback_url: None,
                expires_in: None,
            }),
        )
        .await
        .expect("create response");
        crate::api_docs::contract_tests::check_json(
            "/api/v1/connect-links",
            "post",
            "200",
            &serde_json::to_value(&created).unwrap(),
        );
        let token = created
            .connect_url
            .rsplit('/')
            .next()
            .expect("token path segment")
            .to_string();

        let Json(preview) = preview_connect_link(
            State(state),
            Ok(crate::mw::auth::OptionalAuthUser(None)),
            ConnectInfo("127.0.0.1:43123".parse().unwrap()),
            HeaderMap::new(),
            Json(PreviewConnectLinkRequest { token }),
        )
        .await
        .expect("preview response");
        let fields = preview.token_exchange_credential_fields.as_ref().unwrap();
        assert_eq!(
            fields
                .iter()
                .map(|field| field.name.as_str())
                .collect::<Vec<_>>(),
            ["app_id", "app_secret"]
        );
        assert!(!fields[0].secret);
        assert!(fields[1].secret);
        assert_eq!(preview.service_slug, service.slug);
        assert_eq!(preview.requested_by.as_deref(), Some("handler-test"));
        assert_eq!(
            preview.endpoint_url.as_deref(),
            Some("https://gateway.example.test")
        );
        assert_eq!(preview.status, "pending");
        // The hosted page validates timestamps with a Z-suffix-friendly
        // parser; keep the wire format UTC-suffixed, never offset form.
        for timestamp in [
            &created.expires_at,
            &preview.created_at,
            &preview.expires_at,
        ] {
            assert!(
                timestamp.ends_with('Z') && !timestamp.contains('+'),
                "wire timestamps must use the Z suffix, got {timestamp}"
            );
        }
    }

    #[tokio::test]
    async fn create_uses_authenticated_app_identity_and_registered_callback() {
        let Some(db) = connect_test_database("connect_link_handler_app_identity").await else {
            return;
        };
        let mut service: DownstreamService = dummy_service();
        service.id = uuid::Uuid::new_v4().to_string();
        service.slug = format!("connect-app-{}", uuid::Uuid::new_v4());
        service.name = "App Identity Service".to_string();
        service.requires_user_credential = true;
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .expect("insert service");
        let now = chrono::Utc::now();
        let callback_url = "desktop-app://connect/return";
        let app = OauthClient {
            token_issuer: None,
            id: uuid::Uuid::new_v4().to_string(),
            client_name: "Desktop App".to_string(),
            client_secret_hash: String::new(),
            redirect_uris: vec![callback_url.to_string()],
            allowed_scopes: "openid profile".to_string(),
            scope_provenance: Default::default(),
            grant_types: "authorization_code refresh_token".to_string(),
            client_type: "public".to_string(),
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
            created_by: Some("test".to_string()),
            created_at: now,
            updated_at: now,
        };
        db.collection::<OauthClient>(OAUTH_CLIENTS)
            .insert_one(&app)
            .await
            .expect("insert app");
        let state = test_app_state(db.clone());
        let actor_id = uuid::Uuid::new_v4().to_string();
        let mut auth = test_auth_user(&actor_id);
        auth.oauth_client_id = Some(app.id.clone());

        let Json(response) = create_connect_link(
            State(state.clone()),
            auth,
            Json(CreateConnectLinkRequest {
                assistant_personal: false,
                scopes: Vec::new(),
                service_slug: service.slug,
                use_platform_key: None,
                label: None,
                endpoint_url: None,
                requested_by: Some("untrusted body value".to_string()),
                callback_url: Some(callback_url.to_string()),
                expires_in: None,
            }),
        )
        .await
        .expect("create app link");
        let stored = db
            .collection::<ConnectLink>(CONNECT_LINKS)
            .find_one(mongodb::bson::doc! { "_id": response.id })
            .await
            .expect("read link")
            .expect("link exists");
        assert_eq!(stored.requesting_app_id.as_deref(), Some(app.id.as_str()));
        assert_eq!(stored.requested_by.as_deref(), Some("Desktop App"));
        assert_eq!(stored.callback_url.as_deref(), Some(callback_url));

        let raw_token = response
            .connect_url
            .rsplit('/')
            .next()
            .expect("raw token in connect URL")
            .to_string();
        let (_, Json(completed)) = complete_connect_link(
            State(state),
            test_auth_user(&actor_id),
            ConnectInfo("127.0.0.1:43129".parse().unwrap()),
            HeaderMap::new(),
            Json(CompleteConnectLinkRequest {
                name: None,
                token: raw_token,
                credential: Some("test-secret".to_string()),
                use_platform_key: None,
                endpoint_url: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                device_state: None,
            }),
        )
        .await
        .expect("complete app-created link");
        let provisioned = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(mongodb::bson::doc! {
                "_id": completed.user_service_id.expect("provisioned service id"),
            })
            .await
            .expect("read provisioned service")
            .expect("provisioned service");
        assert_eq!(provisioned.source_app_id.as_deref(), Some(app.id.as_str()));
    }

    #[tokio::test]
    async fn hosted_human_cancel_sets_terminal_callback() {
        let Some(db) = connect_test_database("connect_link_handler_hosted_cancel").await else {
            return;
        };
        let mut service: DownstreamService = dummy_service();
        service.id = uuid::Uuid::new_v4().to_string();
        service.slug = format!("connect-cancel-{}", uuid::Uuid::new_v4());
        service.name = "Hosted Cancel Service".to_string();
        service.requires_user_credential = true;
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .expect("insert service");
        let actor_id = uuid::Uuid::new_v4().to_string();
        let created = connect_link_service::create(
            &db,
            connect_link_service::CreateInput {
                assistant_intent_locked: false,
                scopes: Vec::new(),
                user_id: actor_id.clone(),
                service_slug: service.slug,
                use_platform_key: None,
                label: None,
                requested_by: None,
                callback_url: Some("https://desktop.example.test/return?flow=1".to_string()),
                ttl_secs: None,
                oauth_client_id: None,
                endpoint_url: None,
            },
        )
        .await
        .expect("create link");
        let state = test_app_state(db);

        let Json(cancelled) = cancel_hosted_connect_link(
            State(state.clone()),
            test_auth_user(&actor_id),
            ConnectInfo("127.0.0.1:43127".parse().unwrap()),
            HeaderMap::new(),
            Json(CancelHostedConnectLinkRequest {
                token: created.raw_token.clone(),
            }),
        )
        .await
        .expect("cancel hosted link");
        assert_eq!(cancelled.status, "cancelled");
        assert_eq!(cancelled.cancelled_here, Some(true));
        let Json(replayed) = cancel_hosted_connect_link(
            State(state),
            test_auth_user(&actor_id),
            ConnectInfo("127.0.0.1:43127".parse().unwrap()),
            HeaderMap::new(),
            Json(CancelHostedConnectLinkRequest {
                token: created.raw_token,
            }),
        )
        .await
        .expect("read the previous decline");
        assert_eq!(replayed.cancelled_here, Some(false));
        assert_eq!(replayed.callback_url, cancelled.callback_url);
        let callback = url::Url::parse(cancelled.callback_url.as_deref().expect("callback"))
            .expect("parse callback");
        assert_eq!(
            callback
                .query_pairs()
                .find(|(key, _)| key == "status")
                .map(|(_, value)| value.into_owned())
                .as_deref(),
            Some("cancelled")
        );
        assert_eq!(
            callback
                .query_pairs()
                .find(|(key, _)| key == "connect_link_id")
                .map(|(_, value)| value.into_owned())
                .as_deref(),
            Some(cancelled.id.as_str())
        );
    }

    #[tokio::test]
    async fn api_key_completion_is_owner_scoped_and_single_use() {
        let Some(db) = connect_test_database("connect_link_handler_complete").await else {
            return;
        };
        let mut service: DownstreamService = dummy_service();
        service.id = uuid::Uuid::new_v4().to_string();
        service.slug = format!("connect-complete-{}", uuid::Uuid::new_v4());
        service.name = "Completion Test Service".to_string();
        service.auth_method = "bearer".to_string();
        service.auth_key_name = "Authorization".to_string();
        service.requires_user_credential = true;
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .expect("insert service");
        let state = test_app_state(db.clone());
        let actor_id = uuid::Uuid::new_v4().to_string();
        let created = connect_link_service::create(
            &db,
            connect_link_service::CreateInput {
                assistant_intent_locked: false,
                scopes: Vec::new(),
                user_id: actor_id.clone(),
                service_slug: service.slug.clone(),
                use_platform_key: None,
                label: Some("Completion test".to_string()),
                requested_by: None,
                callback_url: None,
                ttl_secs: None,
                oauth_client_id: None,
                endpoint_url: None,
            },
        )
        .await
        .expect("create link");

        let denied = complete_connect_link(
            State(state.clone()),
            test_auth_user(&uuid::Uuid::new_v4().to_string()),
            ConnectInfo("127.0.0.1:43124".parse().unwrap()),
            HeaderMap::new(),
            Json(CompleteConnectLinkRequest {
                name: None,
                token: created.raw_token.clone(),
                credential: Some("test-secret".to_string()),
                use_platform_key: None,
                endpoint_url: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                device_state: None,
            }),
        )
        .await;
        assert!(matches!(denied, Err(AppError::ConnectLinkNotFound)));

        let (_, Json(completed)) = complete_connect_link(
            State(state.clone()),
            test_auth_user(&actor_id),
            ConnectInfo("127.0.0.1:43125".parse().unwrap()),
            HeaderMap::new(),
            Json(CompleteConnectLinkRequest {
                name: None,
                token: created.raw_token.clone(),
                credential: Some("test-secret".to_string()),
                use_platform_key: None,
                endpoint_url: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                device_state: None,
            }),
        )
        .await
        .expect("complete link");
        assert_eq!(completed.status, "completed");
        assert!(completed.user_service_id.is_some());
        let verification = completed
            .credential_verification
            .as_ref()
            .expect("saved API key projection");
        assert_eq!(verification.state, "not_verified");
        assert_eq!(verification.reason_code, "check_not_declared");

        let replay = complete_connect_link(
            State(state),
            test_auth_user(&actor_id),
            ConnectInfo("127.0.0.1:43126".parse().unwrap()),
            HeaderMap::new(),
            Json(CompleteConnectLinkRequest {
                name: None,
                token: created.raw_token,
                credential: Some("test-secret".to_string()),
                use_platform_key: None,
                endpoint_url: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                device_state: None,
            }),
        )
        .await;
        assert!(matches!(replay, Err(AppError::ConnectLinkAlreadyCompleted)));
    }
}
