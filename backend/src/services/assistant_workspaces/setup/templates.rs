//! Private workspace template review and setup.
use super::*;
use crate::services::assistant_continuation::canonical_digest;
use serde::Deserialize;

mod content;
mod library;
mod source;
#[cfg(test)]
mod tests;
mod tools;

use content::Content;
pub(super) use library::vacancies;
use tools::http_inner;
pub(crate) use tools::{Action, extend, validation};
pub(super) use tools::{chat, page};
pub(crate) const READY: &str = "assistant:workspace-templates-v1";
pub(crate) const GUIDANCE: &str = tools::GUIDANCE;

pub(crate) async fn visible(db: &mongodb::Database, owner: &str) -> bool {
    flags::personal_flag_enabled(db, owner, flags::WORKSPACE_TEMPLATES_FLAG_KEY)
        .await
        .unwrap_or(false)
        && flags::personal_flag_enabled(db, owner, flags::WORKSPACES_FLAG_KEY)
            .await
            .unwrap_or(false)
        && flags::personal_flag_enabled(db, owner, flags::ASSISTANT_GUILD_FLAG_KEY)
            .await
            .unwrap_or(false)
        && security_readiness_service::require_serving(db, READY)
            .await
            .is_ok()
}
pub(super) async fn plan_ready(state: &AppState, plan: &Plan) -> Result<()> {
    if plan.departments.len() > 12 {
        security_readiness_service::require_serving(&state.db, READY).await?;
    }
    Ok(())
}
pub(super) async fn restore(
    state: &AppState,
    plan: &mut Plan,
    payload: &Value,
    owner: &str,
) -> Result<()> {
    plan_ready(state, plan).await?;
    if let Some(value) = payload.get("template") {
        if !visible(&state.db, owner).await {
            return Err(Error::Missing);
        }
        let c: Content = serde_json::from_value(value.clone()).map_err(|_| Error::Unavailable)?;
        attach(plan, &c)?;
    }
    Ok(())
}
fn attach(plan: &mut Plan, content: &Content) -> Result<()> {
    for (i, a) in plan.agents.iter_mut().enumerate() {
        let Some(role) = content
            .plan
            .agents
            .iter()
            .find(|r| r.reference == a.reference)
        else {
            continue;
        };
        if role.kind == schema::Kind::Connected
            && !matches!(a.kind, schema::Kind::Connected | schema::Kind::Cma)
        {
            return Err(schema::issue(
                format!("agents[{i}].kind"),
                "computer_required",
            ));
        }
        // `open` is server-side state. A role remains vacant until the person
        // selects an agent, key or computer on the setup card.
        a.open = a.kind == schema::Kind::Connected && a.id.is_none() && a.name.is_none();
        if a.open && a.access.is_some() {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}
pub(super) fn open_roles(
    plan: &Plan,
    content: &Value,
    run: Option<&crate::models::workspace_proposal::Creation>,
) -> Result<Value> {
    let mut rows = vec![];
    for a in plan.agents.iter().filter(|a| a.open) {
        let role = content["plan"]["agents"]
            .as_array()
            .and_then(|r| r.iter().find(|v| v["ref"] == a.reference))
            .ok_or(Error::Changed)?;
        let departments = plan
            .departments
            .iter()
            .enumerate()
            .filter(|(_, d)| d.lead == a.reference || d.agents.contains(&a.reference))
            .map(|(i, d)| {
                let department_id =
                    run.and_then(|r| apply::result(r, "department", Some(i as i32)));
                json!({"name":d.name, "department_id":department_id, "lead":d.lead==a.reference})
            })
            .collect::<Vec<_>>();
        rows.push(json!({
            "ref":a.reference, "name":role["name"], "title":role["title"], "job":a.job,
            "needs":role["needs"], "can_create_specialist":role["kind"]!="connected",
            "needs_computer":role["kind"]=="connected", "coordinator":a.reference==plan.coordinator,
            "departments":departments
        }));
    }
    Ok(Value::Array(rows))
}

async fn gate(state: &AppState, actor: Actor<'_>) -> Result<()> {
    actor.check(state, true).await?;
    if !visible(&state.db, &actor.owner()).await {
        return Err(Error::Missing);
    }
    Ok(())
}

pub(crate) async fn http(state: &AppState, person: Person, action: Action) -> Result<Value> {
    gate(state, Actor::Human(person)).await?;
    let result = Box::pin(http_inner(state, person, action)).await?;
    gate(state, Actor::Human(person)).await?;
    Ok(result)
}

async fn draft(
    state: &AppState,
    actor: Actor<'_>,
    id: &str,
    version: i64,
    conversation: &str,
) -> Result<Value> {
    let owner = actor.owner();
    let mut entry = library::read(state, &owner, id, Some(version)).await?;
    let content: Content =
        serde_json::from_value(entry["content"].take()).map_err(|_| Error::Unavailable)?;
    let head = match actor {
        Actor::Chat(c) => store::initial(c)?,
        Actor::Human(_) => store::initial_for(&owner, conversation, &Uuid::new_v4().to_string())?,
    };
    let bot = match actor {
        Actor::Chat(c) => c.agent_id.clone(),
        Actor::Human(_) => state
            .db
            .collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
            .find_one(doc! {"user_id":&owner,"kind":"nyxbot","destroyed_at":null})
            .projection(doc! {"_id":1})
            .await?
            .ok_or(Error::Missing)?
            .get_str("_id")
            .map_err(|_| Error::Unavailable)?
            .to_owned(),
    };
    let mut plan = content.expand(&bot)?;
    let resolved = Box::pin(inventory::author(state, actor, &mut plan, None)).await?;
    security_readiness_service::require_serving(&state.db, CREATE_READY).await?;
    let daily = content.daily_starts.as_ref().and_then(schema::starts);
    let mut payload = revision(&plan, resolved, None, actor, true, daily)?;
    payload["template"] = json!(content);
    gate(state, actor).await?;
    let next = store::save(state, actor, &head, Write::Revision(&payload)).await?;
    let mut result = store::reference(&next);
    result["open_roles"] = open_roles(&plan, &payload["template"], None)?;
    Ok(result)
}

pub(super) use library::{VacancyChange, snapshot};
