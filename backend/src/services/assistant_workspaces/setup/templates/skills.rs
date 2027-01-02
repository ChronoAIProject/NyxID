use super::*;
use crate::{
    models::{catalog_skill_revision::SkillReference, skill_template_catalog::CatalogPublisher},
    services::{
        agent_skill_service as skills, assistant_team_service,
        skill_template_catalog_service as catalog,
    },
};
use std::collections::{BTreeMap, HashSet, btree_map::Entry};
use tokio::time::{Duration, Instant, timeout_at};

#[derive(Default)]
pub(crate) struct RoleSkills {
    pub names: Vec<String>,
    pub refs: Vec<content::SkillRef>,
    pub review: Vec<Value>,
    pub pins: BTreeMap<String, SkillReference>,
}

pub(in crate::services::assistant_workspaces::setup) fn restore(
    plan: &mut Plan,
    resolved: &Value,
) -> Result<()> {
    for (i, agent) in plan.agents.iter_mut().enumerate() {
        let Some(rows) = resolved["agents"][i]["role_skills"].as_array() else {
            continue;
        };
        agent.role_skills.review = rows.clone();
        if let Some(pins) = resolved["revisions"][i]["pins"].as_array() {
            for pin in pins {
                if rows
                    .iter()
                    .any(|r| r["state"] == "selected" && r["id"] == pin["skill_id"])
                {
                    let pin: SkillReference =
                        serde_json::from_value(pin.clone()).map_err(|_| Error::Unavailable)?;
                    agent.role_skills.pins.insert(pin.skill_id.clone(), pin);
                }
            }
        }
    }
    Ok(())
}

async fn verify(
    reader: &skills::Reader<'_>,
    id: &str,
    version: &str,
) -> Option<(SkillReference, Option<CatalogPublisher>)> {
    let preview = skills::preview(&skills::CardReader(reader), id, version)
        .await
        .ok()?;
    let publisher = catalog::preview_publisher(&reader.state.db, &preview).await;
    Some((preview.reference, publisher))
}

pub(super) async fn publishers(state: &AppState, owner: &str, preview: &mut Value) {
    let reader = skills::Reader {
        state,
        person: owner,
        thread_key: None,
        scopes: None,
        chat: None,
    };
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut publishers = serde_json::Map::new();
    for skill in preview["content"]["plan"]["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|a| a["skill_refs"].as_array().into_iter().flatten())
    {
        let (Some(id), Some(version)) = (skill["id"].as_str(), skill["version"].as_str()) else {
            continue;
        };
        if publishers.contains_key(id) {
            continue;
        }
        let publisher = timeout_at(deadline, verify(&reader, id, version))
            .await
            .ok()
            .flatten()
            .and_then(|(_, publisher)| publisher);
        publishers.insert(
            id.to_owned(),
            publisher.map_or_else(|| json!({"kind":"unknown"}), |p| json!(p)),
        );
    }
    if !publishers.is_empty() {
        preview["skill_publishers"] = Value::Object(publishers);
    }
}

fn previous_role<'a>(previous: Option<&'a Value>, reference: &str) -> Option<&'a Value> {
    previous?["agents"]
        .as_array()?
        .iter()
        .find(|r| r["ref"] == reference)
}

pub(in crate::services::assistant_workspaces::setup) fn revise(
    plan: &mut Plan,
    input: &Value,
    previous: &Value,
) -> Result<()> {
    for (i, agent) in plan.agents.iter_mut().enumerate() {
        let prior = previous_role(Some(&previous["resolved"]), &agent.reference);
        let old = previous_role(Some(&previous["plan"]), &agent.reference)
            .filter(|old| old["kind"] == json!(agent.kind) && old["id"] == json!(agent.id));
        let ids = old
            .and_then(|a| a["skill_ids"].as_array())
            .map_or(&[][..], Vec::as_slice);
        if input["agents"][i].get("skill_ids").is_none() {
            agent.skill_ids = ids
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
        } else if (!agent.role_skills.names.is_empty()
            || prior.is_some_and(|row| row["role_skills"].is_array()))
            && let Some(j) = agent
                .skill_ids
                .iter()
                .position(|id| !ids.iter().any(|prior| prior == id))
        {
            return Err(schema::issue(
                format!("agents[{i}].skill_ids[{j}]"),
                "skill_selection_requires_owner",
            ));
        }
        if let Some(rows) = prior.and_then(|row| row["role_skills"].as_array()) {
            for row in rows {
                if row["state"] == "selected"
                    && agent.skill_ids.iter().any(|id| row["id"] == *id)
                    && let Some(name) = row["name"].as_str()
                    && !agent.role_skills.names.iter().any(|n| n == name)
                {
                    agent.role_skills.names.push(name.to_owned());
                }
            }
        }
    }
    Ok(())
}

