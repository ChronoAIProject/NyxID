//! Only the public roster and department graph enter the import projection.
use super::*;
use crate::{
    models::{assistant_agent, guild_share},
    services::{
        assistant_system_skills_service as system,
        assistant_workspaces::operations::provision::hire, guild,
    },
};
use guild_client::contract::ids::WorkspaceId;
use std::collections::HashMap;

pub(super) async fn workspace(state: &AppState, actor: Actor<'_>, id: &str) -> Result<Content> {
    let ws = WorkspaceId::try_from(id.to_owned()).map_err(|_| Error::Missing)?;
    let (place, member, agents, departments) = hire::template_source(state, actor, &ws).await?;
    if place["id"] != id || place["state"] != "active" {
        return Err(Error::Missing);
    }
    let runtime = &state.guild.as_ref().ok_or(Error::Refused)?.runtime_id;
    let mut active: Vec<_> = agents.iter().filter(|a| a["state"] == "active").collect();
    active.sort_by_key(|a| a["id"].as_str());
    let mut content = project(&place, &member, runtime, &active, &departments)?;
    if !content.plan.agents.iter().any(|r| !r.skills.is_empty()) {
        return Ok(content);
    }
    let owner = actor.owner();
    let mut shares = state.db.collection::<guild_share::Share>(guild_share::COLLECTION_NAME)
        .find(doc!{"user_id":&owner, "workspace_id":id, "member_id":&member,
            "runtime_id":runtime, "organization":null, "desired":true, "show_skills":true, "status":"active"})
        .await?;
    let builtins = system::get(&state.db).await?;
    while let Some(share) = shares.try_next().await? {
        let Some(remote) = share.remote_id.as_deref() else {
            continue;
        };
        let Some(index) = active.iter().position(|a| {
            a["id"] == remote
                && a["runtime_id"] == *runtime
                && a["external_id"] == share.agent_id
                && a["owner"] == json!({"type":"member","id":member})
        }) else {
            continue;
        };
        let role = &mut content.plan.agents[index];
        if role.skills.is_empty() || !share.continues_registration() {
            continue;
        }
        let Some(agent) = state
            .db
            .collection::<assistant_agent::AssistantAgent>(assistant_agent::COLLECTION_NAME)
            .find_one(doc! {"_id":&share.agent_id, "user_id":&owner, "destroyed_at":null})
            .await?
        else {
            continue;
        };
        role.skill_refs = guild::published_skills(&agent, None)
            .filter(|(name, _)| role.skills.contains(name))
            .map(|(name, pin)| content::SkillRef {
                name,
                id: pin.skill_id.clone(),
                version: pin.version.clone(),
                sha256: Some(pin.sha256.clone()),
            })
            .collect();
    }
    if let Some(system) = &builtins {
        for role in &mut content.plan.agents {
            role.skills.retain(|name| {
                role.skill_refs.iter().any(|r| r.name == *name)
                    || !system.skills.iter().any(|s| s.reference.name == *name)
            });
        }
    }
    Ok(content)
}

fn label(row: &Value) -> Result<&str> {
    row["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(Error::Changed)
}

fn project(
    place: &Value,
    member: &str,
    runtime: &str,
    active: &[&Value],
    departments: &[Value],
) -> Result<Content> {
    if active.len() > 32 {
        return Err(schema::issue("agents", "invalid_count"));
    }
    let coordinator = place["coordinator"]
        .as_str()
        .ok_or(schema::issue("coordinator", "unknown_ref"))?;
    let mut refs = HashMap::new();
    let mut roles = vec![];
    let mut private_names = vec![];
    for (index, a) in active.iter().copied().enumerate() {
        let id = label(a)?;
        let reference = format!("role-{}", index + 1);
        if refs.insert(id, reference.clone()).is_some() {
            return Err(Error::Changed);
        }
        let own = a["owner"] == json!({"type":"member","id":member});
        let computer = a["runtime_id"].as_str().ok_or(Error::Changed)? != runtime;
        let name = a["name"].as_str().unwrap_or_default();
        if !own && !name.is_empty() {
            private_names.push(name);
            private_names.extend(name.split_whitespace().take(1));
        }
        let first = name
            .split_whitespace()
            .next()
            .map(|n| n.chars().take(32).collect::<String>());
        let title = if id == coordinator {
            "Coordinator".to_string()
        } else {
            format!("Role {}", index + 1)
        };
        let description = a["description"].as_str().unwrap_or_default().trim();
        let job = description
            .lines()
            .next()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&title)
            .chars()
            .take(240)
            .collect::<String>();
        let skills: Vec<_> = a["skills"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s["name"].as_str())
            .collect();
        let kind = if computer {
            "connected"
        } else if id == coordinator {
            "nyxbot"
        } else {
            "specialist"
        };
        roles.push(
            json!({"ref":reference,"kind":kind,"title":title,"name":if own {first}else{None},
            "job":job.trim(),"skills":if own {skills}else{vec![]},
            "instructions":if own && job!=description {description}else{""},
            "needs":if computer {vec!["needs a computer"]}else{vec![]}}),
        );
    }
    let resolve = |id: &str| {
        refs.get(id)
            .ok_or(schema::issue("departments", "unknown_ref"))
    };
    let mut rows = vec![];
    for d in departments.iter().filter(|d| d["state"] == "active") {
        let lead = &d["leader"];
        if lead["type"] != "agent" {
            return Err(schema::issue("departments", "unknown_ref"));
        }
        let lead = resolve(label(lead)?)?;
        let mut members = vec![];
        for m in d["members"].as_array().ok_or(Error::Changed)? {
            if m["type"] != "agent" {
                continue;
            }
            let r = resolve(label(m)?)?;
            if r != lead {
                members.push(r);
            }
        }
        members.sort();
        rows.push(json!({"name":d["name"],"lead":lead,"agents":members,
            "description":d["description"].as_str().unwrap_or_default(),
            "instructions":d["instructions"].as_str().unwrap_or_default()}));
    }
    rows.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    // A public duty may repeat a colleague's private handle. Never pass
    // these labels on to preview or turn them into editable suggestions.
    let mut value = json!({"plan":{"name":place["name"],"key_prefix":"TEAM",
        "coordinator":resolve(coordinator)?,"agents":roles,"departments":rows}});
    private_names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    private_names.dedup();
    for name in private_names {
        let words = regex::RegexBuilder::new(&format!(r"\b{}\b", regex::escape(name)))
            .case_insensitive(true)
            .build()
            .map_err(|_| Error::Changed)?;
        fn redact(v: &mut Value, words: &regex::Regex) {
            match v {
                Value::String(s) => *s = words.replace_all(s, "the role").into_owned(),
                Value::Array(items) => {
                    for item in items {
                        redact(item, words);
                    }
                }
                Value::Object(fields) => {
                    for (key, item) in fields {
                        if !(key == "agents"
                            && item
                                .as_array()
                                .is_some_and(|v| v.iter().all(Value::is_string)))
                            && !matches!(
                                key.as_str(),
                                "ref" | "lead" | "coordinator" | "kind" | "key_prefix"
                            )
                        {
                            redact(item, words);
                        }
                    }
                }
                _ => {}
            }
        }
        redact(&mut value, &words);
    }
    serde_json::from_value(value).map_err(|_| Error::Invalid)
}
