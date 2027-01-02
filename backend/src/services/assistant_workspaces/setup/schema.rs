use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{borrow::Cow, collections::HashSet};

use super::{Error, Result};
use crate::{models::assistant_settings::AccessMode, services::assistant_team_service as team};

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key_prefix: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(skip)]
    pub(super) vacancy_overrides: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub organization_id: Option<String>,
    #[serde(default)]
    pub goal: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub coordinator: String,
    pub(in crate::services::assistant_workspaces) agents: Vec<Agent>,
    #[serde(default)]
    pub(in crate::services::assistant_workspaces) departments: Vec<Department>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::services::assistant_workspaces) struct Department {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instructions: String,
    pub lead: String,
    pub agents: Vec<String>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(in crate::services::assistant_workspaces) enum Kind {
    Nyxbot,
    Specialist,
    NewSpecialist,
    WorkspaceAgent,
    Connected,
    Cma,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::services::assistant_workspaces) struct Agent {
    // Set only from a sealed template snapshot, never by the client.
    #[serde(skip)]
    pub open: bool,
    #[serde(skip)]
    pub role_skills: super::templates::skills::RoleSkills,
    #[serde(rename = "ref")]
    pub reference: String,
    pub kind: Kind,
    pub job: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub department_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_access: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<AccessMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<crate::models::guild_share::Assignment>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub tools: Option<crate::models::guild_share::Tools>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub services: Vec<Service>,
    #[serde(default)]
    pub skill_ids: Vec<String>,
    #[serde(default)]
    pub machine_ids: Vec<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub instructions: Option<String>,
    #[serde(skip)]
    pub template_instructions: Option<String>,
    #[serde(skip)]
    pub clear_instructions: bool,
}

impl Agent {
    pub(super) fn validate_instructions(&self, i: usize) -> Result<()> {
        if let Some(text) = &self.instructions {
            let bad = |reason| issue(format!("agents[{i}].instructions"), reason);
            if !matches!(self.kind, Kind::NewSpecialist | Kind::Specialist) {
                return Err(bad("unsupported_settings"));
            }
            if text.is_empty() || !valid_department_text(text, MAX_INSTRUCTIONS) {
                return Err(bad("invalid_value"));
            }
        }
        Ok(())
    }

    pub(super) fn matches_hire_access(&self, row: &Value) -> bool {
        self.department_id.is_none()
            || (row["access"] == json!(self.access) && row["sharing"]["tools"] == json!(self.tools))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::services::assistant_workspaces) struct Service {
    pub id: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub endpoint_ids: Option<Vec<String>>,
}

// Omission is distinct from an explicit null in a permission choice.
fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    from: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(from).map(Some)
}

/// Guild's highest number. A workspace can never use it up, so it means no limit.
pub(crate) const NO_LIMIT: u32 = u32::MAX;
pub(in crate::services::assistant_workspaces) const MAX_DEPTH: u32 = 10;
pub(in crate::services::assistant_workspaces) const MAX_CHILDREN: u32 = 100;

/// Daily starts as people and apps write them: a number, or "unlimited".
pub(crate) fn starts(value: &Value) -> Option<u32> {
    let count = match value.as_str() {
        Some("unlimited") => NO_LIMIT,
        _ => value.as_u64()?.try_into().ok()?,
    };
    valid_starts(count).then_some(count)
}

pub(crate) fn valid_starts(count: u32) -> bool {
    (1..=100_000).contains(&count) || count == NO_LIMIT
}

pub(super) fn optional_starts<'de, D: serde::Deserializer<'de>>(
    from: D,
) -> std::result::Result<Option<u32>, D::Error> {
    let Some(value) = Option::<Value>::deserialize(from)? else {
        return Ok(None);
    };
    starts(&value)
        .map(Some)
        .ok_or_else(|| serde::de::Error::custom("invalid starts"))
}

fn credits_spec(description: &str) -> Value {
    json!({"type":"string","pattern":"^[0-9]{1,10}([.][0-9]{1,6})?$","maxLength":17,
        "description":format!("{description} Decimal credits from 0 to 9007199254.740991. Omit to keep the current setting.")})
}

fn starts_spec() -> Value {
    json!({"oneOf":[
        {"type":"integer","minimum":1,"maximum":100000},
        {"type":"string","enum":["unlimited"]},
    ]})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Edit {
    pub version: i64,
    pub digest: String,
    pub plan: Plan,
    #[serde(default)]
    pub daily_starts: Option<u32>,
    #[serde(default)]
    pub refresh_only: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Confirm {
    pub version: i64,
    pub digest: String,
    pub agent_ref: String,
    #[serde(default)]
    pub confirm_instructions: bool,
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

// England, Scotland and Wales. Only these emoji are spelled with tag
// characters, which hide text everywhere else.
const TAG_FLAGS: [&str; 3] = [
    "\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}",
    "\u{1f3f4}\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}",
    "\u{1f3f4}\u{e0067}\u{e0062}\u{e0077}\u{e006c}\u{e0073}\u{e007f}",
];

/// The rule for text that a person wrote or already approved. A stricter rule
/// here would stop a plan that was approved before an update.
pub(in crate::services::assistant_workspaces) fn valid_department_text(
    text: &str,
    max: usize,
) -> bool {
    text.chars().count() <= max
        && !team::looks_secret(text)
        && !without_flags(text).chars().any(|c| {
            (c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
                || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}' | '\u{e0000}'..='\u{e007f}')
        })
}

/// The rule for new text from an agent or an app that a person approves.
pub(in crate::services::assistant_workspaces) fn visible_text(text: &str, max: usize) -> bool {
    valid_department_text(text, max) && !hides(&without_flags(text))
}

/// A name that a person reads inside the page's own sentence.
pub(in crate::services::assistant_workspaces) fn visible_name(name: &str, max: usize) -> bool {
    visible_text(name, max)
        && !name.contains("whsec_")
        && guild_client::contract::common::name_problem(name).is_none()
}

// A visible mark in place of each flag keeps its neighbours from forming
// another, and counts as something that a person sees.
fn without_flags(text: &str) -> Cow<'_, str> {
    TAG_FLAGS
        .iter()
        .fold(Cow::Borrowed(text), |t, flag| match t.contains(flag) {
            true => Cow::Owned(t.replace(flag, "\u{25a0}")),
            false => t,
        })
}

/// Whether a person would miss a part of the text, or see nothing at all.
fn hides(text: &str) -> bool {
    // Emoji, several scripts and pasted text need characters without a shape
    // of their own. Two can follow each other; a longer row hides data.
    let mut row = 0;
    let mut seen = text.is_empty();
    text.chars().any(|c| {
        let shapeless = matches!(c, '\u{ad}' | '\u{34f}' | '\u{115f}' | '\u{1160}' | '\u{17b4}'
            | '\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200d}' | '\u{2060}'
            | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}'
            | '\u{e0100}'..='\u{e01ef}');
        row = if shapeless { row + 1 } else { 0 };
        seen |= !shapeless && !c.is_whitespace() && c != '\u{2800}';
        row > 2
            || matches!(c, '\u{2061}'..='\u{206f}' | '\u{fff0}'..='\u{fffb}'
                | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}'
                | '\u{e0080}'..='\u{e00ff}' | '\u{e01f0}'..='\u{e0fff}')
    }) || !seen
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
        hint: None,
    }
}

