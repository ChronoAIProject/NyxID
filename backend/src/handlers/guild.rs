use std::net::SocketAddr;
mod engine;
pub(crate) use engine::Engine;

use axum::{
    Extension, Json,
    extract::{ConnectInfo, Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    routing::{MethodRouter, post},
};

use crate::{
    AppState,
    errors::{AppError, AppResult},
    mw::auth::AuthUser,
    mw::rate_limit::{self, SharedPerIpRateLimiter},
    services::guild::{
        MAX_PUSH_BYTES, PUSH_TIMEOUT,
        ingress::{self, Rejection},
        registration,
    },
};

use crate::services::guild::worker::authorization::reviews;

#[derive(serde::Deserialize)]
pub(crate) struct Page {
    after: Option<String>,
}

pub(crate) async fn pending_reviews(
    State(state): State<AppState>,
    auth: AuthUser,
    axum::extract::Query(page): axum::extract::Query<Page>,
) -> AppResult<Json<reviews::Page>> {
    Box::pin(reviews::list(&state, &auth, page.after))
        .await
        .map(Json)
}

pub(crate) async fn review(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<(
    [(header::HeaderName, &'static str); 1],
    Json<reviews::Details>,
)> {
    let data = Box::pin(reviews::details(&state, &auth, &id)).await?;
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(data)))
}

pub(crate) async fn decide(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Json(answer): Json<reviews::Answer>,
) -> AppResult<StatusCode> {
    Box::pin(reviews::decide(&state, &auth, &id, answer)).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn selection(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<registration::Selection>> {
    registration::get(&state.db, &auth, &id).await.map(Json)
}

pub(crate) async fn share(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Json(choice): Json<registration::Choice>,
) -> AppResult<StatusCode> {
    registration::update(&state, &auth, &id, Some(choice)).await?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(serde::Deserialize)]
pub(crate) struct Version {
    generation: i64,
}

pub(crate) async fn withdraw_workspace(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, workspace)): Path<(String, guild_client::contract::ids::WorkspaceId)>,
    axum::extract::Query(version): axum::extract::Query<Version>,
) -> AppResult<StatusCode> {
    registration::withdraw(&state, &auth, &id, workspace, version.generation).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn withdraw(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<StatusCode> {
    registration::update(&state, &auth, &id, None).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) fn events(state: &AppState) -> MethodRouter<AppState> {
    let limiter = rate_limit::create_per_ip_rate_limiter(
        state.db.clone(),
        "guild_events_ip",
        state.config.rate_limit_per_ip_per_second,
        1,
    );
    post(receive).layer(Extension(limiter))
}

async fn receive(
    State(state): State<AppState>,
    Extension(limiter): Extension<SharedPerIpRateLimiter>,
    request: Request,
) -> StatusCode {
    match tokio::time::timeout(PUSH_TIMEOUT, admit(&state, &limiter, request)).await {
        Ok(Ok(())) => StatusCode::ACCEPTED,
        Ok(Err(status)) => status,
        Err(_) => {
            tracing::warn!("Guild event batch timed out before its receipts were stored");
            StatusCode::SERVICE_UNAVAILABLE
        }
    }
}

async fn admit(
    state: &AppState,
    limiter: &SharedPerIpRateLimiter,
    request: Request,
) -> Result<(), StatusCode> {
    let config = state.guild.as_ref().ok_or(StatusCode::NOT_FOUND)?;
    let (parts, body) = request.into_parts();
    let peer = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|peer| peer.0);
    rate_limit::enforce_public_ip_rate_limit(
        limiter,
        &parts.headers,
        peer,
        &state.config.trusted_proxy_ips,
        "/guild/events",
    )
    .await
    .map_err(|error| match error {
        AppError::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    })?
    .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;

    let declared = content_length(&parts.headers)?;
    let mut types = parts.headers.get_all(header::CONTENT_TYPE).iter();
    if !types
        .next()
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("application/cloudevents-batch+json"))
        || types.next().is_some()
    {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let bytes = super::body_limit::read_body(body, MAX_PUSH_BYTES, "Workspace events")
        .await
        .map_err(|error| match error {
            AppError::RequestBodyTooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
            _ => StatusCode::BAD_REQUEST,
        })?;
    if declared.is_some_and(|length| length != bytes.len()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    ingress::receive(&state.db, config, &parts.headers, &bytes)
        .await
        .map_err(|error| match error {
            Rejection::Unauthorized => StatusCode::UNAUTHORIZED,
            Rejection::Invalid => StatusCode::BAD_REQUEST,
            Rejection::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        })
}

fn content_length(headers: &HeaderMap) -> Result<Option<usize>, StatusCode> {
    let mut lengths = headers.get_all(header::CONTENT_LENGTH).iter();
    let Some(length) = lengths.next() else {
        return Ok(None);
    };
    if lengths.next().is_some() || headers.contains_key(header::TRANSFER_ENCODING) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let length = length
        .to_str()
        .ok()
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<usize>().ok())
        .ok_or(StatusCode::BAD_REQUEST)?;
    if length > MAX_PUSH_BYTES {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    Ok(Some(length))
}

#[cfg(test)]
mod tests;
