//! A private chat may prepare a departure. Only a live human session sends it.
use super::*;
use crate::services::{
    assistant_acknowledgement_service as acks, assistant_continuation::canonical_digest,
};
use guild_client::contract::ids::WorkspaceId;

fn deployment(state: &AppState) -> Result<String> {
    let config = state.workspaces.as_ref().ok_or(Error::Refused)?;
    Ok(canonical_digest(&json!([config.base, config.client_id])))
}

pub(super) async fn prepare(state: &AppState, chat: &ChatAuthority, args: &Value) -> Result<Value> {
    let actor = Actor::Chat(chat);
    let ws: WorkspaceId =
        serde_json::from_value(args["workspace_id"].clone()).map_err(|_| Error::Invalid)?;
    let directory = Box::pin(super::super::operations::setup_directory(
        state, actor, true,
    ))
    .await?;
    if !directory["workspaces"].as_array().is_some_and(|rows| {
        rows.iter()
            .any(|p| p["id"] == ws.as_str() && p["entered"] == true)
    }) {
        return Err(if directory["partial"] == true {
            Error::Unavailable
        } else {
            Error::Refused
        });
    }
    actor.check(state, true).await?;
    let mode = acks::effective_access_mode(&state.db, chat).await?;
    intent::prepare(
        state,
        chat,
        args,
        &deployment(state)?,
        mode,
        intent::Kind::Leave,
    )
    .await
}

pub(in crate::services::assistant_workspaces) async fn load(
    state: &AppState,
    person: Person,
    id: &str,
) -> Result<(WorkspaceId, intent::Intent)> {
    Actor::Human(person).check(state, true).await?;
    let action = intent::open(state, person, id, true).await?;
    if action.payload["deployment"] != deployment(state)? {
        return Err(Error::Changed);
    }
    let ws = serde_json::from_value(action.payload["args"]["workspace_id"].clone())
        .map_err(|_| Error::Missing)?;
    Ok((ws, action))
}
