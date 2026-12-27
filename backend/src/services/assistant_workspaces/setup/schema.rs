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
    pub(in crate::services::assistant_workspaces) agents: Vec<Agent>,
    pub(in crate::services::assistant_workspaces) departments: Vec<Department>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::services::assistant_workspaces) struct Department {
    pub name: String,
    pub lead: String,
    pub agents: Vec<String>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(in crate::services::assistant_workspaces) enum Kind {
    Nyxbot,
    Specialist,
    NewSpecialist,
    Connected,
    Cma,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::services::assistant_workspaces) struct Agent {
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
    pub access: Option<crate::models::guild_share::Assignment>,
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
pub(in crate::services::assistant_workspaces) struct Service {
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
    #[serde(default)]
    pub daily_starts: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Confirm {
    pub version: i64,
    pub digest: String,
    pub agent_ref: String,
    pub publication_version: Option<String>,
    pub access: Option<crate::models::guild_share::Assignment>,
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
        && guild_client::contract::common::name_problem(text).is_none()
}

fn distinct(items: &[String]) -> bool {
    let mut seen = HashSet::new();
    items.iter().all(|id| label(id, 256) && seen.insert(id))
}

// Paths contain only schema labels and array indices, never input keys or values.
pub(in crate::services::assistant_workspaces) fn issue(
    path: impl Into<String>,
    reason: &'static str,
) -> Error {
    Error::Plan {
        path: path.into(),
        reason,
    }
}

// Walk only the failed branch of the same schema used by native dispatch.
pub(crate) fn invalid_shape(name: &str, args: &Value) -> Value {
    let (path, reason) = shape_error(args, &tool_schema(name));
    json!({"error":"invalid","path":path,"reason":reason})
}

// Parse the typed request first (including duplicate field rejection). Only
// inspect a rejected document to locate a schema-owned label, never the
// decoder message, an unknown key, or any supplied text.
impl Edit {
    pub(crate) fn parse(raw: &serde_json::value::RawValue) -> Result<Self> {
        serde_json::from_str(raw.get()).map_err(|_| {
            let value: Value = serde_json::from_str(raw.get()).unwrap_or_default();
            let mut spec = tool_schema("revise_workspace");
            let fields = &mut spec["properties"];
            fields.as_object_mut().unwrap().remove("proposal_id");
            fields["daily_starts"] = json!({"type":"integer","minimum":1,"maximum":100000});
            fields["plan"]["properties"]["agents"]["items"]["properties"]["mode"]["enum"] =
                json!(["nyxmode", "ask_every_time", "autopilot"]);
            spec["required"] = json!(["version", "digest", "plan"]);
            let (path, reason) = shape_error(&value, &spec);
            issue(if path.is_empty() { "plan".into() } else { path }, reason)
        })
    }
}

fn shape_error(args: &Value, spec: &Value) -> (String, &'static str) {
    fn locate(value: &Value, spec: &Value, path: &str) -> (String, &'static str) {
        use crate::services::assistant_team_tools::matches_spec;
        let field = |key: &str| {
            if path.is_empty() {
                key.into()
            } else {
                format!("{path}.{key}")
            }
        };
        if let (Some(fields), Some(object)) = (spec["properties"].as_object(), value.as_object()) {
            for key in spec["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if !object.contains_key(key) {
                    return (field(key), "missing_field");
                }
            }
            for (key, s) in fields {
                if let Some(v) = object.get(key)
                    && !matches_spec(v, s)
                {
                    return locate(v, s, &field(key));
                }
            }
            if object.keys().any(|k| !fields.contains_key(k)) {
                return (path.into(), "unknown_field");
            }
        }
        if let Some(items) = value.as_array()
            && spec.get("items").is_some()
        {
            for (i, v) in items.iter().enumerate() {
                if !matches_spec(v, &spec["items"]) {
                    return locate(v, &spec["items"], &format!("{path}[{i}]"));
                }
            }
        }
        (path.into(), "invalid_value")
    }
    let (path, reason) = locate(args, spec, "");
    (
        path.strip_prefix("plan.").unwrap_or(&path).to_string(),
        reason,
    )
}

impl Plan {
    pub(in crate::services::assistant_workspaces) fn validate(&self, human: bool) -> Result<()> {
        if serde_json::to_vec(self).map_err(|_| Error::Invalid)?.len() > 65536 {
            return Err(issue("plan", "too_large"));
        }
        if !label(&self.name, 100) {
            return Err(issue("name", "invalid_name"));
        }
        if !label(&self.goal, 2000) {
            return Err(issue("goal", "invalid_goal"));
        }
        if !(2..=10).contains(&self.key_prefix.len())
            || !self.key_prefix.as_bytes()[0].is_ascii_uppercase()
            || !self
                .key_prefix
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return Err(issue("key_prefix", "invalid_prefix"));
        }
        if !(1..=32).contains(&self.agents.len()) {
            return Err(issue("agents", "invalid_count"));
        }
        if self.departments.len() > 12 {
            return Err(issue("departments", "invalid_count"));
        }
        let mut refs = HashSet::new();
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        for (i, a) in self.agents.iter().enumerate() {
            let bad = |field: &str, reason| issue(format!("agents[{i}].{field}"), reason);
            if !label(&a.reference, 40)
                || !a
                    .reference
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            {
                return Err(bad("ref", "invalid_ref"));
            }
            if !refs.insert(&a.reference) {
                return Err(bad("ref", "duplicate_ref"));
            }
            if !label(&a.job, 240)
                || !crate::services::guild::registration::valid_description(&a.job)
            {
                return Err(bad("job", "invalid_job"));
            }
            if !distinct(&a.skill_ids) {
                return Err(bad("skill_ids", "invalid_selection"));
            }
            if !distinct(&a.machine_ids) {
                return Err(bad("machine_ids", "invalid_selection"));
            }
            if a.services.len() > team::MAX_GRANT_TARGETS {
                return Err(bad("services", "invalid_count"));
            }
            let mut service_ids = HashSet::new();
            for (j, s) in a.services.iter().enumerate() {
                if !label(&s.id, 256) || !service_ids.insert(&s.id) {
                    return Err(bad(&format!("services[{j}]"), "invalid_selection"));
                }
                if s.endpoint_ids
                    .as_ref()
                    .is_some_and(|ops| ops.is_empty() || !distinct(ops))
                {
                    return Err(bad(
                        &format!("services[{j}].endpoint_ids"),
                        "invalid_selection",
                    ));
                }
            }
            if !human && a.mode == Some(AccessMode::Autopilot) {
                return Err(bad("mode", "person_only"));
            }
            match a.kind {
                Kind::NewSpecialist => {
                    let name = a.name.as_deref().unwrap_or_default().to_ascii_lowercase();
                    if a.id.is_some() {
                        return Err(bad("id", "unexpected_field"));
                    }
                    if !team::valid_name(&name) || !names.insert(name) {
                        return Err(bad("name", "invalid_name"));
                    }
                }
                // Keep older unbound CMA placeholders readable. They cannot be approved.
                Kind::Cma if a.id.is_none() => {
                    if !a.name.as_deref().is_some_and(|s| {
                        team::valid_name(s)
                            && guild_client::contract::common::name_problem(s).is_none()
                    }) {
                        return Err(bad("name", "invalid_name"));
                    }
                }
                Kind::Connected if a.id.is_none() && a.name.is_none() => {}
                _ => {
                    let id = a.id.as_deref().unwrap_or_default();
                    if a.name.is_some() {
                        return Err(bad("name", "unexpected_field"));
                    }
                    // CMA IDs belong to a separate inventory from local agents.
                    if !label(id, 256) || !ids.insert((a.kind == Kind::Cma, id)) {
                        return Err(bad("id", "invalid_selection"));
                    }
                    if !human && a.mode.is_some() {
                        return Err(bad("mode", "person_only"));
                    }
                }
            }
            if a.kind == Kind::Cma
                && a.id.as_deref().is_some_and(|id| {
                    crate::services::assistant_cma_gateway::validate_remote_id(id).is_err()
                })
            {
                return Err(bad("id", "invalid_selection"));
            }
            let external = matches!(a.kind, Kind::Connected | Kind::Cma);
            if (external && (a.mode.is_some() || a.model.is_some() || !a.skill_ids.is_empty()))
                || ((external || a.kind == Kind::Nyxbot)
                    && (!a.services.is_empty() || !a.machine_ids.is_empty()))
            {
                return Err(issue(format!("agents[{i}]"), "unsupported_settings"));
            }
        }
        if !refs.contains(&self.coordinator) {
            return Err(issue("coordinator", "unknown_ref"));
        }
        let mut departments = HashSet::new();
        for (i, d) in self.departments.iter().enumerate() {
            if !label(&d.name, 100) || !departments.insert(d.name.to_lowercase()) {
                return Err(issue(format!("departments[{i}].name"), "invalid_name"));
            }
            let mut assigned = HashSet::new();
            for (j, r) in std::iter::once(&d.lead).chain(&d.agents).enumerate() {
                let path = || {
                    if j == 0 {
                        format!("departments[{i}].lead")
                    } else {
                        format!("departments[{i}].agents[{}]", j - 1)
                    }
                };
                if *r == self.coordinator {
                    return Err(issue(path(), "is_coordinator"));
                }
                if !refs.contains(r) {
                    return Err(issue(path(), "unknown_ref"));
                }
                if !assigned.insert(r) {
                    return Err(issue(path(), "duplicate_ref"));
                }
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
                return Err(issue("departments", "cycle"));
            }
        }
        Ok(())
    }

    /// Whether this agent coordinates the workspace or leads a department.
    pub(super) fn directs(&self, reference: &str) -> bool {
        self.coordinator == reference || self.departments.iter().any(|d| d.lead == reference)
    }
}

pub(crate) fn tool_schema(name: &str) -> Value {
    let object = |properties: Value, required: Value| json!({"type":"object","properties":properties,"required":required,"additionalProperties":false});
    let string = |max: usize| json!({"type":"string","minLength":1,"maxLength":max});
    let strings = json!({"type":"array","items":string(256),"uniqueItems":true});
    let access = json!({"type":"string","enum":["owner","department","workspace"],"description":"Who can assign work. Defaults to workspace for organization agents and owner for personal agents. Department includes people with an agent in the same department. The agent owner pays."});
    if name == "workspace_recurring" {
        return super::super::operations::recurring::schema();
    }
    if super::cma::owns(name) {
        return super::cma::schema(name);
    }
    if name == "draft_workspace_share" {
        let fields = json!({"reconnect":{"type":"boolean","description":"Review the existing share and continue this request after the owner saves. Supply only agent_id and workspace_id with this option."},"access":access,"agent_id":string(64),"workspace_id":string(30),"workspace_name":string(200),
            "description":{"type":"string","maxLength":2000},
            "tools":{"type":"string","enum":["off","read","read_and_create"],"description":"What the agent can do with the workspace's work. A coordinator or lead needs read_and_create to give work to others. Defaults to off."},
            "mode":{"type":"string","enum":["nyxmode","ask_every_time"]},
            "show_skills":{"type":"boolean"},"show_model":{"type":"boolean"}});
        return object(fields, json!(["agent_id"]));
    }
    if name == "workspace_add_computer" {
        return object(
            json!({"workspace_id":string(30),"name":string(100),"heca":{"type":"boolean"}}),
            json!(["workspace_id"]),
        );
    }
    if matches!(name, "workspace_leave" | "workspace_computer") {
        return object(json!({"workspace_id":string(30)}), json!(["workspace_id"]));
    }
    if name == "inspect_workspace_setup" {
        return object(
            json!({"proposal_id":string(36),"workspace_id":string(30),"include_archived":{"type":"boolean","description":"Only when asked to include archived workspaces."}}),
            json!([]),
        );
    }
    let service = object(
        json!({"id":string(256),"endpoint_ids":strings}),
        json!(["id"]),
    );
    let mut job = string(240);
    job["description"] = json!(
        "Agent's role. Put any timeline or first tasks the owner supplied in the coordinator's job."
    );
    let agent = object(
        json!({
            "ref":string(40),"kind":{"type":"string","enum":["nyxbot","specialist","new_specialist","connected","cma"]},
            "id":string(256),"name":string(32),"job":job,"model":string(256),
            "access":access,"mode":{"type":"string","enum":["nyxmode","ask_every_time"]},
            "services":{"type":"array","items":service,"maxItems":32},"skill_ids":strings,"machine_ids":strings
        }),
        json!(["ref", "kind", "job"]),
    );
    let department = object(
        json!({"name":string(100),"lead":string(40),"agents":strings}),
        json!(["name", "lead", "agents"]),
    );
    let mut coordinator = string(40);
    coordinator["description"] = json!(
        "Ref of the agent that takes the goals and gives out the work. In a personal workspace default to the owner's own NyxBot, kind nyxbot in agents. Then the owner can ask it about all work in chat or in a connected channel. Use another agent only if the owner asks for one."
    );
    let mut goal = string(2000);
    goal["description"] = json!("Only the owner's stated goal, lightly tidied at most.");
    let plan = object(
        json!({
            "name":string(100),"key_prefix":string(10),"organization_id":{"type":["string","null"],"maxLength":36},"goal":goal,
            "coordinator":coordinator,"agents":{"type":"array","minItems":1,"maxItems":32,"items":agent},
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Create {
    pub version: i64,
    pub digest: String,
    pub confirm_coordinator: bool,
    pub start_goal: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct JobRequest {
    pub version: i64,
    pub digest: String,
    pub key_prefix: Option<String>,
}