pub(in crate::services::assistant_workspaces::setup) async fn prepare(
    state: &AppState,
    actor: Actor<'_>,
    plan: &mut Plan,
    previous: Option<&Value>,
) -> Result<()> {
    if !plan.agents.iter().any(|a| !a.role_skills.names.is_empty()) {
        return Ok(());
    }
    if security_readiness_service::require_serving(&state.db, SKILLS_READY)
        .await
        .is_err()
    {
        return Ok(());
    }
    let owner = actor.owner();
    let chat = match actor {
        Actor::Human(_) => None,
        Actor::Chat(chat) => Some(chat),
    };
    let scopes = if let Some(chat) = chat {
        Some(
            assistant_team_service::agent(&state.db, &owner, &chat.agent_id)
                .await?
                .operation_scopes,
        )
    } else {
        None
    };
    let reader = skills::Reader {
        state,
        person: &owner,
        thread_key: chat.map(|c| c.api_key_id.as_str()),
        scopes: scopes.as_ref(),
        chat: chat.cloned().map(std::sync::Arc::new),
    };
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut checked = BTreeMap::new();
    let mut remaining = skills::MAX_PERSONAL_SKILLS
        .saturating_sub(plan.agents.iter().map(|a| a.skill_ids.len()).sum());
    let mut space = schema::MAX_PLAN_BYTES.saturating_sub(plan.encoded_len()?);
    for agent in &mut plan.agents {
        let old = previous_role(previous, &agent.reference);
        let defaults = agent.kind == schema::Kind::NewSpecialist
            && agent.skill_ids.is_empty()
            && (old.is_some_and(|row| row["open"] == true)
                || plan.workspace_id.is_some()
                    && old.is_none_or(|row| !row["role_skills"].is_array()));
        let role = &mut agent.role_skills;
        let mut candidates = role.refs.clone();
        for row in old
            .and_then(|a| a["role_skills"].as_array())
            .into_iter()
            .flatten()
        {
            if !matches!(row["state"].as_str(), Some("suggested" | "selected")) {
                continue;
            }
            let (Some(name), Some(id), Some(version)) = (
                row["name"].as_str(),
                row["id"].as_str(),
                row["version"].as_str(),
            ) else {
                continue;
            };
            if agent.skill_ids.iter().any(|s| s == id)
                && role.names.iter().any(|s| s == name)
                && !role.refs.iter().any(|r| r.name == name)
            {
                candidates.push(content::SkillRef {
                    name: name.to_owned(),
                    id: id.to_owned(),
                    version: version.to_owned(),
                    sha256: row["sha256"].as_str().map(str::to_owned),
                });
            }
        }
        let mut failed = HashSet::new();
        for skill in candidates {
            let id = &skill.id;
            let mut row = json!({"name":skill.name,"id":id,"version":skill.version});
            let verified = match checked.entry((id.clone(), skill.version.clone())) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => entry.insert(
                    timeout_at(deadline, verify(&reader, id, &skill.version))
                        .await
                        .ok()
                        .flatten(),
                ),
            };
            if let Some((pin, publisher)) = verified
                .as_ref()
                .filter(|(pin, _)| skill.sha256.as_ref().is_none_or(|hash| *hash == pin.sha256))
            {
                row["sha256"] = json!(pin.sha256);
                if let Some(publisher) = publisher {
                    row["publisher"] = json!(publisher);
                }
                row["state"] = json!("not_selected");
                role.pins.entry(id.clone()).or_insert_with(|| pin.clone());
            } else {
                row["state"] = json!("missing");
                failed.insert(skill.id);
            }
            role.review.push(row);
        }
        agent
            .skill_ids
            .retain(|id| !failed.contains(id) || role.pins.contains_key(id));
        for row in &mut role.review {
            let Some(id) = row["id"].as_str() else {
                continue;
            };
            let Some(pin) = role.pins.get(id) else {
                continue;
            };
            if row["state"] == "missing" || row["version"] != pin.version {
                continue;
            }
            let bytes = id.len() + 2 + usize::from(!agent.skill_ids.is_empty());
            if defaults
                && remaining > 0
                && bytes <= space
                && !agent
                    .skill_ids
                    .iter()
                    .any(|s| role.pins.get(s).is_some_and(|p| p.name == pin.name))
            {
                agent.skill_ids.push(id.to_owned());
                remaining -= 1;
                space -= bytes;
            }
            if agent.skill_ids.iter().any(|s| s == id) {
                row["state"] = json!("selected");
            }
        }
        role.pins.retain(|id, _| agent.skill_ids.contains(id));
    }
    let public = catalog::PublicCatalogOrnnReader::load(&state.db).await.ok();
    let mut searches: BTreeMap<String, Vec<catalog::Suggestion>> = BTreeMap::new();
    for (i, agent) in plan.agents.iter_mut().enumerate() {
        let role = &mut agent.role_skills;
        let mut seen = HashSet::new();
        for name in role.names.iter().filter(|name| seen.insert(*name)) {
            if role.refs.iter().any(|r| r.name == *name) {
                continue;
            }
            let hits = match searches.entry(name.clone()) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    let found = match &public {
                        Some(catalog) => {
                            timeout_at(deadline, catalog::suggestions(&state.db, catalog, name))
                                .await
                                .unwrap_or_default()
                        }
                        None => vec![],
                    };
                    entry.insert(found)
                }
            };
            let mut count = role.review.iter().filter(|r| r["name"] == *name).count();
            for hit in hits {
                if count >= 5 {
                    break;
                }
                if role
                    .review
                    .iter()
                    .any(|r| r["name"] == *name && r["id"] == hit.id)
                {
                    continue;
                }
                if let Some(j) = agent.skill_ids.iter().position(|id| id == &hit.id)
                    && !role.pins.contains_key(&hit.id)
                {
                    return Err(schema::issue(
                        format!("agents[{i}].skill_ids[{j}]"),
                        "unknown_skill",
                    ));
                }
                role.review.push(
                    json!({"name":name,"id":hit.id,"version":hit.version,"sha256":hit.sha256,
                    "publisher":hit.publisher,"state":"suggested"}),
                );
                count += 1;
            }
            if count == 0 {
                role.review.push(json!({"name":name,"state":"missing"}));
            }
        }
        role.review
            .sort_by_key(|row| role.names.iter().position(|name| row["name"] == *name));
    }
    Ok(())
}

pub(in crate::services::assistant_workspaces::setup) fn guidance(
    payload: &Value,
    result: &mut Value,
) {
    let mut omitted = Vec::new();
    for agent in payload["resolved"]["agents"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if let Some(rows) = agent["role_skills"].as_array() {
            for row in rows {
                if matches!(
                    row["state"].as_str(),
                    Some("missing" | "suggested" | "not_selected")
                ) {
                    omitted
                        .push(json!({"ref":agent["ref"],"name":row["name"],"state":row["state"]}));
                }
            }
        }
    }
    if !omitted.is_empty() {
        result["reply_guidance"] = json!(
            "Summarize missing or optional role skills. Setup can continue. Only the person can select a suggested skill on the card. Never choose one yourself."
        );
        omitted.truncate(8);
        result["role_skills"] = json!(omitted);
    }
}
