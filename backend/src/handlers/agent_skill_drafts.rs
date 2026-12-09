use axum::{
    Json,
    extract::{Path, State},
};
use serde::Serialize;

use crate::{
    AppState,
    errors::{AppError, AppResult},
    mw::auth::AuthUser,
    services::{
        assistant_nyxagent as engine, assistant_skill_authoring as authoring,
        assistant_team_service as team,
    },
};

#[derive(Serialize)]
pub struct DraftResponse {
    pub proposal_id: String,
}

pub async fn open(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((agent_id, skill_id)): Path<(String, String)>,
    Json(selection): Json<authoring::DraftSelection>,
) -> AppResult<Json<DraftResponse>> {
    super::login_client_context::require_first_party_human(&auth)?;
    let owner = auth.user_id.to_string();
    engine::require_enabled(&state.db, &owner).await?;
    if !authoring::enabled(&state.db, &owner).await? {
        return Err(AppError::Forbidden(
            "Agent skill authoring is not enabled".into(),
        ));
    }
    let agent = team::maintained_agent(&state.db, &owner, &agent_id).await?;
    if agent.user_id != owner {
        return Err(AppError::Forbidden(
            "The skill editor requires personal ownership".into(),
        ));
    }
    let chat = super::assistant_agent_learning::owner_chat(&state, &owner).await?;
    let reader = super::agent_skills::Reader {
        state: &state,
        person: &owner,
        thread_key: None,
        scopes: None,
        chat: None,
    };
    let result =
        authoring::open_improve_draft(&state, &chat, &agent_id, &skill_id, &selection, &reader)
            .await?;
    let proposal_id = result["proposal_id"].as_str().ok_or_else(|| {
        AppError::Internal("Skill editor did not return a proposal identifier".into())
    })?;
    Ok(Json(DraftResponse {
        proposal_id: proposal_id.to_owned(),
    }))
}