pub(super) const WORKSPACE_AGENT_FIELDS: [&str; 4] = ["ref", "kind", "id", "job"];

fn workspace_agent_fields(row: &Value) -> bool {
    row["kind"] == "workspace_agent"
        && row.as_object().is_some_and(|fields| {
            fields.len() == WORKSPACE_AGENT_FIELDS.len()
                && WORKSPACE_AGENT_FIELDS
                    .iter()
                    .all(|key| fields.contains_key(*key))
        })
}

fn invalid_workspace_agent_fields(plan: &Value) -> Option<String> {
    let i = plan["agents"]
        .as_array()?
        .iter()
        .position(|row| row["kind"] == "workspace_agent" && !workspace_agent_fields(row))?;
    Some(format!("agents[{i}]"))
}

// Walk only the failed branch of the same schema used by native dispatch.
pub(crate) fn invalid_shape(name: &str, args: &Value) -> Value {
    if name == "draft_workspace" && args.get("template_id").is_some() && args.get("plan").is_some()
    {
        return json!({
            "error":"invalid", "path":"arguments", "reason":"unknown_field",
            "expected":{"allowed_fields":["template_id","version"]},
            "fix":"Send only template_id and version to open the draft. Then use nyxid__revise_workspace to change it."
        });
    }
    let spec = if matches!(name, "draft_workspace" | "revise_workspace") {
        let hire = args["plan"].get("workspace_id").is_some();
        if hire && let Some(path) = invalid_workspace_agent_fields(&args["plan"]) {
            return diagnostic(name, &path, "workspace_agent_fields");
        }
        plan_spec(name, hire)
    } else {
        tool_schema(name)
    };
    let (path, reason) = shape_error(args, &spec);
    describe_issue(name, &path, reason, Some(spec))
}

// Return only server-owned paths and schema constraints. In particular
// never put a rejected value or an unexpected property name in the reply.
pub(super) fn diagnostic(name: &str, path: &str, reason: &str) -> Value {
    describe_issue(name, path, reason, None)
}

