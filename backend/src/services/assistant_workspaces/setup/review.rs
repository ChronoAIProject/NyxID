//! Review only what changes the decision. The sealed snapshot remains immutable.
use super::*;

fn rows<'a>(block: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    block[key].as_array().into_iter().flatten()
}

fn peer<'a>(old: &'a Value, key: &str, row: &Value) -> Option<&'a Value> {
    rows(old, key).find(|other| other["id"] == row["id"])
}

fn resource_changed(old: &Value, new: &Value, id: &str) -> bool {
    old["bindings"][id] != new["bindings"][id]
}

pub(super) fn grew(old: &Value, new: &Value, before: &Value, after: &Value) -> bool {
    for key in ["account_read", "all_services", "all_nodes"] {
        if new[key] == true && old[key] != true {
            return true;
        }
    }
    for skill in rows(new, "skills").filter(|s| s["disabled"] != true) {
        if peer(old, "skills", skill)
            .is_none_or(|p| p["disabled"] == true || p["version"] != skill["version"])
        {
            return true;
        }
    }
    for machine in rows(new, "machines") {
        let Some(prior) = peer(old, "machines", machine) else {
            return true;
        };
        if prior["mode"] != machine["mode"]
            || machine["capabilities"].as_object().is_some_and(|caps| {
                caps.iter()
                    .any(|(k, v)| v == true && prior["capabilities"][k] != true)
            })
        {
            return true;
        }
    }
    for service in rows(new, "services") {
        let Some(prior) = peer(old, "services", service) else {
            return true;
        };
        if (service["all_operations"] == true && prior["all_operations"] != true)
            || resource_changed(before, after, service["id"].as_str().unwrap_or_default())
            || rows(service, "operations").any(|op| {
                peer(prior, "operations", op).is_none_or(|p| {
                    ["method", "path", "generation"]
                        .iter()
                        .any(|&k| p[k] != op[k])
                })
            })
        {
            return true;
        }
    }
    false
}

fn additions(block: &Value) -> Value {
    let mut access = block["added"].clone();
    if let Some(machines) = access["machines"].as_array_mut() {
        for row in machines {
            if let Some(fields) = row.as_object_mut() {
                fields.remove("online");
            }
        }
    }
    access
}

pub(super) fn changed(before: &Value, after: &Value, i: usize) -> bool {
    let old = &before["agents"][i];
    let new = &after["agents"][i];
    if [
        "ref",
        "kind",
        "name",
        "id",
        "mode",
        "model",
        "cma_preset",
        "assigners",
        "access",
        "payer",
        "organization",
        "ready",
        "reason",
    ]
    .iter()
    .any(|&k| old[k] != new[k])
        || additions(old) != additions(new)
        || grew(&old["existing"], &new["existing"], before, after)
        || rows(&new["added"], "services")
            .any(|s| resource_changed(before, after, s["id"].as_str().unwrap_or_default()))
    {
        return true;
    }
    let old = &before["revisions"][i];
    let new = &after["revisions"][i];
    // A live key can lose agent scope without changing its service list.
    // Reviews from before this projection have no such fact to compare.
    if old["agent_key"] == true && new["agent_key"] != true {
        return true;
    }
    for key in [
        "share",
        "coordinator_share",
        "key_name",
        "cma_deployment",
        "publication",
        "pins",
        "contracts",
        "mounted",
        "platform",
        "model",
        "inherited",
    ] {
        if old[key] != new[key] {
            return true;
        }
    }
    // Input constraints can widen even when the visible endpoint set is unchanged.
    if let Some(scopes) = old["scopes"].as_object() {
        for (id, prior) in scopes {
            if !rows(&after["agents"][i]["existing"], "services").any(|s| s["id"] == *id) {
                continue;
            }
            let current = &new["scopes"][id];
            if current.is_null()
                || current.as_array().is_none_or(|now| {
                    now.iter()
                        .any(|rule| prior.as_array().is_none_or(|was| !was.contains(rule)))
                })
            {
                return true;
            }
        }
    }
    new["skills"]
        .as_object()
        .is_some_and(|skills| skills.iter().any(|(id, pin)| old["skills"][id] != *pin))
}

pub(super) async fn refresh(
    state: &AppState,
    actor: Actor<'_>,
    plan: &Plan,
    stored: &mut Value,
) -> Result<Vec<String>> {
    let all = || plan.agents.iter().map(|a| a.reference.clone()).collect();
    let live = match Box::pin(inventory::resolve(
        state,
        actor,
        plan,
        inventory::Resolution::Review(stored),
    ))
    .await
    {
        Ok(resolved) => resolved,
        Err(Error::Changed) if plan.workspace_agent().is_some() => return Ok(all()),
        Err(Error::Invalid | Error::Plan { .. } | Error::Missing | Error::Conflict) => {
            return Ok(all());
        }
        Err(e) => return Err(e),
    };
    // Legacy drafts used a single opaque fingerprint and cannot prove the
    // same per-service bindings. Re-save the plan before taking a decision.
    let global = stored.get("bindings").is_none()
        || ["audience", "payer", "membership"]
            .iter()
            .any(|&k| stored[k] != live[k]);
    let mut changes = vec![];
    for (i, agent) in plan.agents.iter().enumerate() {
        let drift = global || changed(stored, &live, i);
        if drift {
            changes.push(agent.reference.clone());
        }
        let row = &mut stored["agents"][i];
        for key in ["existing", "added"] {
            if let Some(machines) = row[key]["machines"].as_array_mut() {
                for machine in machines {
                    let available = peer(&live["agents"][i][key], "machines", machine)
                        .and_then(|m| m.get("online"))
                        .cloned()
                        .unwrap_or(Value::Bool(false));
                    machine["online"] = available;
                }
            }
        }
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workspace_setup_status_and_narrowing_do_not_reset_review() {
        let old = json!({"agents":[{"existing":{"services":[{"id":"s","all_operations":true,"operations":[{"id":"get"},{"id":"put"}]}],"machines":[{"id":"m","capabilities":{"files":true},"online":false}]},"added":{"machines":[{"id":"x","online":false}]}}]});
        let mut now = old.clone();
        now["agents"][0]["added"]["machines"][0]["online"] = json!(true);
        now["agents"][0]["existing"]["machines"][0]["online"] = json!(true);
        assert!(!changed(&old, &now, 0));
        now["agents"][0]["existing"]["machines"][0]["capabilities"]["files"] = json!(false);
        now["agents"][0]["existing"]["services"][0]["all_operations"] = json!(false);
        now["agents"][0]["existing"]["services"][0]["operations"] = json!([{"id":"get"}]);
        assert!(!changed(&old, &now, 0));
        assert!(changed(&now, &old, 0));
        now["agents"][0]["added"]["machines"][0]["mode"] = json!("separated");
        assert!(changed(&old, &now, 0));
    }
}
