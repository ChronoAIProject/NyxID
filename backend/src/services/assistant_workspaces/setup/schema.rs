use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;

use super::{Error, Result};
use crate::{models::assistant_settings::AccessMode, services::assistant_team_service as team};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    pub name: String,
    pub key_prefix: String,
    #[serde(default)]
    pub organization_id: Option<String>,
    pub goal: String,
    pub coordinator: String,
    pub(super) agents: Vec<Agent>,
    pub(super) departments: Vec<Department>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Department {
    pub name: String,
    pub lead: String,
    pub agents: Vec<String>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Nyxbot,
    Specialist,
    NewSpecialist,
    Connected,
    Cma,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Agent {
    #[serde(rename = "ref")]
    pub reference: String,
    pub kind: Kind,
    pub job: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<AccessMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub services: Vec<Service>,
    #[serde(default)]
    pub skill_ids: Vec<String>,
    #[serde(default)]
    pub machine_ids: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Service {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_ids: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Edit {
    pub version: i64,
    pub digest: String,
    pub plan: Plan,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Confirm {
    pub version: i64,
    pub digest: String,
    pub agent_ref: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Approve {
    pub version: i64,
    pub digest: String,
    pub confirm_coordinator: bool,
}

fn label(text: &str, max: usize) -> bool {
    !text.is_empty()
        && text == text.trim()
        && text.chars().count() <= max
        && !text.chars().any(char::is_control)
}

fn distinct(items: &[String]) -> bool {
    let mut seen = HashSet::new();
    items.iter().all(|id| label(id, 256) && seen.insert(id))
}

impl Plan {
    pub(super) fn validate(&self, human: bool) -> Result<()> {
        if serde_json::to_vec(self).map_err(|_| Error::Invalid)?.len() > 65536
            || !label(&self.name, 100)
            || !label(&self.goal, 2000)
            || !(2..=10).contains(&self.key_prefix.len())
            || !self.key_prefix.as_bytes()[0].is_ascii_uppercase()
            || !self
                .key_prefix
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            || !(1..=32).contains(&self.agents.len())
            || self.departments.len() > 12
        {
            return Err(Error::Invalid);
        }

        let mut refs = HashSet::new();
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        for a in &self.agents {
            let mut service_ids = HashSet::new();
            if !label(&a.reference, 40)
                || !a
                    .reference
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
                || !refs.insert(&a.reference)
                || !label(&a.job, 240)
                || !distinct(&a.skill_ids)
                || !distinct(&a.machine_ids)
                || a.services.len() > team::MAX_GRANT_TARGETS
                || a.services.iter().any(|s| {
                    !label(&s.id, 256)
                        || !service_ids.insert(&s.id)
                        || s.endpoint_ids
                            .as_ref()
                            .is_some_and(|ops| ops.is_empty() || !distinct(ops))
                })
                || (!human && a.mode == Some(AccessMode::Autopilot))
            {
                return Err(Error::Invalid);
            }
            match a.kind {
                Kind::NewSpecialist | Kind::Cma => {
                    let name = a
                        .name
                        .as_deref()
                        .ok_or(Error::Invalid)?
                        .to_ascii_lowercase();
                    if a.id.is_some() || !team::valid_name(&name) || !names.insert(name) {
                        return Err(Error::Invalid);
                    }
                }
                _ => {
                    let id = a.id.as_deref().ok_or(Error::Invalid)?;
                    if a.name.is_some()
                        || !label(id, 256)
                        || !ids.insert(id)
                        || (!human && a.mode.is_some())
                    {
                        return Err(Error::Invalid);
                    }
                }
            }
            let external = matches!(a.kind, Kind::Connected | Kind::Cma);
            if (external && (a.mode.is_some() || a.model.is_some()))
                || ((external || a.kind == Kind::Nyxbot)
                    && (!a.services.is_empty() || !a.machine_ids.is_empty()))
                || (external && !a.skill_ids.is_empty())
            {
                return Err(Error::Invalid);
            }
        }
        let mut departments = HashSet::new();
        if !refs.contains(&self.coordinator) {
            return Err(Error::Invalid);
        }
        for d in &self.departments {
            let mut assigned = HashSet::from([&self.coordinator]);
            if !label(&d.name, 100)
                || !departments.insert(d.name.to_lowercase())
                || std::iter::once(&d.lead)
                    .chain(&d.agents)
                    .any(|r| !refs.contains(r) || !assigned.insert(r))
            {
                return Err(Error::Invalid);
            }
        }
        // Leads can report to other leads. Remove each layer with no
        // remaining incoming edge. A nonempty fixed point is a cycle.
        while !refs.is_empty() {
            let reports: HashSet<_> = self
                .departments
                .iter()
                .filter(|d| refs.contains(&d.lead))
                .flat_map(|d| &d.agents)
                .collect();
            let before = refs.len();
            refs.retain(|r| reports.contains(r));
            if before == refs.len() {
                return Err(Error::Invalid);
            }
        }
        Ok(())
    }
}

pub(crate) fn tool_schema(name: &str) -> Value {
    let object = |properties: Value, required: Value| json!({"type":"object","properties":properties,"required":required,"additionalProperties":false});
    let string = |max: usize| json!({"type":"string","minLength":1,"maxLength":max});
    let strings = json!({"type":"array","items":string(256),"uniqueItems":true});
    if name == "inspect_workspace_setup" {
        return object(json!({"proposal_id":string(36)}), json!([]));
    }
    let service = object(
        json!({"id":string(256),"endpoint_ids":strings}),
        json!(["id"]),
    );
    let agent = object(
        json!({
            "ref":string(40),"kind":{"type":"string","enum":["nyxbot","specialist","new_specialist","connected","cma"]},
            "id":string(256),"name":string(32),"job":string(240),"model":string(256),
            "mode":{"type":"string","enum":["nyxmode","ask_every_time"]},
            "services":{"type":"array","items":service,"maxItems":32},"skill_ids":strings,"machine_ids":strings
        }),
        json!(["ref", "kind", "job"]),
    );
    let department = object(
        json!({"name":string(100),"lead":string(40),"agents":strings}),
        json!(["name", "lead", "agents"]),
    );
    let plan = object(
        json!({
            "name":string(100),"key_prefix":string(10),"organization_id":{"type":["string","null"],"maxLength":36},"goal":string(2000),
            "coordinator":string(40),"agents":{"type":"array","minItems":1,"maxItems":32,"items":agent},
            "departments":{"type":"array","maxItems":12,"items":department}
        }),
        json!([
            "name",
            "key_prefix",
            "goal",
            "coordinator",
            "agents",
            "departments"
        ]),
    );
    if name == "draft_workspace" {
        object(json!({"plan":plan}), json!(["plan"]))
    } else {
        object(
            json!({"proposal_id":string(36),"version":{"type":"integer","minimum":1},"digest":string(64),"plan":plan}),
            json!(["proposal_id", "version", "digest", "plan"]),
        )
    }
}