fn describe_issue(name: &str, path: &str, reason: &str, spec: Option<Value>) -> Value {
    let mut reply = json!({"error":"invalid","path":path,"reason":reason});
    let workspace_agent = matches!(
        reason,
        "existing_workspace_agent"
            | "workspace_agent_id"
            | "workspace_agent_fields"
            | "already_coordinator"
    );
    if !workspace_agent && !matches!(name, "draft_workspace" | "revise_workspace") {
        return reply;
    }
    let schema = spec.unwrap_or_else(|| {
        let hire = workspace_agent
            || path.contains("department_id")
            || path == "workspace_id"
            || path.ends_with(".tools");
        plan_spec(name, hire)
    });
    let mut item = &schema;
    if !path.is_empty() && !path.starts_with("plan.") && schema["properties"].get(path).is_none() {
        item = &item["properties"]["plan"];
    }
    reply["expected"] = expectation(item, path, &Value::Null);
    if reason == "workspace_agent_fields" {
        reply["expected"] = json!({"type":"object","allowed_fields":WORKSPACE_AGENT_FIELDS,"required":WORKSPACE_AGENT_FIELDS});
    }
    if path.ends_with(".access") {
        reply["expected"]["description"] = json!(
            "Who can assign work. Defaults to workspace for new department specialists in an existing workspace. In a new workspace the default is owner for personal agents and workspace for organization agents."
        );
    }
    if path.is_empty() {
        reply["path"] = json!("arguments");
    }
    let fix = match reason {
        "missing_field" => "Supply this required field.",
        "unknown_field" => "Remove any field outside allowed_fields from this object.",
        "invalid_prefix" => "Use 2–10 uppercase letters or digits starting with a letter.",
        "invalid_ref" => {
            "Choose a unique ref of up to 40 ASCII letters, digits, underscores or hyphens."
        }
        "duplicate_ref" => {
            "Use each ref once. A department lead is already included and must be omitted from its agents."
        }
        "skill_selection_requires_owner" => {
            "Keep the previous selection or omit skill_ids. Only the owner can add a role skill on the card."
        }
        "unknown_ref" => {
            "Use the exact ref of an agent in this plan, not its name or inventory ID."
        }
        "is_coordinator" => {
            "Keep the coordinator outside departments. Choose a different lead or remove this entry."
        }
        "cycle" => "Remove the circular reporting relationship between department leads.",
        "invalid_value" if path.starts_with("agents[") && path.ends_with(".instructions") => {
            "Use 1 to 8,000 characters of visible text without credentials."
        }
        "unsupported_settings" if path.ends_with(".instructions") => {
            "Use instructions only for a new specialist or a specialist you own."
        }
        "unsupported_settings" | "unexpected_field" | "person_only" => {
            "Omit this field for this agent and preserve its existing settings."
        }
        "existing_workspace_agent" => {
            "Use new_specialist for a department. Only a plan with workspace_id can appoint a workspace_agent. Set coordinator to its ref and use the exact id from nyxid__guild_list_agents."
        }
        "workspace_agent_fields" => "For workspace_agent send only ref, kind, id and job.",
        "workspace_agent_id" => {
            "Copy the exact id of an active, enabled agent from nyxid__guild_list_agents for this workspace."
        }
        "agent_kind" => "Copy the kind that matches the exact agent ID in the inventory.",
        "invalid_name" if path.starts_with("agents[") => {
            "Use a distinct name. For a new specialist use 1–32 ASCII letters, digits or hyphens, starting with a letter or digit. For a computer use a visible single line."
        }
        "invalid_name" => "Use a distinct visible name on one line without surrounding whitespace.",
        "invalid_goal" | "invalid_job" => {
            "Use one nonempty line without surrounding whitespace, credentials or control characters."
        }
        "invalid_selection"
        | "unknown_agent"
        | "unknown_model"
        | "unknown_service"
        | "unknown_skill"
        | "unknown_operation"
        | "invalid_operation"
        | "unknown_machine"
        | "unknown_organization" => {
            "Refresh inspect_workspace_setup. Use distinct IDs from the matching inventory and only operations of the selected service. For a computer use name and omit id."
        }
        "computer_access" => {
            "Computer agents support owner or workspace access during setup. Use owner unless the person explicitly requested workspace access."
        }
        "computer_name" => {
            "For the owner’s computer supply a name and omit id. For a connected app omit name and use the chosen key id from inventory."
        }
        "computer_unavailable" => {
            "Computer setup is unavailable. Keep this computer in the plan and tell the owner setup must wait."
        }
        "already_coordinator" => {
            "This agent already coordinates this workspace. Choose a different agent or omit the appointment."
        }
        "already_granted" => "Omit this existing permission. Request additions only.",
        "name_taken" => "Choose an unused handle or use the existing specialist ID.",
        "invalid_count" => {
            "Use the permitted number of distinct entries, including existing grants."
        }
        "scopes_disabled" => "Operation selection is unavailable. Do not request broader access.",
        "too_large" => "Shorten the plan to at most 65536 bytes.",
        "template_limit" => "A person keeps at most 100 templates. Delete one first.",
        _ => "Use the type, choices and limits in expected.",
    };
    reply["fix"] = json!(fix);
    reply
}

fn tagged_variants(item: &Value) -> Option<&[Value]> {
    let choices = item["oneOf"].as_array()?;
    (!choices.is_empty()
        && choices
            .iter()
            .all(|v| v["properties"]["type"]["const"].is_string()))
    .then_some(choices)
}

