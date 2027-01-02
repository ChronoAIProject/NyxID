//! Workspace template review, sharing and setup.
use super::*;
use crate::services::assistant_continuation::canonical_digest;
use serde::Deserialize;

mod content;
mod library;
pub(crate) mod role;
mod sharing;
pub(super) mod skills;
mod source;
#[cfg(test)]
mod tests;
mod tools;

use content::Content;
pub(super) use library::vacancies;
use tools::http_inner;
pub(crate) use tools::{Action, extend, validation};
pub(super) use tools::{chat, page};
pub(crate) const SKILLS_READY: &str = "assistant:workspace-role-skills-v1";
pub(crate) const SHARE_READY: &str = "assistant:workspace-template-sharing-v1";
pub(crate) const READY: &str = "assistant:workspace-templates-v1";
pub(crate) const GUIDANCE: &str = tools::GUIDANCE;

fn library_enabled(features: &[String]) -> bool {
    [
        flags::WORKSPACE_TEMPLATES_FLAG_KEY,
        flags::WORKSPACES_FLAG_KEY,
        flags::ASSISTANT_GUILD_FLAG_KEY,
    ]
    .iter()
    .all(|key| features.iter().any(|f| f == key))
}

pub(crate) async fn visible(db: &mongodb::Database, owner: &str) -> bool {
    let Ok(features) = flags::personal_feature_snapshot(db, owner).await else {
        return false;
    };
    visible_in(db, &features.enabled).await
}

pub(crate) async fn visible_in(db: &mongodb::Database, keys: &[String]) -> bool {
    library_enabled(keys)
        && security_readiness_service::require_serving(db, READY)
            .await
            .is_ok()
}

// Capture only the fleet requirements on a ticket. Support itself can
// change between a step's initial check and its final dispatch.
#[derive(Clone, Copy, Default)]
pub(super) struct PlanRequirements {
    role_skills: bool,
    instructions: bool,
    coordinator: bool,
    any_coordinator: bool,
    hire_access: bool,
    department: bool,
    large_team: bool,
}

impl PlanRequirements {
    pub(super) fn for_plan(plan: &Plan) -> Self {
        let hire_access = plan.has_hire_access();
        Self {
            role_skills: plan
                .agents
                .iter()
                .any(|a| !a.role_skills.refs.is_empty() || !a.role_skills.review.is_empty()),
            instructions: plan.has_instructions(),
            coordinator: plan.appoints() || plan.agents.iter().any(|a| a.job.chars().count() > 240),
            any_coordinator: plan.appoints()
                && plan.agents.iter().any(|a| {
                    a.reference == plan.coordinator
                        && !matches!(
                            a.kind,
                            schema::Kind::NewSpecialist | schema::Kind::Specialist
                        )
                }),
            hire_access,
            department: hire_access
                && plan
                    .agents
                    .iter()
                    .any(|a| a.access == Some(crate::models::guild_share::Assignment::Department)),
            large_team: plan.departments.len() > 12,
        }
    }

    fn capabilities(self) -> Vec<&'static str> {
        let mut required = Vec::new();
        if self.role_skills {
            required.push(SKILLS_READY);
        }
        if self.instructions {
            required.push(plans::INSTRUCTIONS_READY);
        }
        if self.hire_access {
            required.push(plans::HIRE_ACCESS_READY);
        }
        if self.department {
            required.push(crate::services::guild::LIVE_READINESS);
        }
        if self.coordinator {
            required.push(plans::COORDINATOR_READY);
        }
        if self.any_coordinator {
            required.push(plans::ANY_COORDINATOR_READY);
        }
        if self.large_team {
            required.push(READY);
        }
        required
    }

    pub(super) async fn check(self, state: &AppState) -> Result<()> {
        let required = self.capabilities();
        if !required.is_empty() {
            security_readiness_service::require_serving_all(&state.db, &required).await?;
        }
        Ok(())
    }
}

pub(super) async fn plan_ready(state: &AppState, plan: &Plan) -> Result<()> {
    PlanRequirements::for_plan(plan).check(state).await
}

pub(super) async fn review_ready(state: &AppState, plan: &Plan, owner: &str) -> Result<()> {
    if plan.workspace_id.is_some() {
        let required = PlanRequirements::for_plan(plan).capabilities();
        plans::hire_ready_with(state, owner, required).await
    } else {
        plan_ready(state, plan).await
    }
}

