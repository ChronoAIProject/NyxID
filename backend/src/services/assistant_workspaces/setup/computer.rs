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

// The role and coding tool can change independently. A suggestion can
// change the selected program, but never the permissions in the file.
pub(super) fn preferences(plan: &mut Value, prior: Option<&Value>, edit: bool) -> Result<Value> {
    let mut prefs = serde_json::Map::new();
    for agent in plan["agents"].as_array_mut().ok_or(Error::Invalid)? {
        if agent["kind"] != "connected" || !agent["id"].is_null() {
            continue;
        }
        let name = agent["ref"].as_str().ok_or(Error::Invalid)?.to_owned();
        let mut pref = serde_json::Map::new();
        for field in ["program", "repository_access"] {
            if let Some(v) = agent.as_object_mut().and_then(|a| a.remove(field)) {
                pref.insert(field.into(), v);
            }
        }
        if !pref.is_empty() {
            prefs.insert(name, Value::Object(pref));
        } else if edit && let Some(old) = prior.and_then(|p| p["computer_preferences"].get(&name)) {
            prefs.insert(name, old.clone());
        }
    }
    Ok(if prefs.is_empty() {
        Value::Null
    } else {
        Value::Object(prefs)
    })
}

pub(super) fn describe(plan: &mut Value, prefs: &Value) {
    for agent in plan["agents"].as_array_mut().into_iter().flatten() {
        if let Some(p) = agent["ref"]
            .as_str()
            .and_then(|id| prefs.get(id))
            .and_then(Value::as_object)
            && let Some(fields) = agent.as_object_mut()
        {
            fields.extend(p.clone());
        }
    }
}

// Only the server's completed receipts identify registrations for a file.
// Loading settings never resumes a setup or sends a write.
pub(in crate::services::assistant_workspaces) async fn completed(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    id: &str,
) -> Result<(String, Vec<(String, String, Value)>)> {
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
            ids.push((
                step.result.clone().ok_or(Error::Changed)?,
                step.key.clone(),
                payload["computer_preferences"][&a.reference].clone(),
            ));
        }
    }
    if ids.is_empty() {
        return Err(Error::Changed);
    }
    Ok((runtime.into(), ids))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_preferences_survive_page_edits_by_reference_outside_the_worker_plan() {
        let mut plan = json!({"agents":[
            {"ref":"writer","kind":"connected","program":"codex","repository_access":"edit"},
            {"ref":"checker","kind":"connected","program":"claude"}
        ]});
        let prefs = preferences(&mut plan, None, false).unwrap();
        assert_eq!(
            plan["agents"][0],
            json!({"ref":"writer","kind":"connected"})
        );
        let prior = json!({"computer_preferences":prefs});
        plan["agents"].as_array_mut().unwrap().reverse();
        let kept = preferences(&mut plan, Some(&prior), true).unwrap();
        assert_eq!(kept, prefs);
        describe(&mut plan, &kept);
        assert_eq!(plan["agents"][1]["program"], "codex");
        assert_eq!(plan["agents"][1]["repository_access"], "edit");
        assert!(plan["agents"][0].get("repository_access").is_none());
        assert_eq!(plan["agents"][0]["program"], "claude");
    }
}
