use super::*;
use guild_client::contract::{
    common::{Assignee, Extensions, HIGHEST, Party, name_problem},
    org::{CreateDepartment, Lifecycle, Routing, UpdateDepartment, UpdateWorkspace},
    runtime::{
        CreateAgent, CreateRuntime, Delivery, PutConnection, RotateSecret, RuntimeVisibility, Scope,
    },
    trigger::{CreateTrigger, UpdateTrigger, WorkTemplate},
    work::ReviewPolicy,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Submission {
    pub requests: Vec<Value>,
    pub return_to: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum Target {
    UpdateWorkspace {
        workspace_id: WorkspaceId,
        revision: Revision,
    },
    CreateTrigger {
        workspace_id: WorkspaceId,
    },
    UpdateTrigger {
        workspace_id: WorkspaceId,
        trigger_id: TriggerId,
        revision: Revision,
    },
    CreateAgent {
        workspace_id: WorkspaceId,
    },
    CreateRuntime {},
    RotateRuntimeSecret {
        runtime_id: RuntimeId,
    },
    PutConnection {
        workspace_id: WorkspaceId,
        runtime_id: RuntimeRef,
    },
    CreateDepartment {
        workspace_id: WorkspaceId,
    },
    UpdateDepartment {
        workspace_id: WorkspaceId,
        department_id: DepartmentId,
        revision: Revision,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum RuntimeRef {
    Id(RuntimeId),
    External { external_id: String },
}

// Check the submitted JSON before typed readers or URL parsing can normalize it.
// Never include caller-defined keys (especially extension keys) in diagnostics.
pub(super) fn reviewable(value: &Value) -> bool {
    let safe = |s: &str| schema::visible_text(s, usize::MAX);
    match value {
        Value::String(s) => safe(s),
        // Values outside this range are integral even in the floating-point
        // representation used by JSON decimals and exponents.
        Value::Number(n) => n.as_f64().is_some_and(|v| v.abs() <= HIGHEST as f64),
        Value::Array(items) => items.iter().all(reviewable),
        Value::Object(fields) => fields.iter().all(|(k, v)| safe(k) && reviewable(v)),
        _ => true,
    }
}

// Creation omits absent options. Rotation preserves a null overlap,
// and updates use null to clear limits.
fn omit_nulls(spec: &mut Value) {
    if let Some([choice, null]) = spec["anyOf"].as_array().map(Vec::as_slice)
        && null["type"] == "null"
    {
        *spec = choice.clone();
    }
    if let Some([kind, null]) = spec["type"].as_array().map(Vec::as_slice)
        && null == "null"
    {
        spec["type"] = kind.clone();
    }
    if let Some(fields) = spec.get_mut("properties").and_then(Value::as_object_mut) {
        fields.values_mut().for_each(omit_nulls);
    }
    if let Some(items) = spec.get_mut("items") {
        omit_nulls(items);
    }
    if let Some(choices) = spec.get_mut("oneOf").and_then(Value::as_array_mut) {
        choices.iter_mut().for_each(omit_nulls);
    }
}

const LIMITS: &[(&str, u64, u64)] = &[
    ("max_depth", 0, 10),
    ("max_children", 0, 100),
    ("max_descendants", 0, 500),
    ("max_handoffs", 0, 100),
    ("max_messages", 0, 2000),
    ("max_asks", 0, 500),
    ("max_follow_ups", 0, 100),
    ("max_revisions", 0, 10),
    ("max_attempts", 1, 20),
    ("max_returns", 0, 100),
    ("max_unclaimed_seconds", 60, 604800),
    ("max_runs_per_period", 0, u32::MAX as u64),
    ("period_seconds", 60, 2678400),
    ("max_spend_micros_per_period", 0, HIGHEST),
    ("max_spend_micros_per_root", 0, HIGHEST),
];

pub(super) fn validate_schedule(source: &Value) -> std::result::Result<(), &'static str> {
    if source["type"] != "schedule" {
        return Err("body.source.type");
    }
    let zone = source["time_zone"]
        .as_str()
        .ok_or("body.source.time_zone")?;
    crate::services::trigger_schedule::compute::timezone(zone)
        .map_err(|_| "body.source.time_zone")?;
    schedule::next_start(source, Utc::now()).ok_or("body.source.cron")?;
    Ok(())
}

pub(super) fn template_department(template: &WorkTemplate) -> Option<&DepartmentId> {
    match &template.assignee {
        Some(Assignee::Department { id, .. }) => Some(id),
        _ => template.department_id.as_ref(),
    }
}

pub(super) fn review_target(template: &WorkTemplate) -> Option<Assignee> {
    match &template.review {
        ReviewPolicy::Reviewer {
            reviewer: Party::Agent(id),
        } => Some(Assignee::Agent(id.clone())),
        ReviewPolicy::Reviewer {
            reviewer: Party::Member(id),
        } => Some(Assignee::Member(id.clone())),
        _ => None,
    }
}

fn validate_template(template: &WorkTemplate) -> std::result::Result<(), &'static str> {
    if !schema::visible_name(&template.title, 200) {
        return Err("body.template.title");
    }
    if matches!(template.review, ReviewPolicy::Leader { .. })
        && template_department(template).is_none()
    {
        return Err("body.template.review.type");
    }
    if let Some(target) = review_target(template)
        && template.assignee.as_ref() == Some(&target)
    {
        return Err("body.template.review.reviewer.id");
    }
    if template
        .labels
        .iter()
        .any(|label| !schema::visible_name(label, 50))
    {
        return Err("body.template.labels");
    }
    if template
        .resources
        .iter()
        .any(|r| !schema::visible_name(&r.name, 200))
    {
        return Err("body.template.resources");
    }
    if template.expected_values.iter().any(|v| {
        matches!(
            v.kind,
            guild_client::contract::values::ValueType::Unknown(_)
        )
    }) {
        return Err("body.template.expected_values");
    }
    Ok(())
}

fn unchanged(input: &Value, typed: &Value) -> bool {
    match (input, typed) {
        (Value::Object(fields), Value::Object(out)) => fields
            .iter()
            .all(|(k, v)| out.get(k).is_some_and(|other| unchanged(v, other))),
        (Value::Array(items), Value::Array(out)) => {
            items.len() == out.len() && items.iter().zip(out).all(|(a, b)| unchanged(a, b))
        }
        _ => input == typed,
    }
}

impl Target {
    pub(super) fn operation(&self) -> &'static str {
        match self {
            Self::UpdateWorkspace { .. } => "updateWorkspace",
            Self::CreateTrigger { .. } => "createTrigger",
            Self::UpdateTrigger { .. } => "updateTrigger",
            Self::CreateAgent { .. } => "createAgent",
            Self::CreateRuntime {} => "createRuntime",
            Self::RotateRuntimeSecret { .. } => "rotateRuntimeSecret",
            Self::PutConnection { .. } => "putConnection",
            Self::CreateDepartment { .. } => "createDepartment",
            Self::UpdateDepartment { .. } => "updateDepartment",
        }
    }

    pub(super) fn revision(&self) -> Option<Revision> {
        match self {
            Self::UpdateDepartment { revision, .. }
            | Self::UpdateWorkspace { revision, .. }
            | Self::UpdateTrigger { revision, .. } => Some(*revision),
            _ => None,
        }
    }

    fn body_spec(&self) -> Value {
        let mut generator = schemars::generate::SchemaSettings::default()
            .with(|settings| settings.inline_subschemas = true)
            .into_generator();
        let mut spec: Value = match self {
            Self::UpdateWorkspace { .. } => generator.subschema_for::<UpdateWorkspace>(),
            Self::CreateTrigger { .. } => generator.subschema_for::<CreateTrigger>(),
            Self::UpdateTrigger { .. } => generator.subschema_for::<UpdateTrigger>(),
            Self::CreateAgent { .. } => generator.subschema_for::<CreateAgent>(),
            Self::CreateRuntime {} => generator.subschema_for::<CreateRuntime>(),
            Self::RotateRuntimeSecret { .. } => generator.subschema_for::<RotateSecret>(),
            Self::PutConnection { .. } => generator.subschema_for::<PutConnection>(),
            Self::CreateDepartment { .. } => generator.subschema_for::<CreateDepartment>(),
            Self::UpdateDepartment { .. } => generator.subschema_for::<UpdateDepartment>(),
        }
        .into();
        match self {
            Self::UpdateWorkspace { .. } => {
                let fields = spec["properties"].as_object_mut().unwrap();
                fields.retain(|k, _| {
                    matches!(
                        k.as_str(),
                        "coordinator" | "coordinator_reads_all" | "limits"
                    )
                });
                fields.get_mut("coordinator").unwrap()["type"] = json!(["string", "null"]);
                let limits = fields.get_mut("limits").unwrap();
                omit_nulls(limits);
                for &(key, min, max) in LIMITS {
                    limits["properties"][key] =
                        json!({"type":"integer","minimum":min,"maximum":max});
                }
            }
            Self::CreateTrigger { .. } | Self::UpdateTrigger { .. } => {
                omit_nulls(&mut spec);
                spec["properties"]["source"]["oneOf"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|s| s["properties"]["type"]["const"] == "schedule");
            }
            Self::CreateAgent { .. } | Self::CreateRuntime {} | Self::CreateDepartment { .. } => {
                omit_nulls(&mut spec)
            }
            _ => {}
        }
        spec
    }

    fn body_problem(&self, index: usize, body: &Value, field: &str) -> Error {
        let spec = self.body_spec();
        let (field, reason) = if field == "body"
            || (field == "body.limits" && reviewable(body) && body["limits"] != json!({}))
        {
            schema::shape_error(body, &spec)
        } else {
            (
                field.trim_start_matches("body.").to_owned(),
                "invalid_value",
            )
        };
        let mut path = format!("requests[{index}].body");
        if !field.is_empty() {
            path.push('.');
            path.push_str(&field);
        }
        let mut expected = schema::expectation(&spec, &field, body);
        if let Some(types) = expected["type"].as_array() {
            expected["type"] = types[0].clone();
        }
        if field == "scopes" {
            expected["items"] = schema::expectation(&spec, "scopes[]", body);
        }
        Error::RequestBody {
            path,
            reason,
            expected,
        }
    }

    fn validate(&self, body: &Value, owner: &str) -> std::result::Result<(), &'static str> {
        let fields = body.as_object().ok_or("body")?;
        for (key, value) in fields {
            if !reviewable(value) {
                return Err(match key.as_str() {
                    "name" => "body.name",
                    "description" => "body.description",
                    "instructions" => "body.instructions",
                    "external_id" => "body.external_id",
                    "principal" => "body.principal",
                    "spend_reporter" => "body.spend_reporter",
                    "delivery" => "body.delivery.url",
                    "extensions" => "body.extensions",
                    "limits" => "body.limits",
                    "key_id" => "body.key_id",
                    "source" => "body.source",
                    "template" => "body.template",
                    "agent" => "body.agent",
                    _ => "body",
                });
            }
        }
        // These appear inside the page's own sentences. A line break could
        // look like a line that NyxID wrote.
        let read = |v: &Value| {
            v.as_str()
                .is_some_and(|s| s.chars().count() <= 200 && name_problem(s).is_none())
        };
        if body.get("name").is_some_and(|n| {
            n.as_str()
                .is_none_or(|s| s.chars().count() > 100 || name_problem(s).is_some())
        }) {
            return Err("body.name");
        }
        if body.get("external_id").is_some_and(|id| !read(id)) {
            return Err("body.external_id");
        }
        let checked = match self {
            Self::UpdateWorkspace { .. } => {
                let v: UpdateWorkspace =
                    serde_json::from_value(body.clone()).map_err(|_| "body")?;
                let appoints = matches!(v.coordinator, Some(Some(_)));
                if appoints != v.coordinator_reads_all
                    || v.coordinator.is_none() && fields.contains_key("coordinator_reads_all")
                {
                    return Err("body.coordinator_reads_all");
                }
                if v.coordinator.is_none() && v.limits.is_none() {
                    return Err("body");
                }
                if body["limits"].as_object().is_some_and(|m| m.is_empty()) {
                    return Err("body.limits");
                }
                json!(v)
            }
            Self::CreateTrigger { .. } => {
                let v: CreateTrigger = serde_json::from_value(body.clone()).map_err(|_| "body")?;
                validate_schedule(&body["source"])?;
                validate_template(&v.template)?;
                json!(v)
            }
            Self::UpdateTrigger { .. } => {
                if fields.is_empty() {
                    return Err("body");
                }
                let v: UpdateTrigger = serde_json::from_value(body.clone()).map_err(|_| "body")?;
                if let Some(source) = body.get("source") {
                    validate_schedule(source)?;
                }
                if let Some(template) = &v.template {
                    validate_template(template)?;
                }
                json!(v)
            }
            Self::CreateAgent { .. } => {
                let v: CreateAgent = serde_json::from_value(body.clone()).map_err(|_| "body")?;
                if body["agent"]["owner"] != json!({"type":"person","id":owner}) {
                    return Err("body.agent.owner");
                }
                if !schema::visible_name(&v.key_id, 128) {
                    return Err("body.key_id");
                }
                if !schema::visible_name(&v.agent.name, 100) {
                    return Err("body.agent.name");
                }
                if v.agent.scopes.as_ref().is_some_and(|s| {
                    s.is_empty()
                        || s.contains(&Scope::Unknown)
                        || s.contains(&Scope::AgentsManage)
                        || !s.contains(&Scope::WorkPerform)
                }) {
                    return Err("body.agent.scopes");
                }
                if v.agent
                    .skills
                    .iter()
                    .any(|s| !schema::visible_name(&s.name, 100))
                {
                    return Err("body.agent.skills");
                }
                if v.agent
                    .resources
                    .iter()
                    .any(|s| !schema::visible_name(&s.name, 200))
                {
                    return Err("body.agent.resources");
                }
                json!(v)
            }
            Self::CreateRuntime {} => {
                let v: CreateRuntime = serde_json::from_value(body.clone()).map_err(|_| "body")?;
                if v.principal
                    .as_ref()
                    .is_some_and(|p| p.chars().count() > 128 || name_problem(p).is_some())
                {
                    return Err("body.principal");
                }
                if v.visibility == Some(RuntimeVisibility::Unknown) {
                    return Err("body.visibility");
                }
                match &v.delivery {
                    Delivery::Push { url, max_batch } => {
                        let parsed = reqwest::Url::parse(url).map_err(|_| "body.delivery.url")?;
                        // The parser drops line breaks that the page would show.
                        if url.len() > 2048
                            || name_problem(url).is_some()
                            || parsed.scheme() != "https"
                            || !parsed.username().is_empty()
                            || parsed.password().is_some()
                            || parsed.fragment().is_some()
                            || !matches!(parsed.port_or_known_default(), Some(443 | 8443))
                        {
                            return Err("body.delivery.url");
                        }
                        if max_batch.is_some_and(|b| !(1..=100).contains(&b)) {
                            return Err("body.delivery.max_batch");
                        }
                    }
                    Delivery::Stream => {}
                    Delivery::Unknown => return Err("body.delivery.type"),
                }
                json!(v)
            }
            Self::RotateRuntimeSecret { .. } => {
                let v: RotateSecret = serde_json::from_value(body.clone()).map_err(|_| "body")?;
                if v.overlap_seconds.is_some_and(|n| n > 604800) {
                    return Err("body.overlap_seconds");
                }
                json!(v)
            }
            Self::PutConnection { runtime_id, .. } => {
                if let RuntimeRef::External { external_id } = runtime_id
                    && (name_problem(external_id).is_some()
                        || !schema::visible_text(external_id, 200))
                {
                    return Err("runtime_id.external_id");
                }
                let v: PutConnection = serde_json::from_value(body.clone()).map_err(|_| "body")?;
                if !(1..=4).contains(&v.scopes.len()) || v.scopes.contains(&Scope::Unknown) {
                    return Err("body.scopes");
                }
                if body
                    .get("spend_reporter")
                    .is_some_and(|v| !v.is_null() && !read(v))
                {
                    return Err("body.spend_reporter");
                }
                json!(v)
            }
            Self::CreateDepartment { .. } => {
                let v: CreateDepartment =
                    serde_json::from_value(body.clone()).map_err(|_| "body")?;
                if v.leader.agent().is_none() {
                    return Err("body.leader.type");
                }
                if v.routing == Routing::Unknown {
                    return Err("body.routing");
                }
                json!(v)
            }
            Self::UpdateDepartment { .. } => {
                let v: UpdateDepartment =
                    serde_json::from_value(body.clone()).map_err(|_| "body")?;
                if v.leader
                    .as_ref()
                    .is_some_and(|leader| leader.agent().is_none())
                {
                    return Err("body.leader.type");
                }
                if v.routing == Some(Routing::Unknown) {
                    return Err("body.routing");
                }
                if v.state == Some(Lifecycle::Unknown) {
                    return Err("body.state");
                }
                json!(v)
            }
        };
        // Contract readers add defaults to nested objects and can ignore unknown fields.
        if matches!(
            self,
            Self::UpdateWorkspace { .. }
                | Self::CreateTrigger { .. }
                | Self::UpdateTrigger { .. }
                | Self::CreateAgent { .. }
        ) {
            if !unchanged(body, &checked)
                || !crate::services::assistant_team_tools::matches_spec(body, &self.body_spec())
            {
                return Err("body");
            }
        } else {
            for (key, value) in fields {
                if checked.get(key) != Some(value) {
                    return Err(match (self, key.as_str()) {
                        (Self::CreateDepartment { .. }, "extensions") => "body.extensions",
                        _ => "body",
                    });
                }
            }
        }
        for (field, max, path) in [
            ("description", 2000, "body.description"),
            ("instructions", 20000, "body.instructions"),
        ] {
            if body[field]
                .as_str()
                .is_some_and(|s| s.chars().count() > max)
            {
                return Err(path);
            }
        }
        if body["members"].as_array().is_some_and(|a| a.len() > 200) {
            return Err("body.members");
        }
        if body["max_concurrent_runs"]
            .as_u64()
            .is_some_and(|n| !(1..=1000).contains(&n))
        {
            return Err("body.max_concurrent_runs");
        }
        for &(key, min, max) in LIMITS {
            if body["limits"][key]
                .as_u64()
                .is_some_and(|n| !(min..=max).contains(&n))
            {
                return Err("body.limits");
            }
        }
        let extensions = if matches!(self, Self::CreateAgent { .. }) {
            &body["agent"]["extensions"]
        } else {
            &body["extensions"]
        };
        if let Some(fields) = extensions.as_object() {
            static KEY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                regex::Regex::new(
                    r"^[a-z0-9]([a-z0-9.-]{0,61}[a-z0-9])?/[a-z0-9][a-z0-9._-]{0,62}$",
                )
                .unwrap()
            });
            let update = matches!(self, Self::UpdateDepartment { .. });
            if fields.len() > Extensions::MOST * if update { 2 } else { 1 }
                || fields.keys().any(|k| !KEY.is_match(k))
                || (!update && extensions.to_string().len() > 16 * 1024)
            {
                return Err(if matches!(self, Self::CreateAgent { .. }) {
                    "body.agent.extensions"
                } else {
                    "body.extensions"
                });
            }
        }
        Ok(())
    }
}