fn matching_variant<'a>(choices: &'a [Value], value: &Value) -> Option<&'a Value> {
    let tag = value["type"].as_str()?;
    choices
        .iter()
        .find(|v| v["properties"]["type"]["const"] == tag)
}

fn tag_schema(choices: &[Value]) -> Value {
    let tags = choices
        .iter()
        .map(|v| &v["properties"]["type"]["const"])
        .collect::<Vec<_>>();
    json!({"type":"string","enum":tags})
}

pub(super) fn expectation(mut item: &Value, path: &str, mut value: &Value) -> Value {
    for field in path.split('.').filter(|s| !s.is_empty()) {
        if let Some((key, index)) = field.split_once('[') {
            item = &item["properties"][key]["items"];
            value = index
                .trim_end_matches(']')
                .parse::<usize>()
                .ok()
                .and_then(|i| value[key].get(i))
                .unwrap_or(&Value::Null);
        } else if field == "type"
            && let Some(choices) = tagged_variants(item)
        {
            return tag_schema(choices);
        } else {
            item = &item["properties"][field];
            value = &value[field];
        }
        if let Some(choices) = tagged_variants(item)
            && let Some(variant) = matching_variant(choices, value)
        {
            item = variant;
        }
    }
    let mut expected = json!({});
    for key in [
        "type",
        "description",
        "enum",
        "pattern",
        "minLength",
        "maxLength",
        "maxItems",
        "minItems",
        "minimum",
        "maximum",
        "const",
        "required",
        "uniqueItems",
    ] {
        if let Some(v) = item.get(key) {
            expected[key] = v.clone();
        }
    }
    if let Some(fields) = item["properties"].as_object() {
        expected["allowed_fields"] = json!(fields.keys().collect::<Vec<_>>());
    }
    if let Some(choices) = tagged_variants(item) {
        let fields: std::collections::BTreeSet<_> = choices
            .iter()
            .filter_map(|v| v["properties"].as_object())
            .flat_map(|p| p.keys())
            .collect();
        let mut required = choices[0]["required"].clone();
        if let Some(keys) = required.as_array_mut() {
            for choice in &choices[1..] {
                keys.retain(|key| {
                    choice["required"]
                        .as_array()
                        .is_some_and(|other| other.contains(key))
                });
            }
        }
        expected["type"] = json!("object");
        expected["allowed_fields"] = json!(fields);
        expected["required"] = required;
        expected["properties"]["type"] = tag_schema(choices);
    } else if let Some(choices) = item["oneOf"].as_array()
        && choices.iter().all(|v| v["type"] == "string")
    {
        let values = choices
            .iter()
            .flat_map(|v| {
                v.get("const")
                    .into_iter()
                    .chain(v["enum"].as_array().into_iter().flatten())
            })
            .collect::<Vec<_>>();
        expected["type"] = json!("string");
        expected["enum"] = json!(values);
    }
    expected
}

impl Edit {
    pub(crate) fn parse(raw: &serde_json::value::RawValue) -> Result<Self> {
        // Keep duplicate-field rejection. Typed defaults hide explicit nulls and empty arrays.
        let edit = serde_json::from_str::<Self>(raw.get());
        let value = match edit {
            Ok(edit) if edit.plan.workspace_agent().is_none() => return Ok(edit),
            _ => serde_json::from_str::<Value>(raw.get()).unwrap_or_default(),
        };
        if let Ok(edit) = &edit {
            edit.plan.check_workspace_agent_fields(&value["plan"])?;
        } else if let Some(path) = invalid_workspace_agent_fields(&value["plan"]) {
            return Err(issue(path, "workspace_agent_fields"));
        }
        edit.map_err(|_| {
            let mut spec = plan_spec("revise_workspace", false);
            let fields = &mut spec["properties"];
            fields.as_object_mut().unwrap().remove("proposal_id");
            fields["daily_starts"] = starts_spec();
            fields["refresh_only"] = json!({"type":"boolean"});
            fields["plan"]["properties"]["agents"]["items"]["properties"]["mode"]["enum"] =
                json!(["nyxmode", "ask_every_time", "autopilot"]);
            spec["required"] = json!(["version", "digest", "plan"]);
            let (path, reason) = shape_error(&value, &spec);
            issue(if path.is_empty() { "plan".into() } else { path }, reason)
        })
    }
}

pub(super) fn plan_spec(name: &str, hire: bool) -> Value {
    let mut spec = tool_schema(name);
    let field = &mut spec["properties"]["plan"];
    *field = field["oneOf"][usize::from(hire)].take();
    if hire {
        spec["properties"]
            .as_object_mut()
            .unwrap()
            .remove("daily_starts");
    }
    spec
}

