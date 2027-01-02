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
    own: Option<&SkillReference>,
) -> Option<(SkillReference, Option<CatalogPublisher>)> {
    let card = skills::CardReader(reader);
    let preview = match own {
        Some(pin) => skills::preview_pinned(&card, pin).await.ok()?,
        None => skills::preview(&card, id, version).await.ok()?,
    };
    let publisher = catalog::preview_publisher(&reader.state.db, &preview).await;
    Some((own.cloned().unwrap_or(preview.reference), publisher))
}

enum Choice {
    Saved,
    Suggested(CatalogPublisher),
    Chosen,
}

fn choices(
    name: &str,
    suggestions: &[catalog::Suggestion],
    previous: Option<&Value>,
    selected: &[String],
) -> Vec<(String, String, Choice)> {
    let mut choices: Vec<_> = suggestions
        .iter()
        .map(|s| {
            (
                s.id.clone(),
                s.version.clone(),
                Choice::Suggested(s.publisher.clone()),
            )
        })
        .collect();
    for row in previous
        .and_then(|r| r["role_skills"].as_array())
        .into_iter()
        .flatten()
        .filter(|r| {
            r["name"] == name && matches!(r["state"].as_str(), Some("suggested" | "selected"))
        })
    {
        if let (Some(id), Some(version)) = (row["id"].as_str(), row["version"].as_str())
            && selected.iter().any(|v| v == id)
        {
            choices.retain(|(other, _, _)| other != id);
            choices.insert(0, (id.to_owned(), version.to_owned(), Choice::Chosen));
        }
    }
    choices.truncate(5);
    choices
}

pub(in crate::services::assistant_workspaces::setup) async fn prepare(
    state: &AppState,
    actor: Actor<'_>,
    plan: &mut Plan,
    previous: Option<&Value>,
    inventory: &BTreeMap<String, SkillReference>,
    ambiguous: &HashSet<String>,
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
    let public = catalog::PublicCatalogOrnnReader::load(&state.db).await.ok();
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut searches = BTreeMap::new();
    let mut checked = BTreeMap::new();
    for (i, agent) in plan.agents.iter_mut().enumerate() {
        let old = previous
            .and_then(|v| v["agents"].as_array())
            .and_then(|rows| rows.iter().find(|r| r["ref"] == agent.reference));
        let defaults = agent.kind == schema::Kind::NewSpecialist
            && agent.skill_ids.is_empty()
            && (old.is_some_and(|row| row["open"] == true)
                || (plan.workspace_id.is_some() && previous.is_none()));
        let role = &mut agent.role_skills;
        let mut seen = HashSet::new();
        for name in role.names.iter().filter(|name| seen.insert(*name)) {
            let offers = if let Some(r) = role.refs.iter().find(|r| r.name == *name) {
                let version = inventory.get(&r.id).map_or(&r.version, |p| &p.version);
                vec![(r.id.clone(), version.clone(), Choice::Saved)]
            } else {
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
                choices(name, hits, old, &agent.skill_ids)
            };
            if offers.is_empty() {
                role.review.push(json!({"name":name,"state":"missing"}));
            }
            for (id, version, choice) in offers {
                let selection = agent.skill_ids.iter().position(|s| s == &id);
                let mut row = json!({"name":name,"id":id,"version":version});
                if let Choice::Suggested(publisher) = choice {
                    if let Some(j) = selection {
                        return Err(schema::issue(
                            format!("agents[{i}].skill_ids[{j}]"),
                            "unknown_skill",
                        ));
                    }
                    row["publisher"] = json!(publisher);
                    row["state"] = json!("suggested");
                    role.review.push(row);
                    continue;
                }
                if chat.is_some()
                    && selection.is_some()
                    && (matches!(choice, Choice::Chosen)
                        || agent.kind != schema::Kind::NewSpecialist)
                {
                    return Err(Error::Refused);
                }
                let saved = matches!(choice, Choice::Saved);
                let own = inventory.get(&id).filter(|p| p.version == version);
                let verified = match checked.entry((id.clone(), version.clone())) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) => {
                        let result = timeout_at(deadline, verify(&reader, &id, &version, own))
                            .await
                            .ok()
                            .flatten();
                        entry.insert(result)
                    }
                };
                let Some((pin, publisher)) = verified
                    .as_ref()
                    .filter(|(pin, _)| pin.name == *name && !(saved && ambiguous.contains(&id)))
                else {
                    row["state"] = json!("missing");
                    agent.skill_ids.retain(|v| v != &id);
                    role.review.push(row);
                    continue;
                };
                if let Some(publisher) = publisher {
                    row["publisher"] = json!(publisher);
                }
                if defaults && saved && agent.skill_ids.len() < skills::MAX_PERSONAL_SKILLS {
                    agent.skill_ids.push(id.clone());
                }
                if agent.skill_ids.contains(&id) {
                    role.pins.insert(id, pin.clone());
                    row["state"] = json!("selected");
                } else {
                    row["state"] = json!("not_selected");
                }
                role.review.push(row);
            }
        }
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
