use crate::{
    AppState,
    errors::{AppError, AppResult},
    mw::auth::AuthUser,
    services::{
        audit_service::AuditActor,
        oauth_app_consent::{self, Browser},
    },
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};
use serde::Deserialize;

const PAGE: &str = "app-consent-page";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    client_id: String,
    service_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Decision {
    review: String,
}

pub(crate) fn browser(
    state: &AppState,
    auth: &AuthUser,
    headers: &HeaderMap,
) -> AppResult<Browser> {
    let mut origins = headers.get_all(header::ORIGIN).iter();
    if !origins
        .next()
        .and_then(|v| v.to_str().ok())
        .is_some_and(|origin| state.config.frontend_origin_allowed(origin))
        || origins.next().is_some()
        || headers.get("sec-fetch-dest").is_some_and(|v| v != "empty")
    {
        return Err(AppError::Forbidden("Cross-site request blocked".into()));
    }
    Browser::authenticated(auth)
}

pub(crate) async fn prepare(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    Json(body): Json<Request>,
) -> AppResult<impl IntoResponse> {
    let review = oauth_app_consent::prepare(
        &state,
        browser(&state, &auth, &headers)?,
        &body.client_id,
        &body.service_ids,
        PAGE,
    )
    .await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(review)))
}

pub(crate) async fn allow(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    Json(body): Json<Decision>,
) -> AppResult<StatusCode> {
    let approval = oauth_app_consent::verify(
        &state,
        browser(&state, &auth, &headers)?,
        PAGE,
        &body.review,
    )?;
    approval
        .allow(&state.db, &AuditActor::from_auth_user(&auth))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests;