pub(super) async fn entries(
    state: &AppState,
    owner: &str,
    requests: Vec<Value>,
) -> Result<Vec<Entry>> {
    if !(1..=10).contains(&requests.len()) {
        return Err(schema::issue("requests", "invalid_value"));
    }
    if let Some(index) = requests.iter().position(|entry| {
        matches!(
            entry["operation"].as_str(),
            Some("updateWorkspace" | "createTrigger" | "updateTrigger" | "createAgent")
        )
    }) && (security_readiness_service::require_serving(&state.db, EXPANDED_READY)
        .await
        .is_err()
        || !operations::contract::setup_requests(state).await)
    {
        return Err(schema::issue(
            format!("requests[{index}].operation"),
            "invalid_value",
        ));
    }
    if let Some(index) = requests.iter().position(|entry| {
        entry["operation"] == "updateWorkspace" && entry["body"].get("limits").is_some()
    }) && !operations::contract::setup_limits(state).await
    {
        return Err(schema::issue(
            format!("requests[{index}].body.limits"),
            "invalid_value",
        ));
    }
    let mut new = std::collections::HashMap::new();
    for (i, r) in requests.iter().enumerate() {
        if r["operation"] == "createRuntime"
            && let Some(id) = r["body"]["external_id"].as_str()
            && new
                .insert(id.to_owned(), (i, r["body"]["name"].clone()))
                .is_some()
        {
            return Err(schema::issue(
                format!("requests[{i}].body.external_id"),
                "invalid_value",
            ));
        }
    }
    let mut departments = std::collections::HashSet::new();
    let mut workspaces = std::collections::HashSet::new();
    let mut triggers = std::collections::HashSet::new();
    let mut agent_keys = std::collections::HashSet::new();
    requests
        .into_iter()
        .enumerate()
        .map(|(i, mut request)| {
            let invalid =
                |field: &str| schema::issue(format!("requests[{i}].{field}"), "invalid_value");
            let body = request
                .as_object_mut()
                .and_then(|r| r.remove("body"))
                .unwrap_or_default();
            let target: Target =
                serde_json::from_value(request).map_err(|_| invalid("operation"))?;
            match &target {
                Target::UpdateDepartment { department_id, .. }
                    if !departments.insert(department_id.clone()) =>
                {
                    return Err(invalid("department_id"));
                }
                Target::UpdateWorkspace { workspace_id, .. }
                    if !workspaces.insert(workspace_id.clone()) =>
                {
                    return Err(invalid("workspace_id"));
                }
                Target::UpdateTrigger { trigger_id, .. }
                    if !triggers.insert(trigger_id.clone()) =>
                {
                    return Err(invalid("trigger_id"));
                }
                _ => {}
            }
            if target
                .revision()
                .is_some_and(|r| !(1..=HIGHEST).contains(&r.0))
            {
                return Err(invalid("revision"));
            }
            target.validate(&body, owner).map_err(|field| {
                if field.starts_with("body") {
                    target.body_problem(i, &body, field)
                } else {
                    invalid(field)
                }
            })?;
            if let Target::CreateAgent { workspace_id } = &target
                && let Some(key) = body["key_id"].as_str()
                && !agent_keys.insert((workspace_id.clone(), key.to_owned()))
            {
                return Err(target.body_problem(i, &body, "body.key_id"));
            }
            let mut review = json!({});
            if let Target::PutConnection {
                runtime_id: RuntimeRef::External { external_id },
                ..
            } = &target
                && let Some((prior, name)) = new.get(external_id)
            {
                if *prior >= i {
                    return Err(invalid("runtime_id.external_id"));
                }
                review["runtime"] = json!({"source":"new","name":name});
            }
            Ok(Entry {
                target,
                body: body.to_string(),
                review,
                outcome: Outcome::NotSent,
            })
        })
        .collect()
}
