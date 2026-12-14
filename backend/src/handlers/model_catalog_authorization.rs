use crate::{
    AppState,
    errors::{AppError, AppResult},
    mw::auth::{AuthMethod, AuthUser},
    services::{
        approval_service, key_service, model_catalog_authorization, operation_descriptor,
        proxy_authorization,
    },
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use chrono::{DateTime, Utc};
use mongodb::{
    bson::doc,
    options::{CollectionOptions, ReadConcern, ReadPreference, SelectionCriteria},
};

#[derive(serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = ModelCatalogAuthorizationRequest)]
pub struct Query {
    version: u32,
    connection_id: String,
}

#[derive(Clone, Copy, serde::Serialize, utoipa::ToSchema, PartialEq)]
#[schema(as=ModelCatalogAuthorizationStatus)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Allow,
    Deny,
    Unknown,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
#[schema(as=ModelCatalogAuthorizationObservation)]
pub struct Observation {
    version: u32,
    status: Status,
    reason: &'static str,
    issuer: String,
    subject: String,
    credential_kind: &'static str,
    credential_id: String,
    parent_key_id: Option<String>,
    connection_id: String,
    operation: &'static str,
    observed_at: DateTime<Utc>,
    credential_expires_at: Option<DateTime<Utc>>,
    service_id: Option<String>,
    service_credential_id: Option<String>,
    service_credential_epoch: Option<i64>,
    service_credential_expires_at: Option<DateTime<Utc>>,
}

#[derive(serde::Deserialize)]
struct Expiration {
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    expires_at: Option<DateTime<Utc>>,
}

async fn expiration(
    state: &AppState,
    collection: &str,
    filter: mongodb::bson::Document,
) -> AppResult<Option<DateTime<Utc>>> {
    state
        .db
        .collection_with_options::<Expiration>(
            collection,
            CollectionOptions::builder()
                .read_concern(ReadConcern::linearizable())
                .selection_criteria(SelectionCriteria::ReadPreference(ReadPreference::Primary))
                .build(),
        )
        .find_one(filter)
        .max_time(std::time::Duration::from_secs(1))
        .await?
        .map(|r| r.expires_at)
        .ok_or_else(|| AppError::CredentialUnavailable("Caller authority unavailable".into()))
}

async fn caller_expiration(
    state: &AppState,
    auth: &AuthUser,
    headers: &HeaderMap,
) -> AppResult<Option<DateTime<Utc>>> {
    match auth.auth_method {
        AuthMethod::ApiKey => {
            let id = auth
                .api_key_id
                .as_deref()
                .ok_or_else(|| AppError::Forbidden("Credential binding unavailable".into()))?;
            let parent = expiration(
                state,
                crate::models::api_key::COLLECTION_NAME,
                doc! {"_id":id,"user_id":auth.user_id.to_string(),"is_active":true},
            )
            .await?;
            if let Some(child) = &auth.api_key_credential_id {
                let child = expiration(
                    state,
                    crate::models::api_key_credential::COLLECTION_NAME,
                    doc! {"_id":child,"api_key_id":id,"is_active":true,"revoked_at":null},
                )
                .await?;
                Ok(parent.into_iter().chain(child).min())
            } else {
                Ok(parent)
            }
        }
        AuthMethod::Session => {
            let id = auth
                .session_id
                .ok_or_else(|| AppError::Forbidden("Session binding unavailable".into()))?;
            expiration(
                state,
                crate::models::session::COLLECTION_NAME,
                doc! {"_id":id.to_string(),"user_id":auth.user_id.to_string(),"revoked":false},
            )
            .await
        }
        _ => {
            let raw = headers
                .get(axum::http::header::AUTHORIZATION)
                .and_then(|h| h.to_str().ok())
                .and_then(|h| h.split_once(' '))
                .map(|(_, token)| token)
                .ok_or_else(|| AppError::Forbidden("Credential binding unavailable".into()))?;
            let claims = crate::crypto::jwt::verify_token(&state.jwt_keys, &state.config, raw)?;
            if Some(claims.jti.as_str()) != auth.token_jti.as_deref() {
                return Err(AppError::Forbidden("Credential binding unavailable".into()));
            }
            Ok(DateTime::from_timestamp(claims.exp, 0))
        }
    }
}

#[utoipa::path(post, path="/api/v1/llm/catalog-authorization", tag="LLM Gateway",
    request_body=Query, responses((status=200, body=Observation), (status=503, body=Observation)),
    security(("bearer_auth"=[])))]
pub async fn observe(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    Json(query): Json<Query>,
) -> AppResult<impl IntoResponse> {
    if query.version != 1 || uuid::Uuid::parse_str(&query.connection_id).is_err() {
        return Err(AppError::ValidationError(
            "A supported version and connection UUID are required".into(),
        ));
    }
    let credential_id = auth
        .api_key_credential_id
        .clone()
        .or_else(|| auth.api_key_id.clone())
        .or_else(|| auth.token_jti.clone())
        .or_else(|| auth.session_id.map(|s| s.to_string()))
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::Forbidden("Credential binding unavailable".into()))?;
    let kind = match auth.auth_method {
        AuthMethod::Session => "session",
        AuthMethod::ApiKey => "api_key",
        AuthMethod::AccessToken => "access_token",
        AuthMethod::Delegated => "delegated",
        _ => "unsupported",
    };
    let mut response = Observation {
        version: 1,
        status: Status::Unknown,
        reason: "authority_unavailable",
        issuer: state.config.jwt_issuer.clone(),
        subject: auth.user_id.to_string(),
        credential_kind: kind,
        credential_id,
        parent_key_id: auth.api_key_id.clone(),
        connection_id: query.connection_id,
        operation: "models:read",
        observed_at: Utc::now(),
        credential_expires_at: None,
        service_id: None,
        service_credential_id: None,
        service_credential_epoch: None,
        service_credential_expires_at: None,
    };
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        evaluate(&state, &auth, &headers, &mut response),
    )
    .await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            (response.status, response.reason) = classify(error);
        }
        Err(_) => {
            response.status = Status::Unknown;
            response.reason = "authority_unavailable";
        }
    }
    response.observed_at = Utc::now();
    if response.status == Status::Allow
        && response
            .credential_expires_at
            .is_some_and(|e| e <= response.observed_at)
    {
        response.status = Status::Deny;
        response.reason = "credential_expired";
    }
    Ok((
        if response.status == Status::Unknown {
            StatusCode::SERVICE_UNAVAILABLE
        } else {
            StatusCode::OK
        },
        Json(response),
    ))
}

