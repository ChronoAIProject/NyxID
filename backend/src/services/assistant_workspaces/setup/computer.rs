//! The model has no signed-in session. Open the settings picker in the
//! owner's chat and use the same person-only reads as the workspace page.
use super::*;
use crate::services::{
    assistant_acknowledgement_service as acks, assistant_continuation::canonical_digest,
};
use guild_client::contract::ids::WorkspaceId;

fn deployment(state: &AppState) -> Result<String> {
    let config = state.workspaces.as_ref().ok_or(Error::Refused)?;
    Ok(canonical_digest(&json!([
        config.base,
        config.client_id,
        runner_client(state)?
    ])))
}

pub(super) async fn prepare(
    state: &AppState,
    chat: &ChatAuthority,
    name: &str,
    args: &Value,
) -> Result<Value> {
    let target = deployment(state)?;
    let actor = Actor::Chat(chat);
    let ws: WorkspaceId =
        serde_json::from_value(args["workspace_id"].clone()).map_err(|_| Error::Invalid)?;
    let kind = if name == "workspace_add_computer" {
        match (args["name"].as_str(), args["heca"] == true) {
            (None, true) => {}
            (Some(name), false)
                if name.trim() == name
                    && guild_client::contract::common::name_problem(name).is_none() => {}
            _ => return Err(Error::Invalid),
        }
        intent::Kind::AddComputer
    } else {
        intent::Kind::Computer
    };
    let directory = Box::pin(super::super::operations::setup_directory(
        state, actor, true,
    ))
    .await?;
    if !directory["workspaces"].as_array().is_some_and(|rows| {
        rows.iter().any(|p| {
            p["id"] == ws.as_str()
                && p["entered"] == true
                && p["state"] == "active"
                && matches!(p["role"].as_str(), Some("member" | "admin" | "owner"))
        })
    }) {
        return Err(if directory["partial"] == true {
            Error::Unavailable
        } else {
            Error::Refused
        });
    }
    actor.check(state, true).await?;
    let mode = acks::effective_access_mode(&state.db, chat).await?;
    intent::prepare(state, chat, args, &target, mode, kind).await
}

pub(in crate::services::assistant_workspaces) async fn load(
    state: &AppState,
    person: Person,
    id: &str,
) -> Result<(WorkspaceId, intent::Intent)> {
    let action = intent::open_for(state, person, id, intent::Kind::Computer).await?;
    if action.payload["deployment"] != deployment(state)? {
        return Err(Error::Changed);
    }
    let ws = serde_json::from_value(action.payload["args"]["workspace_id"].clone())
        .map_err(|_| Error::Missing)?;
    Ok((ws, action))
}
