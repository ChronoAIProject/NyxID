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

// Only the server's completed receipts identify registrations for a file.
// Loading settings never resumes a setup or sends a write.
pub(in crate::services::assistant_workspaces) async fn completed(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    id: &str,
) -> Result<(String, Vec<(String, String)>)> {
    Actor::Human(person).check(state, true).await?;
    let head = store::current(&state.db, &person.user.to_string(), id).await?;
    let run = head
        .creation
        .as_ref()
        .filter(|r| r.complete && !r.stopped)
        .ok_or(Error::Changed)?;
    if apply::result(run, "workspace", None) != Some(ws.as_str()) {
        return Err(Error::Refused);
    }
    let (_, payload) = store::open(state, &head, head.generation).await?;
    let plan: Plan = serde_json::from_value(payload["plan"].clone()).map_err(|_| Error::Changed)?;
    plan.validate(true)?;
    let runtime = apply::result(run, "runtime", None).ok_or(Error::Changed)?;
    let mut ids = Vec::new();
    for (i, a) in plan.agents.iter().enumerate() {
        if a.kind == schema::Kind::Connected && a.id.is_none() && a.name.is_some() {
            let step = run
                .steps
                .iter()
                .find(|s| s.kind == "register" && s.index == Some(i as i32))
                .ok_or(Error::Changed)?;
            ids.push((step.result.clone().ok_or(Error::Changed)?, step.key.clone()));
        }
    }
    if ids.is_empty() {
        return Err(Error::Changed);
    }
    Ok((runtime.into(), ids))
}