async fn evaluate(
    state: &AppState,
    auth: &AuthUser,
    headers: &HeaderMap,
    response: &mut Observation,
) -> AppResult<()> {
    if matches!(
        auth.auth_method,
        AuthMethod::Relay | AuthMethod::ServiceAccount
    ) || auth.assistant_chat.is_some()
        || auth.org_agent_access.is_some()
        || auth.execution_permission.is_some()
    {
        response.reason = "credential_route_unsupported";
        return Ok(());
    }
    crate::services::key_service::require_ordinary_purpose(auth.api_key_purpose)?;
    let db = state.db.client().database_with_options(
        state.db.name(),
        mongodb::options::DatabaseOptions::builder()
            .selection_criteria(SelectionCriteria::ReadPreference(ReadPreference::Primary))
            .build(),
    );
    if auth.ensure_llm_proxy_access().is_err() {
        response.status = Status::Deny;
        response.reason = "insufficient_scope";
        return Ok(());
    }
    response.credential_expires_at = caller_expiration(state, auth, headers).await?;
    if !crate::services::coordination_service::RateWindowStore::admit(
        &db,
        "model_catalog_authorization",
        &response.subject,
        60,
        std::time::Duration::from_secs(60),
    )
    .await?
    .allowed
    {
        response.reason = "observation_rate_limited";
        return Ok(());
    }
    let authority =
        model_catalog_authorization::read(&db, &response.subject, &response.connection_id).await?;
    let resolved = &authority.resolution;
    key_service::ensure_api_key_service_scope(
        (!auth.allow_all_services).then_some(auth.allowed_service_ids.as_slice()),
        &[
            resolved.user_service_id.clone(),
            authority.catalog_id.clone(),
        ],
    )?;
    let operation = crate::services::agent_operation_scope_service::resolve_llm_operation_scope(
        &db,
        auth,
        Some(&resolved.user_service_id),
        &authority.catalog_id,
        "GET",
        "models",
        crate::services::agent_operation_scope_service::GuestHttpContext::default(),
        false,
    )
    .await?;
    operation.check_outbound(auth, "GET", "models", None, &[], None)?;
    proxy_authorization::authorize_proxy_operation(
        &resolved.target.service,
        "GET",
        &proxy_authorization::CanonicalPath::from_mcp_built("models")?,
    )?;
    if let Some(key) = &auth.api_key_id
        && crate::services::proxy_service::read_agent_credential_override_identity(
            &db,
            &response.subject,
            key,
            &resolved.user_service_id,
            &resolved.target,
        )
        .await?
        .is_some()
    {
        response.reason = "credential_route_unsupported";
        return Ok(());
    }
    let descriptor = operation_descriptor::build_llm_descriptor("GET", "models", None);
    let policy = approval_service::resolve_org_aware_approval(
        &db,
        &response.subject,
        &authority.owner,
        &authority.catalog_id,
        &descriptor,
        resolved.is_auto_connected,
        auth.api_key_id.as_deref(),
    )
    .await?;
    if policy.effect == crate::models::service_approval_config::ApprovalEffect::Deny {
        response.status = Status::Deny;
        response.reason = "operation_denied";
        return Ok(());
    }
    response.service_id = Some(authority.catalog_id);
    response.service_credential_id = authority.credential_id;
    response.service_credential_epoch = authority.credential_epoch;
    response.service_credential_expires_at = authority.credential_expires_at;
    if policy.required {
        response.reason = "approval_required";
    } else if authority.needs_refresh {
        response.reason = "credential_refresh_required";
    } else if response
        .service_credential_expires_at
        .is_some_and(|e| e <= Utc::now())
    {
        response.status = Status::Deny;
        response.reason = "credential_expired";
    } else {
        response.status = Status::Allow;
        response.reason = "authorized";
    }
    Ok(())
}

fn classify(error: AppError) -> (Status, &'static str) {
    match error {
        AppError::NotFound(_) => (Status::Deny, "service_unavailable"),
        AppError::CredentialUnavailable(_) => (Status::Deny, "credential_unavailable"),
        AppError::TokenExpired => (Status::Deny, "credential_expired"),
        AppError::ApiKeyScopeForbidden(_)
        | AppError::Forbidden(_)
        | AppError::ForbiddenWithGuidance { .. }
        | AppError::OrgRoleInsufficient(_) => (Status::Deny, "operation_denied"),
        AppError::BadRequest(_) | AppError::ValidationError(_) => {
            (Status::Unknown, "route_unsupported")
        }
        AppError::Conflict(_) => (Status::Unknown, "authority_changed"),
        _ => (Status::Unknown, "authority_unavailable"),
    }
}

pub async fn no_store(
    request: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-store"),
    );
    response
}

#[cfg(test)]
#[path = "model_catalog_authorization_tests.rs"]
mod tests;
