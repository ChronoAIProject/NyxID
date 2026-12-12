use super::login_client_context::require_first_party_human;
use crate::{
    AppState, errors::AppResult, mw::auth::AuthUser, services::assistant_channel_media::handoff,
};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};

pub async fn get(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<handoff::Settings>> {
    require_first_party_human(&auth)?;
    Ok(Json(
        handoff::settings(&state.db, &auth.user_id.to_string(), &id).await?,
    ))
}

pub async fn save(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Json(input): Json<handoff::Destination>,
) -> AppResult<StatusCode> {
    require_first_party_human(&auth)?;
    handoff::configure(&state, &auth.user_id.to_string(), &id, Some(input)).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn clear(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<StatusCode> {
    require_first_party_human(&auth)?;
    handoff::configure(&state, &auth.user_id.to_string(), &id, None).await?;
    Ok(StatusCode::NO_CONTENT)
}
