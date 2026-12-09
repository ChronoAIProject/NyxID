use super::*;

pub async fn edit(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((agent_id, proposal_id)): Path<(String, String)>,
    Json(body): Json<EditBody>,
) -> AppResult<Json<serde_json::Value>> {
    crate::handlers::login_client_context::require_first_party_human(&auth)?;
    let owner = auth.user_id.to_string();
    engine::require_enabled(&state.db, &owner).await?;
    let revision = body
        .revision
        .or_else(|| body.draft.get("revision").and_then(Value::as_i64))
        .unwrap_or(0);
    let draft = normalize_edit_draft(body.revision, body.draft);
    review::edit(&state, &owner, &agent_id, &proposal_id, revision, &draft).await?;
    // An edited authored draft gets a fresh review card in the conversation
    // of its last one (else NyxBot's home thread): the old card is bound to
    // the previous revision.
    use crate::services::assistant_skill_authoring as authoring;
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
        authoring::raise_review_card(&state, &chat, &agent_id, &proposal_id, &reader).await?;
    Ok(Json(json!({
        "status": "updated",
        "acknowledgement_id": card["acknowledgement_id"],
        "conversation_id": chat.conversation_id,
    })))
}
