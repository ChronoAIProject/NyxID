//! Positive list of fields that can cross the workspace boundary.
use crate::{
    errors::AppResult,
    models::{
        assistant_agent::{self, AssistantAgent},
        catalog_skill_revision::SkillReference,
        guild_share::Share,
    },
    services::{
        assistant_model_policy as policy, assistant_nyxagent as engine,
        assistant_platform_model::{self, own},
        assistant_system_skills_service as system, platform_model_service,
    },
};
use mongodb::{Database, bson::doc};

pub(super) const DEFAULT_DESCRIPTION: &str = "Personal NyxID agent";

#[derive(PartialEq, Eq, serde::Serialize)]
pub(super) struct Card {
    pub name: String,
    pub description: String,
    pub model: Option<String>,
    pub skills: Vec<String>,
}

fn label(name: &str) -> Option<String> {
    let name = name.trim();
    (!name.is_empty()
        && name.chars().count() <= 100
        && guild_client::contract::common::name_problem(name).is_none()
        && !crate::services::assistant_team_service::looks_secret(name))
    .then(|| name.to_owned())
}

pub(crate) fn profile_label(id: &str) -> Option<String> {
    let mut alias = id.strip_prefix("nyxagent/")?.replace(['-', '_'], " ");
    alias.get_mut(..1)?.make_ascii_uppercase();
    label(&alias)
}

// Never fall back to a routing identifier, including a private connection ID.
// Failure to resolve an optional name must not interfere with execution.
pub(super) async fn model(
    db: &Database,
    owner: &str,
    stored: &str,
    choice: Option<&str>,
) -> Option<String> {
    // An explicit choice wins, including when a legacy alias also serves
    // as a system route. Without a choice, follow the owner's model picker.
    let id = match choice {
        Some(id) => id,
        None => policy::preference(
            stored,
            None,
            policy::active(db, owner).await.unwrap_or(true),
            false,
        ),
    };
    if policy::automatic(id) || id == engine::DEFAULT_MODEL {
        return Some("Default model".into());
    }
    if engine::valid_legacy_model(id) {
        return profile_label(id);
    }
    if !assistant_platform_model::valid_id(id) {
        return None;
    }
    if own::is_own(id) {
        return label(&own::resolve(db, owner, id).await.ok()?.native);
    }
    label(
        &platform_model_service::authorized_model(db, owner, id)
            .await
            .ok()?
            .display_name,
    )
}

pub(crate) fn published_skills<'a>(
    agent: &'a AssistantAgent,
    context: Option<&'a system::Context>,
) -> impl Iterator<Item = (String, &'a SkillReference)> {
    let builtins = context
        .into_iter()
        .flat_map(|c| system::effective(agent, c))
        .map(|s| &s.reference);
    let mut seen = std::collections::HashSet::new();
    agent
        .skills
        .iter()
        .chain(builtins)
        .filter(|p| !p.disabled)
        .filter_map(move |pin| {
            let name = label(&pin.name)?;
            seen.insert(name.clone()).then_some((name, pin))
        })
        .take(50)
}

fn project(
    row: &Share,
    name: String,
    model: Option<String>,
    agent: Option<&AssistantAgent>,
    context: Option<&system::Context>,
) -> Card {
    let mut skills = vec![];
    if row.show_skills
        && let Some(agent) = agent
    {
        skills = published_skills(agent, context)
            .map(|(name, _)| name)
            .collect();
    }
    Card {
        name,
        description: row
            .description
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(if row.organization.is_some() {
                "Organization specialist"
            } else {
                DEFAULT_DESCRIPTION
            })
            .into(),
        model: model.filter(|_| row.show_model),
        skills,
    }
}

pub(super) async fn load(db: &Database, row: &Share, name: String) -> AppResult<Option<Card>> {
    if guild_client::contract::common::name_problem(&name).is_some() {
        return Ok(None);
    }
    if (!row.show_skills && !row.show_model)
        || !super::registration::capability_ready(db, super::CARD_READINESS).await?
    {
        return Ok(Some(project(row, name, None, None, None)));
    }
    let Some(mut agent) = db
        .collection::<AssistantAgent>(assistant_agent::COLLECTION_NAME)
        .find_one(
            doc! {"_id":&row.agent_id,"user_id":&row.user_id,"destroyed_at":null,"name":&name,
            "kind":{"$in":["nyxbot","specialist"]}},
        )
        .projection(doc! {
            "_id":1, "user_id":1, "kind":1, "name":1, "created_by":1,
            "created_at":1, "updated_at":1, "model":1, "model_choice":1,
            "skills":1, "system_skill_overrides":1, "operation_scopes":1,
        })
        .await?
    else {
        return Ok(None);
    };
    let context = if let Some(consent) = &row.organization {
        if row.show_skills {
            use super::organization::skills;
            skills::restrict(&mut agent, &consent.public_skills);
            let visible = skills::selection(db, &agent).await;
            skills::restrict(&mut agent, &visible);
        }
        None
    } else if row.show_skills {
        system::for_person(db, &row.user_id, false).await?
    } else {
        None
    };
    let model = if row.show_model {
        model(
            db,
            &row.user_id,
            &agent.model,
            agent.model_choice.as_deref(),
        )
        .await
    } else {
        None
    };
    Ok(Some(project(
        row,
        name,
        model,
        Some(&agent),
        context.as_ref(),
    )))
}

#[cfg(test)]
mod tests;
