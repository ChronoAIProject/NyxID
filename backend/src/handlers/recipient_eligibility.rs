use crate::{
    AppState,
    errors::{AppError, AppResult},
    mw::auth::{AuthMethod, AuthUser},
    services::recipient_eligibility::{self, Eligibility, Query},
};
use axum::{Json, extract::State};

#[derive(serde::Serialize, utoipa::ToSchema)]
#[schema(as = RecipientEligibilityResponse)]
pub struct Response {
    version: u32,
    issuer: String,
    subject: String,
    purpose: String,
    eligibility: Eligibility,
    observed_at: chrono::DateTime<chrono::Utc>,
    valid_until: chrono::DateTime<chrono::Utc>,
}

#[utoipa::path(post, path = "/api/v1/identity/recipient-eligibility", tag = "Identity",
    request_body = Query, responses((status = 200, body = Response),
    (status = 400, description = "Unsupported recipient query"),
    (status = 403, description = "Enrolled service account required"),
    (status = 503, description = "Authoritative eligibility unavailable")), security(("bearer_auth"=[])))]
pub async fn check(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(query): Json<Query>,
) -> AppResult<Json<Response>> {
    let account_id = auth.user_id.to_string();
    if auth.auth_method != AuthMethod::ServiceAccount
        || !state
            .config
            .recipient_eligibility_service_account_ids
            .contains(&account_id)
    {
        return Err(AppError::Forbidden(
            "Enrolled service account authority required".into(),
        ));
    }
    query.validate(&state.config.jwt_issuer)?;
    let observation = match tokio::time::timeout(
        std::time::Duration::from_secs(3),
        recipient_eligibility::observe(&state.db, &account_id, &auth.scope, &query),
    )
    .await
    {
        Ok(Ok(value)) => value,
        Ok(Err(error @ (AppError::Forbidden(_) | AppError::RateLimited))) => return Err(error),
        _ => return Err(AppError::RecipientEligibilityUnavailable),
    };
    Ok(Json(Response {
        version: 1,
        issuer: query.issuer,
        subject: query.subject,
        purpose: query.purpose,
        eligibility: observation.eligibility,
        observed_at: observation.observed_at,
        valid_until: observation.valid_until,
    }))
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
#[path = "recipient_eligibility_tests.rs"]
mod tests;