pub(super) fn apply_role_instructions(plan: &mut Plan, previous: &Value) -> Vec<String> {
    let mut offered = Vec::new();
    for agent in &mut plan.agents {
        let matches = |row: &&Value| row["ref"] == agent.reference;
        let old = previous["resolved"]["agents"]
            .as_array()
            .and_then(|rows| rows.iter().find(matches));
        if agent.kind == schema::Kind::NewSpecialist
            || agent.kind == schema::Kind::Specialist && plan.workspace_id.is_some()
        {
            agent.clear_instructions = agent.instructions.as_deref() == Some("")
                || agent.instructions.is_none()
                    && old.is_some_and(|row| {
                        row["id"] == json!(agent.id) && row["clear_instructions"] == true
                    });
        }
        if agent.instructions.as_deref() == Some("") {
            agent.instructions = None;
            continue;
        }
        if plan.workspace_id.is_some()
            || agent.kind != schema::Kind::NewSpecialist
            || agent.instructions.is_some()
        {
            continue;
        }
        let Some(old) = old else {
            continue;
        };
        let Some(text) = previous["template"]["plan"]["agents"]
            .as_array()
            .and_then(|roles| roles.iter().find(matches))
            .and_then(|role| role["instructions"].as_str())
            .filter(|text| !text.is_empty())
        else {
            continue;
        };
        if old["open"] == true || old["instructions_too_long"] == true {
            offer_instructions(agent, text);
        } else {
            agent.instructions = previous["plan"]["agents"]
                .as_array()
                .and_then(|rows| rows.iter().find(matches))
                .filter(|row| row["kind"] == "new_specialist")
                .and_then(|row| row["instructions"].as_str())
                .map(str::to_owned);
            if agent.instructions.as_deref() != Some(text) {
                continue;
            }
        }
        offered.push(agent.reference.clone());
    }
    offered
}

fn offer_instructions(agent: &mut schema::Agent, text: &str) {
    if text.chars().count() > schema::MAX_INSTRUCTIONS {
        agent.template_instructions = Some(text.to_owned());
    } else {
        agent.instructions = Some(text.to_owned());
    }
}

pub(super) async fn restore(
    state: &AppState,
    plan: &mut Plan,
    payload: &Value,
    owner: &str,
) -> Result<()> {
    restore_template(state, plan, payload, owner).await?;
    skills::restore(plan, &payload["resolved"])?;
    plan_ready(state, plan).await
}

pub(super) async fn restore_template(
    state: &AppState,
    plan: &mut Plan,
    payload: &Value,
    owner: &str,
) -> Result<()> {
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
        a.role_skills.names.clone_from(&role.skills);
        a.role_skills.refs.clone_from(&role.skill_refs);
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
    conversation: Option<&str>,
) -> Result<Value> {
    let owner = actor.owner();
    let (mut entry, own) = sharing::open(state, &owner, id, Some(version)).await?;
    let content: Content =
        serde_json::from_value(entry["content"].take()).map_err(|_| Error::Unavailable)?;
    // This person never approved the words of another person's template.
    content.validate(own)?;
    let new_thread = conversation.is_none();
    let conversation = conversation
        .map(str::to_owned)
        .unwrap_or_else(|| format!("nyxa-{}", Uuid::new_v4().simple()));
    let head = match actor {
        Actor::Chat(c) => store::initial(c)?,
        Actor::Human(_) => store::initial_for(&owner, &conversation, &Uuid::new_v4().to_string())?,
    };
    let human_bot;
    let mut thread = None;
    let bot = match actor {
        Actor::Chat(c) => &c.agent_id,
        Actor::Human(_) => {
            human_bot =
                crate::services::assistant_team_service::ensure_nyxbot(&state.db, &owner).await?;
            if new_thread {
                thread = Some(&human_bot);
            }
            &human_bot.id
        }
    };
    let mut plan = content.expand(bot, own)?;
    let resolved = Box::pin(inventory::author(state, actor, &mut plan, None)).await?;
    security_readiness_service::require_serving(&state.db, CREATE_READY).await?;
    let daily = content.daily_starts.as_ref().and_then(schema::starts);
    let mut payload = revision(&plan, resolved, None, actor, true, daily)?;
    payload["template"] = json!(content);
    gate(state, actor).await?;
    let write = if let Some(bot) = thread {
        Write::TemplateThread(&payload, &plan.name, bot)
    } else {
        Write::Revision(&payload)
    };
    let next = Box::pin(store::save(state, actor, &head, write)).await?;
    let mut result = store::reference(&next);
    result["open_roles"] = open_roles(&plan, &payload["template"], None)?;
    skills::guidance(&payload, &mut result);
    Ok(result)
}

pub(super) use library::{VacancyChange, coordinator_vacancy, offer_vacancies, snapshot};
