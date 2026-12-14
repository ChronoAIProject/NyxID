use crate::{
    AppState,
    errors::{AppError, AppResult},
    mw::auth::{AuthMethod, AuthUser},
    services::model_catalog_authorization::{self, DecisionStatus as Status},
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use chrono::{DateTime, Utc};

#[derive(serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = ModelCatalogAuthorizationRequest)]
pub struct Query {
    version: u32,
    connection_id: String,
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

fn token_expiration(
    state: &AppState,
    auth: &AuthUser,
    headers: &HeaderMap,
) -> AppResult<Option<DateTime<Utc>>> {
    if !matches!(
        auth.auth_method,
        AuthMethod::AccessToken | AuthMethod::Delegated
    ) {
        return Ok(None);
    }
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
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let expiration = token_expiration(&state, &auth, &headers)?;
        model_catalog_authorization::observe(&state.db, &auth, &response.connection_id, expiration)
            .await
    })
    .await;
    match result {
        Ok(Ok(decision)) => {
            response.status = decision.status;
            response.reason = decision.reason;
            response.credential_expires_at = decision.credential_expires_at;
            response.service_id = decision.service_id;
            response.service_credential_id = decision.service_credential_id;
            response.service_credential_epoch = decision.service_credential_epoch;
            response.service_credential_expires_at = decision.service_credential_expires_at;
        }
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