pub(super) fn shape_error(args: &Value, spec: &Value) -> (String, &'static str) {
    fn locate(value: &Value, spec: &Value, path: &str) -> (String, &'static str) {
        use crate::services::assistant_team_tools::matches_spec;
        let field = |key: &str| {
            if path.is_empty() {
                key.into()
            } else {
                format!("{path}.{key}")
            }
        };
        if value.is_object()
            && let Some(choices) = tagged_variants(spec)
        {
            if let Some(choice) = matching_variant(choices, value) {
                return locate(value, choice, path);
            }
            return (
                field("type"),
                if value.get("type").is_some() {
                    "invalid_value"
                } else {
                    "missing_field"
                },
            );
        }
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

pub(super) const MAX_INSTRUCTIONS: usize = 8_000;

impl Plan {
    pub(super) fn has_instructions(&self) -> bool {
        self.agents.iter().any(|a| a.instructions.is_some())
    }

    pub(in crate::services::assistant_workspaces) fn vacant(&self, reference: &str) -> bool {
        self.agents
            .iter()
            .any(|a| a.reference == reference && a.open)
    }

    pub(in crate::services::assistant_workspaces) fn appoints(&self) -> bool {
        self.workspace_id.is_some() && !self.coordinator.is_empty()
    }

    pub(in crate::services::assistant_workspaces) fn workspace_agent(&self) -> Option<&Agent> {
        self.agents.iter().find(|a| a.kind == Kind::WorkspaceAgent)
    }

    pub(super) fn check_workspace_agent_fields(&self, raw: &Value) -> Result<()> {
        for (i, agent) in self.agents.iter().enumerate() {
            if agent.kind == Kind::WorkspaceAgent && !workspace_agent_fields(&raw["agents"][i]) {
                return Err(issue(format!("agents[{i}]"), "workspace_agent_fields"));
            }
        }
        Ok(())
    }

    pub(super) fn has_hire_access(&self) -> bool {
        self.agents.iter().any(|a| a.tools.is_some())
    }

    pub(super) fn default_hire(&mut self) {
        if self.workspace_id.is_some() {
            for a in &mut self.agents {
                use crate::models::guild_share::Assignment;
                if a.kind == Kind::WorkspaceAgent {
                    continue;
                }
                if a.reference == self.coordinator {
                    a.access = Some(Assignment::Owner);
                } else {
                    // Omitted choices keep the legacy confirmation format.
                    if a.access.is_some() {
                        a.tools.get_or_insert_default();
                    }
                    a.access.get_or_insert(Assignment::Workspace);
                }
            }
        }
    }

    pub(super) fn default_nyxbot(&mut self, id: &str) {
        for agent in &mut self.agents {
            if agent.kind == Kind::Nyxbot && agent.id.is_none() {
                agent.id = Some(id.to_owned());
            }
        }
    }

    pub(super) fn encoded_len(&self) -> Result<usize> {
        Ok(serde_json::to_vec(self).map_err(|_| Error::Invalid)?.len())
    }

    pub(in crate::services::assistant_workspaces) fn validate(&self, human: bool) -> Result<()> {
        if self.encoded_len()? > MAX_PLAN_BYTES {
            return Err(issue("plan", "too_large"));
        }
        if let Some(id) = &self.workspace_id {
            if guild_client::contract::ids::WorkspaceId::try_from(id.to_owned()).is_err() {
                return Err(issue("workspace_id", "invalid_selection"));
            }
            if !self.name.is_empty()
                || !self.key_prefix.is_empty()
                || self.organization_id.is_some()
                || !self.goal.is_empty()
                || !self.departments.is_empty()
            {
                return Err(issue("workspace_id", "unsupported_settings"));
            }
        } else if !label(&self.name, 100) {
            return Err(issue("name", "invalid_name"));
        }
        if !self.goal.is_empty() && !label(&self.goal, 2000) {
            return Err(issue("goal", "invalid_goal"));
        }
        if self.workspace_id.is_none()
            && (!(2..=10).contains(&self.key_prefix.len())
                || !self.key_prefix.as_bytes()[0].is_ascii_uppercase()
                || !self
                    .key_prefix
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
        {
            return Err(issue("key_prefix", "invalid_prefix"));
        }
        if !(1..=32).contains(&self.agents.len()) {
            return Err(issue("agents", "invalid_count"));
        }
        if self.departments.len() > 16 {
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
            if !label(&a.job, MAX_JOB)
                || !crate::services::guild::registration::valid_description(&a.job)
            {
                return Err(bad("job", "invalid_job"));
            }
            a.validate_instructions(i)?;
            if a.tools.is_some() && (self.workspace_id.is_none() || a.reference == self.coordinator)
            {
                return Err(bad("tools", "unexpected_field"));
            }
            if a.kind == Kind::WorkspaceAgent {
                if !self.appoints() || a.reference != self.coordinator || a.open {
                    return Err(bad("kind", "existing_workspace_agent"));
                }
                if a.department_id.is_some() {
                    return Err(bad("department_id", "is_coordinator"));
                }
                if a.access.is_some() {
                    return Err(bad("access", "unexpected_field"));
                }
                if a.id.as_ref().is_none_or(|id| {
                    guild_client::contract::ids::AgentId::try_from(id.clone()).is_err()
                }) {
                    return Err(bad("id", "workspace_agent_id"));
                }
            } else if self.appoints() && a.reference == self.coordinator {
                if !matches!(a.kind, Kind::NewSpecialist | Kind::Specialist) || a.open {
                    return Err(bad("kind", "existing_workspace_agent"));
                }
                if a.department_id.is_some() {
                    return Err(bad("department_id", "is_coordinator"));
                }
                if a.access.is_none()
                    || (a.kind == Kind::NewSpecialist
                        && a.access == Some(crate::models::guild_share::Assignment::Department))
                {
                    return Err(bad("access", "invalid_selection"));
                }
                // Appointing an existing specialist never edits its personal settings.
                if a.kind == Kind::Specialist
                    && (a.mode.is_some()
                        || a.model.is_some()
                        || !a.services.is_empty()
                        || !a.skill_ids.is_empty()
                        || !a.machine_ids.is_empty())
                {
                    return Err(bad("kind", "unsupported_settings"));
                }
            } else if self.workspace_id.is_some() {
                if a.kind != Kind::NewSpecialist {
                    return Err(bad("kind", "existing_workspace_agent"));
                }
                let department = a.department_id.as_deref().unwrap_or_default();
                if guild_client::contract::ids::DepartmentId::try_from(department.to_owned())
                    .is_err()
                {
                    return Err(bad("department_id", "invalid_selection"));
                }
                if a.access.is_none() {
                    return Err(bad("access", "invalid_selection"));
                }
                if a.access == Some(crate::models::guild_share::Assignment::Owner)
                    && a.tools.is_none()
                {
                    return Err(bad("tools", "missing_field"));
                }
            } else if a.department_id.is_some() {
                return Err(bad("department_id", "unexpected_field"));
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
                Kind::Connected if a.id.is_none() && a.name.is_some() => {
                    if !a.name.as_deref().is_some_and(|name| {
                        label(name, 32)
                            && crate::services::guild::registration::valid_description(name)
                    }) {
                        return Err(bad("name", "invalid_name"));
                    }
                }
                // Previously staged, unbound key requests stay blocked.
                Kind::Connected if a.id.is_none() => {
                    if !human && !a.open {
                        return Err(bad("name", "computer_name"));
                    }
                }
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
            let computer = a.kind == Kind::Connected && a.id.is_none() && a.name.is_some();
            if let Some(program) = &a.program
                && (!computer || !matches!(program.as_str(), "codex" | "claude"))
            {
                return Err(bad("program", "invalid_value"));
            }
            if let Some(access) = &a.repository_access
                && (!computer || !matches!(access.as_str(), "read" | "edit"))
            {
                return Err(bad("repository_access", "invalid_value"));
            }
            let external = matches!(a.kind, Kind::Connected | Kind::Cma | Kind::WorkspaceAgent);
            for (field, present) in [
                ("mode", external && a.mode.is_some()),
                ("model", external && a.model.is_some()),
                ("skill_ids", external && !a.skill_ids.is_empty()),
                (
                    "services",
                    (external || a.kind == Kind::Nyxbot) && !a.services.is_empty(),
                ),
                (
                    "machine_ids",
                    (external || a.kind == Kind::Nyxbot) && !a.machine_ids.is_empty(),
                ),
            ] {
                if present {
                    return Err(bad(field, "unsupported_settings"));
                }
            }
        }
        if (self.workspace_id.is_none() || self.appoints()) && !refs.contains(&self.coordinator) {
            return Err(issue("coordinator", "unknown_ref"));
        }
        let mut departments = HashSet::new();
        for (i, d) in self.departments.iter().enumerate() {
            if !label(&d.name, 100) || !departments.insert(d.name.to_lowercase()) {
                return Err(issue(format!("departments[{i}].name"), "invalid_name"));
            }
            for (field, text, max) in [
                ("description", &d.description, 2000),
                ("instructions", &d.instructions, 20000),
            ] {
                if !valid_department_text(text, max) {
                    return Err(issue(format!("departments[{i}].{field}"), "invalid_value"));
                }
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
        if human { Ok(()) } else { self.visible() }
    }

    /// An agent or an app wrote this text, and a person approves what they see.
    fn visible(&self) -> Result<()> {
        let mut texts = vec![
            ("name".to_owned(), "invalid_name", self.name.as_str()),
            ("goal".into(), "invalid_goal", &self.goal),
        ];
        for (i, a) in self.agents.iter().enumerate() {
            let name = a.name.as_deref().unwrap_or_default();
            texts.push((format!("agents[{i}].name"), "invalid_name", name));
            texts.push((format!("agents[{i}].job"), "invalid_job", &a.job));
            if let Some(text) = &a.instructions {
                texts.push((format!("agents[{i}].instructions"), "invalid_value", text));
            }
        }
        for (i, d) in self.departments.iter().enumerate() {
            texts.push((format!("departments[{i}].name"), "invalid_name", &d.name));
            for (field, text) in [
                ("description", &d.description),
                ("instructions", &d.instructions),
            ] {
                texts.push((format!("departments[{i}].{field}"), "invalid_value", text));
            }
        }
        match texts
            .into_iter()
            .find(|(.., text)| !visible_text(text, usize::MAX))
        {
            Some((path, reason, _)) => Err(issue(path, reason)),
            None => Ok(()),
        }
    }

    /// Whether this agent coordinates the workspace or leads a department.
    pub(super) fn directs(&self, reference: &str) -> bool {
        self.coordinator == reference || self.departments.iter().any(|d| d.lead == reference)
    }
}

// A public workspace description can carry up to 2,000 characters.
const MAX_JOB: usize = 2_000;
pub(super) const MAX_PLAN_BYTES: usize = 65536;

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
            "tools":{"type":"string","enum":["off","read","read_and_create"],"description":"Organization agents only. What the agent can do with the workspace's work. A coordinator or lead needs read_and_create to give work to others. Defaults to off."},
            "mode":{"type":"string","enum":["nyxmode","ask_every_time"],"description":"Organization agents only."},
            "show_skills":{"type":"boolean"},"show_model":{"type":"boolean"}});
        return object(fields, json!(["agent_id"]));
    }
    if name == "workspace_add_computer" {
        return object(
            json!({"workspace_id":string(30),"name":string(100),"heca":{"type":"boolean"}}),
            json!(["workspace_id"]),
        );
    }
    if name == "workspace_answer" {
        return object(
            json!({"cursor":string(2048),"workspace_id":string(30),"ask_id":string(30),
        "revision":{"type":"integer","minimum":1},
        "kind":{"type":"string","enum":["question","review","routing","decision"]},
        "text":string(20000),"agent_id":string(30),"verdict":{"type":"string","enum":["approve","request_changes"]},
        "choice":{"type":"string","enum":["continue","cancel","accept","reassign"]}}),
            json!([]),
        );
    }
    if name == "workspace_action" {
        return object(
            json!({"workspace_id":string(30),
            "operation":{"type":"string","enum":["archive","restore","repeat","remove_agent","restore_agent","edit_work"]},
            "title":string(200),"goal":string(20000),"restart":{"type":"boolean"},
            "acceptance_criteria":{"type":"array","maxItems":50,"items":string(1000)},
            "item":string(64),"agent_id":string(30),"revision":{"type":"integer","minimum":1,"maximum":guild_client::contract::common::HIGHEST}}),
            json!(["workspace_id", "operation"]),
        );
    }
    if name == "workspace_role" {
        return object(
            json!({"workspace_id":string(30),"person":string(100),"role":{"type":"string","enum":["owner","admin","member","viewer"]}}),
            json!(["workspace_id", "person", "role"]),
        );
    }
    if name == "workspace_settings" {
        return object(
            json!({"workspace_id":string(30),"starts":starts_spec(),
                "max_depth":{"type":"integer","minimum":1,"maximum":MAX_DEPTH,"description":"Levels below a goal."},
                "max_children":{"type":"integer","minimum":1,"maximum":MAX_CHILDREN,"description":"Direct parts of one step, open and closed."},
                "goal_credits":credits_spec("One goal and its parts."),
                "period_credits":credits_spec("Across the workspace in its current rolling period.")}),
            json!(["workspace_id"]),
        );
    }
    if name == "workspace_computer" {
        return object(
            json!({"workspace_id":string(30),"owner_requested_settings":{"type":"boolean"},
            "agent_id":string(30),"name":string(100),"description":{"type":"string","maxLength":2000},
            "offered_by":{"type":"string","enum":["owner","department","workspace"]}}),
            json!(["workspace_id"]),
        );
    }
    if name == "workspace_leave" {
        return object(json!({"workspace_id":string(30)}), json!(["workspace_id"]));
    }
    if name == "inspect_workspace_setup" {
        return object(
            json!({"proposal_id":string(36),"workspace_id":string(30),"for_hire":{"type":"boolean","description":"With workspace_id, list the departments for hiring."},"service_id":string(256),"cursor":string(128),"include_archived":{"type":"boolean","description":"Only when asked to include archived workspaces."},
                "team":{"type":"string","enum":["engineering"],"description":"Use alone. Returns a ready development team to adapt."}}),
            json!([]),
        );
    }
    let service = object(
        json!({"id":string(256),"endpoint_ids":{"type":"array","items":string(256),"minItems":1,"uniqueItems":true,"description":"Exact unique operation names or IDs. Omission grants all operations."}}),
        json!(["id"]),
    );
    let mut job = string(MAX_JOB);
    job["description"] = json!(
        "Agent's role. Put any timeline or first tasks the owner supplied in the coordinator's job."
    );
    let instructions = json!({
        "type":"string","minLength":if name == "revise_workspace" {0} else {1},"maxLength":MAX_INSTRUCTIONS,
        "description":"Private guidance for new or personal specialists. Role refs in saved_instructions_offered are applied. Shorten saved_instructions_too_long."
    });
    let mut agent = object(
        json!({
            "ref":{"type":"string","minLength":1,"maxLength":40,"pattern":"^[A-Za-z0-9_-]+$","description":"Unique agent ref in this plan."},"kind":{"type":"string","enum":["nyxbot","specialist","new_specialist","connected","cma"]},
            "id":string(256),"name":string(32),"job":job,"instructions":instructions,"model":string(256),
            "program":{"type":"string","enum":["claude","codex"],"description":"Computer without key only. Use the coding tool the owner named."},
            "repository_access":{"type":"string","enum":["read","edit"],"description":"Computer without key only. State the repository access the job needs. Only the person can enable editing."},
            "access":access,"mode":{"type":"string","enum":["nyxmode","ask_every_time"]},
            "services":{"type":"array","items":service,"maxItems":32},"skill_ids":strings,"machine_ids":strings
        }),
        json!(["ref", "kind", "job"]),
    );
    agent["description"] = json!(
        "NyxBot omits id. Use inventory id for specialist or cma, name for new_specialist. Connected uses computer name or app key id. Connected and cma omit model, mode, skills, services and machines."
    );
    let department = object(
        json!({"name":string(100),"description":{"type":"string","maxLength":2000},"instructions":{"type":"string","maxLength":20000},"lead":{"type":"string","minLength":1,"maxLength":40,"description":"Agent ref other than the coordinator. Included automatically."},"agents":{"type":"array","items":string(40),"uniqueItems":true,"description":"Other agent refs only. Omit the lead and coordinator. Use [] for a lead alone."}}),
        json!(["name", "lead", "agents"]),
    );
    let mut coordinator = string(40);
    coordinator["description"] = json!(
        "Ref receiving goals and assigning work. Default to the owner's nyxbot for personal workspaces."
    );
    let mut goal = string(2000);
    goal["description"] = json!("Only the owner's stated goal, lightly tidied at most.");
    let plan = object(
        json!({
            "name":string(100),"key_prefix":{"type":"string","minLength":2,"maxLength":10,"pattern":"^[A-Z][A-Z0-9]{1,9}$","description":"2–10 uppercase letters or digits, starting with a letter."},"organization_id":{"type":["string","null"],"maxLength":36},"goal":goal,
            "coordinator":coordinator,"agents":{"type":"array","minItems":1,"maxItems":32,"items":agent},
            "departments":{"type":"array","maxItems":16,"items":department}
        }),
        json!(["name", "key_prefix", "coordinator", "agents", "departments"]),
    );
    let mut hire = object(
        json!({
            "workspace_id":string(30),
            "coordinator":{"type":"string","minLength":1,"maxLength":40,"description":"Agent ref without department_id. Owner reviews coordinator replacement and access to all work."},
            "agents":{"type":"array","minItems":1,"maxItems":32,"items":object(json!({
                "ref":plan["properties"]["agents"]["items"]["properties"]["ref"],
                "kind":{"type":"string","enum":["new_specialist","specialist","workspace_agent"],"description":"Supply name for new_specialist. For the coordinator only, use specialist with a personal inventory id or workspace_agent with only ref, kind, job and the exact id from nyxid__guild_list_agents."},
                "id":string(256),"name":string(32),"job":string(MAX_JOB),"instructions":instructions,
                "department_id":{"type":"string","minLength":1,"maxLength":30,"description":"Required except for the coordinator."}
            }),json!(["ref","kind","job"]))}
        }),
        json!(["workspace_id", "agents"]),
    );
    if name == "draft_workspace" {
        let fields = &mut hire["properties"]["agents"]["items"]["properties"];
        fields["access"] = access;
        fields["access"]["description"] = json!(
            "Who can assign work. Use owner for only me, department for people with an agent in the same department, workspace for everyone (default)."
        );
        fields["tools"] = json!({"type":"string","enum":["off","read","read_and_create"],
            "description":"Workspace tools for this hire. off means receive work only (default)."});
    }
    let plan = json!({"oneOf":[plan,hire]});
    let mut starts = starts_spec();
    starts["description"] = json!(
        "Workspace runs and questions per rolling 24h, or unlimited. Default 200. Omit to keep draft value."
    );
    if name == "draft_workspace" {
        object(json!({"plan":plan,"daily_starts":starts}), json!(["plan"]))
    } else {
        object(
            json!({"proposal_id":string(36),"version":{"type":"integer","minimum":1},"digest":string(64),"plan":plan,"daily_starts":starts}),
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
    #[serde(default)]
    pub confirm_team: bool,
    #[serde(default)]
    pub confirm_hire_access: bool,
    pub start_goal: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct JobRequest {
    pub version: i64,
    pub digest: String,
    #[serde(default)]
    pub draft_only: bool,
    pub key_prefix: Option<String>,
    pub removal_review: Option<String>,
}
