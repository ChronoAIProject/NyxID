//! The issue response belongs only to the signed-in owner. In particular an
//! authenticated thread key or a delegated session cannot redeem the URL.
use crate::{
    AppState,
    errors::AppResult,
    mw::{
        auth::{AuthUser, require_first_party_human},
        browser_cookies::private_response,
    },
    services::{assistant_key_request as requests, audit_service},
};
use axum::{
    Json,
    extract::{Path, State},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Issue {}

#[derive(Serialize)]
struct Issued {
    id: String,
    full_key: Zeroizing<String>,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

pub async fn review(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Response> {
    require_first_party_human(&auth)?;
    let review = Box::pin(requests::review(&state.db, &auth.user_id.to_string(), &id)).await?;
    Ok(private_response(Json(review).into_response()))
}

pub async fn issue(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Json(_): Json<Issue>,
) -> AppResult<Response> {
    require_first_party_human(&auth)?;
    auth.ensure_write_scope()?;
    let result = Box::pin(requests::issue(
        &state.db,
        &state.encryption_keys,
        &auth.user_id.to_string(),
        &id,
    ))
    .await?;
    let issued = Issued {
        id: result.id,
        full_key: Zeroizing::new(result.full_key),
        expires_at: result.expires_at,
    };
    let _ = audit_service::log_actor_event(
        state.db.clone(),
        &audit_service::AuditActor::from_auth_user(&auth),
        "assistant_key_issued",
        Some(serde_json::json!({
            "request_id": id,
            "key_id": issued.id,
            "predecessor_id": result.rotation_predecessor_id,
        })),
    )
    .await;
    Ok(private_response(Json(issued).into_response()))
}
