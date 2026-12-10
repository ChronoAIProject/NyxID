use super::*;
use crate::errors::skill_draft::SkillDraftValidation as Diagnostic;
use crate::services::assistant_skill_authoring::{self as authoring, PublicationMode};
use serde_json::value::RawValue;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftEditBody {
    #[serde(default)]
    revision: Option<i64>,
    // Value would discard repeated members before the draft validator sees them.
    draft: Box<RawValue>,
}

impl DraftEditBody {
    fn into_edit_body(self) -> AppResult<EditBody> {
        let raw = self.draft.get();
        let maximum = authoring::validation::MAX_BYTES;
        if raw.len() > maximum {
            return Err(Diagnostic::size("draft", "bytes", maximum, raw.len()).into());
        }
        let draft = crate::unique_json::from_slice_with_max_depth(raw.as_bytes(), 3)
            .map_err(|_| Diagnostic::at("invalid_shape", "draft"))?;
        Ok(EditBody {
            revision: self.revision,
            draft,
        })
    }
}

pub async fn edit(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((agent_id, proposal_id)): Path<(String, String)>,
    Json(body): Json<EditBody>,
) -> AppResult<Json<serde_json::Value>> {
    save(
        state,
        auth,
        agent_id,
        proposal_id,
        body,
        PublicationMode::FollowAccessMode,
    )
    .await
}

pub async fn edit_draft(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((agent_id, proposal_id)): Path<(String, String)>,
    Json(body): Json<DraftEditBody>,
) -> AppResult<Json<serde_json::Value>> {
    crate::handlers::login_client_context::require_first_party_human(&auth)?;
    if body.revision.is_none() {
        return Err(AppError::BadRequest("A draft revision is required".into()));
    }
    save(
        state,
        auth,
        agent_id,
        proposal_id,
        body.into_edit_body()?,
        PublicationMode::ReviewOnly,
    )
    .await
}

async fn save(
    state: AppState,
    auth: AuthUser,
    agent_id: String,
    proposal_id: String,
    body: EditBody,
    mode: PublicationMode,
) -> AppResult<Json<Value>> {
    crate::handlers::login_client_context::require_first_party_human(&auth)?;
    let owner = auth.user_id.to_string();
    engine::require_enabled(&state.db, &owner).await?;
    if mode == PublicationMode::ReviewOnly {
        let agent = team::maintained_agent(&state.db, &owner, &agent_id).await?;
        if agent.user_id != owner {
            return Err(AppError::Forbidden(
                "The skill editor requires personal ownership".into(),
            ));
        }
    }
    let revision = body
        .revision
        .or_else(|| body.draft.get("revision").and_then(Value::as_i64))
        .unwrap_or(0);
    let draft = normalize_edit_draft(body.revision, body.draft);
    review::edit(&state, &owner, &agent_id, &proposal_id, revision, &draft).await?;
    // An edited authored draft gets a fresh review card in the conversation
    // of its last one (else NyxBot's home thread): the old card is bound to
    // the previous revision.
    if !authoring::is_authored(&state.db, &agent_id, &proposal_id).await? {
        return Ok(Json(json!({"status": "updated"})));
    }
    let chat = match authoring::latest_card_chat(&state.db, &owner, &proposal_id).await? {
        Some(chat) => chat,
        None => owner_chat(&state, &owner).await?,
    };
    let reader = crate::handlers::agent_skills::Reader {
        state: &state,
        person: &owner,
        thread_key: Some(&chat.api_key_id),
        scopes: None,
        chat: Some(std::sync::Arc::new(chat.clone())),
    };
    let card =
        authoring::raise_review_card(&state, &chat, &agent_id, &proposal_id, &reader, mode).await?;
    Ok(Json(json!({
        "status": "updated",
        "acknowledgement_id": card["acknowledgement_id"],
        "conversation_id": chat.conversation_id,
    })))
}
