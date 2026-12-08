//! First-party owner upload ingress; separate, strictly thread-key image egress.
use super::login_client_context::require_first_party_human;
use crate::{
    AppState,
    errors::{AppError, AppResult},
    mw::auth::AuthUser,
    services::{
        assistant_nyxagent as engine, assistant_team_service as team,
        assistant_upload_service as uploads,
    },
};
use axum::{
    Json,
    body::Body,
    extract::{Path, State},
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    pub agent_id: Option<String>,
}

pub async fn draft(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(body): Json<Draft>,
) -> AppResult<Json<Value>> {
    require_first_party_human(&auth)?;
    let user = auth.user_id.to_string();
    engine::require_enabled(&state.db, &user).await?;
    let agent = match body.agent_id {
        Some(id) => team::agent(&state.db, &user, &id).await?,
        None => team::ensure_nyxbot(&state.db, &user).await?,
    };
    if agent.destroyed_at.is_some() {
        return Err(AppError::Forbidden("Agent was destroyed".into()));
    }
    let mut session = state.db.client().start_session().await?;
    session.start_transaction().await?;
    let row = Box::pin(team::create_thread_for(
        &state.db,
        &state.encryption_keys,
        &user,
        &agent,
        "New conversation",
        &mut session,
    ))
    .await?;
    session.commit_transaction().await?;
    Ok(Json(json!({"id":row.id})))
}

pub async fn upload(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(scope): Path<String>,
    request: Request<Body>,
) -> AppResult<(
    StatusCode,
    Json<super::assistant_nyxagent::AttachmentResponse>,
)> {
    require_first_party_human(&auth)?;
    let user = auth.user_id.to_string();
    engine::require_enabled(&state.db, &user).await?;
    let access = uploads::owner_scope(&state.db, &user, &scope).await?;
    uploads::admit(&state.db, &user).await?;
    let reservation =
        uploads::byte_budget::reserve(crate::services::attachment_extraction::MAX_BYTES).await?;
    let encoded = request
        .headers()
        .get("x-attachment-name")
        .and_then(|v| v.to_str().ok())
        .filter(|v| v.len() <= 1024);
    let name = encoded
        .map(urlencoding::decode)
        .transpose()
        .map_err(|_| AppError::BadRequest("Invalid display filename".into()))?
        .map(|name| name.into_owned());
    let bytes = axum::body::to_bytes(request.into_body(), reservation.payload_limit)
        .await
        .map_err(|_| AppError::BadRequest("Attachment exceeds 20 MiB.".into()))?;
    let payload = bytes.to_vec();
    drop(bytes);
    let item = Box::pin(uploads::upload_named_authorized(
        &state.db,
        &state.encryption_keys,
        &user,
        &scope,
        name.as_deref(),
        payload,
        access,
    ))
    .await?;
    Ok((StatusCode::CREATED, Json(item.into())))
}

pub async fn remove(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((scope, id)): Path<(String, String)>,
) -> AppResult<StatusCode> {
    require_first_party_human(&auth)?;
    uploads::pending_delete(&state.db, &auth.user_id.to_string(), &scope, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn group_content(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((scope, id)): Path<(String, String)>,
) -> AppResult<Response> {
    require_first_party_human(&auth)?;
    let result = uploads::owner_read(
        &state.db,
        &state.encryption_keys,
        &auth.user_id.to_string(),
        &scope,
        &id,
    )
    .await;
    let (mime, bytes) = match result {
        Ok(value) => value,
        Err(AppError::NotFound(_)) => {
            engine::read_group_tool_attachment(
                &state.db,
                &state.encryption_keys,
                &auth.user_id.to_string(),
                &scope,
                &id,
            )
            .await?
        }
        Err(error) => return Err(error),
    };
    content(mime, bytes)
}

pub async fn thread_image(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Response> {
    if !matches!(auth.auth_method, crate::mw::auth::AuthMethod::ApiKey) {
        return Err(AppError::Forbidden("A thread Agent Key is required".into()));
    }
    auth.ensure_live_assistant_turn(&state.db, "/assistant-attachments/{id}/content")
        .await?;
    let chat = auth
        .assistant_chat
        .as_ref()
        .map(std::sync::Arc::as_ref)
        .ok_or_else(|| AppError::Forbidden("A thread Agent Key is required".into()))?;
    // Retain the egress byte reservation with the actual HTTP buffer.
    let reservation =
        uploads::byte_budget::reserve(crate::services::attachment_extraction::MAX_BYTES).await?;
    let (mime, bytes) =
        uploads::chat_bytes(&state.db, &state.encryption_keys, chat, &id, true).await?;
    let mut response = content(mime, zeroize::Zeroizing::new(Vec::new()))?;
    *response.body_mut() = Body::from(bytes::Bytes::from_owner(ReservedContent {
        bytes,
        _reservation: reservation,
    }));
    Ok(response)
}

struct ReservedContent {
    bytes: zeroize::Zeroizing<Vec<u8>>,
    _reservation: uploads::byte_budget::ByteReservation,
}
impl AsRef<[u8]> for ReservedContent {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

fn content(mime: String, bytes: zeroize::Zeroizing<Vec<u8>>) -> AppResult<Response> {
    let mut response = bytes::Bytes::from_owner(bytes).into_response();
    for (key, value) in [
        ("content-type", mime.as_str()),
        ("cache-control", "private, no-store"),
        ("x-content-type-options", "nosniff"),
        ("content-disposition", "attachment"),
        ("content-security-policy", "default-src 'none'; sandbox"),
    ] {
        response.headers_mut().insert(
            key,
            value
                .parse()
                .map_err(|_| AppError::Internal("Attachment header".into()))?,
        );
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn assistant_upload_routes_refuse_non_human_credentials_before_reading_body() {
        let state = crate::test_utils::test_app_state_no_db().await;
        let owner = "12345678-1234-4123-8123-123456789012";
        for kind in ["api_key", "oauth", "delegated"] {
            let mut auth = crate::test_utils::test_auth_user(owner);
            match kind {
                "api_key" => auth.api_key_id = Some("key".into()),
                "oauth" => auth.oauth_client_id = Some("client".into()),
                _ => auth.acting_client_id = Some("client".into()),
            }
            let result = upload(
                State(state.clone()),
                auth,
                Path("nyxa-00000000000000000000000000000000".into()),
                Request::new(Body::empty()),
            )
            .await;
            assert!(result.is_err_and(|error| error.is_forbidden()));
        }
    }
}
