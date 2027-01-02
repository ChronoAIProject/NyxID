use crate::{
    AppState,
    errors::{AppError, AppResult},
    mw::auth::AuthUser,
    services::{
        audit_service::AuditActor,
        oauth_app_consent::{Browser, after_press::Press, page},
    },
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;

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
    service_ids: Vec<String>,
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
    let review = page::prepare(
        &state,
        browser(&state, &auth, &headers)?,
        &body.client_id,
        &body.service_ids,
    )
    .await;
    let headers = [(header::CACHE_CONTROL, "no-store")];
    match review {
        Ok(value) => Ok((headers, Json(value)).into_response()),
        Err(AppError::Conflict(message)) if message == page::UNAVAILABLE => {
            let mut error = page::unavailable().response_body();
            error.message = message;
            error.details = Some(serde_json::json!({"service_unavailable":true}));
            Ok((StatusCode::CONFLICT, headers, Json(error)).into_response())
        }
        Err(error) => Err(error),
    }
}

pub(crate) async fn allow(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    Json(body): Json<Decision>,
) -> AppResult<Response> {
    let press = page::allow(
        &state,
        browser(&state, &auth, &headers)?,
        &body.review,
        body.service_ids,
        &AuditActor::from_auth_user(&auth),
    )
    .await?;
    Ok(finish(&state, &auth, press, StatusCode::NO_CONTENT.into_response()).await)
}

pub(crate) const ACCESS_HEADER: &str = "x-nyxid-app-access";

fn with_access(mut response: Response, outcome: String) -> Response {
    if let Ok(mut value) = outcome.parse::<axum::http::HeaderValue>() {
        value.set_sensitive(true);
        response.headers_mut().insert(ACCESS_HEADER, value);
    }
    crate::mw::browser_cookies::private_response(response)
}

pub(crate) async fn finish(
    state: &AppState,
    auth: &AuthUser,
    press: Press,
    response: Response,
) -> Response {
    with_access(response, Box::pin(press.notify(state, auth)).await)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Retry {
    retry_id: uuid::Uuid,
}

pub(crate) async fn retry(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    Json(body): Json<Retry>,
) -> AppResult<Response> {
    let browser = browser(&state, &auth, &headers)?;
    let outcome = match Press::take(&state.db, browser, body.retry_id).await {
        Ok(press) => Box::pin(press.notify(&state, &auth)).await,
        Err(_) => "pending".into(),
    };
    let status = if outcome == "ready" {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::ACCEPTED
    };
    Ok(with_access(status.into_response(), outcome))
}

#[cfg(test)]
mod tests;
