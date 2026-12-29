//! Only the public roster and department graph enter the import projection.
use super::*;
use crate::services::assistant_workspaces::operations::provision::hire;
use guild_client::contract::ids::WorkspaceId;
use std::collections::HashMap;

pub(super) async fn workspace(state: &AppState, actor: Actor<'_>, id: &str) -> Result<Content> {
    let ws = WorkspaceId::try_from(id.to_owned()).map_err(|_| Error::Missing)?;
    let (place, member, agents, departments) = hire::template_source(state, actor, &ws).await?;
    if place["id"] != id || place["state"] != "active" {
        return Err(Error::Missing);
    }
    let runtime = &state.guild.as_ref().ok_or(Error::Refused)?.runtime_id;
    project(&place, &member, runtime, &agents, &departments)
}

fn label(row: &Value) -> Result<&str> {
    row["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(Error::Changed)
}

pub(super) fn project(
    place: &Value,
    member: &str,
    runtime: &str,
    agents: &[Value],
    departments: &[Value],
) -> Result<Content> {
    let mut active: Vec<_> = agents.iter().filter(|a| a["state"] == "active").collect();
    if active.len() > 32 {
        return Err(schema::issue("agents", "invalid_count"));
    }
    active.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    let coordinator = place["coordinator"]
        .as_str()
        .ok_or(schema::issue("coordinator", "unknown_ref"))?;
    let mut refs = HashMap::new();
    let mut roles = vec![];
    let mut private_names = vec![];
    for (index, a) in active.into_iter().enumerate() {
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
