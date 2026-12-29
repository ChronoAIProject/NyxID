use super::*;
use guild_client::contract::{
    common::{Extensions, HIGHEST, name_problem},
    org::{CreateDepartment, Lifecycle, Routing, UpdateDepartment},
    runtime::{CreateRuntime, Delivery, PutConnection, RotateSecret, RuntimeVisibility, Scope},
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
fn reviewable(value: &Value) -> bool {
    let safe = |s: &str| schema::valid_department_text(s, usize::MAX);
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

impl Target {
    pub(super) fn operation(&self) -> &'static str {
        match self {
            Self::CreateRuntime {} => "createRuntime",
            Self::RotateRuntimeSecret { .. } => "rotateRuntimeSecret",
            Self::PutConnection { .. } => "putConnection",
            Self::CreateDepartment { .. } => "createDepartment",
            Self::UpdateDepartment { .. } => "updateDepartment",
        }
    }

    fn body_problem(&self, index: usize, body: &Value, field: &str) -> Error {
        let mut generator = schemars::generate::SchemaSettings::default()
            .with(|settings| settings.inline_subschemas = true)
            .into_generator();
        let mut spec: Value = match self {
            Self::CreateRuntime {} => generator.subschema_for::<CreateRuntime>(),
            Self::RotateRuntimeSecret { .. } => generator.subschema_for::<RotateSecret>(),
            Self::PutConnection { .. } => generator.subschema_for::<PutConnection>(),
            Self::CreateDepartment { .. } => generator.subschema_for::<CreateDepartment>(),
            Self::UpdateDepartment { .. } => generator.subschema_for::<UpdateDepartment>(),
        }
        .into();
        let props = &mut spec["properties"];
        if let Some(visibility) = props.get_mut("visibility")
            && let Some(choices) = visibility["anyOf"].as_array()
            && let Some(non_null) = choices.iter().find(|v| v["type"] != "null")
        {
            *visibility = non_null.clone();
        }
        for key in ["delivery", "leader"] {
            if let Some(item) = props.get_mut(key)
                && let Some(variants) = item["oneOf"].as_array()
            {
                *item = variants
                    .iter()
                    .find(|v| v["properties"]["type"]["const"] == body[key]["type"])
                    .cloned()
                    .unwrap_or_else(|| {
                        let kinds = variants
                            .iter()
                            .map(|v| &v["properties"]["type"]["const"])
                            .collect::<Vec<_>>();
                        json!({"type":"object","required":["type"],
                            "properties":{"type":{"type":"string","enum":kinds}}})
                    });
            }
        }
        let (field, reason) = if field == "body" || (field == "body.limits" && reviewable(body)) {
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
        let mut expected = schema::expectation(&spec, &field);
        if let Some(types) = expected["type"].as_array() {
            expected["type"] = types[0].clone();
        }
        if field == "scopes" {
            expected["items"] = schema::expectation(&spec, "scopes[]");
        }
        Error::RequestBody {
            path,
            reason,
            expected,
        }
    }

    fn validate(&self, body: &Value) -> std::result::Result<(), &'static str> {
        for (key, value) in body.as_object().ok_or("body")? {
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
                        || !schema::valid_department_text(external_id, 200))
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
                    return Err("body.leader");
                }
                if v.routing == Routing::Unknown {
                    return Err("body.routing");
                }
                json!(v)
            }
            Self::UpdateDepartment { revision, .. } => {
                if !(1..=HIGHEST).contains(&revision.0) {
                    return Err("revision");
                }
                let v: UpdateDepartment =
                    serde_json::from_value(body.clone()).map_err(|_| "body")?;
                if v.leader
                    .as_ref()
                    .is_some_and(|leader| leader.agent().is_none())
                {
                    return Err("body.leader");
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
        // Several nested contract readers ignore unknown fields or accept future enum values.
        if !body
            .as_object()
            .is_some_and(|fields| fields.iter().all(|(k, v)| checked.get(k) == Some(v)))
        {
            return Err("body");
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
        for (key, min, max) in [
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
            ("max_spend_micros_per_period", 0, HIGHEST),
            ("max_spend_micros_per_root", 0, HIGHEST),
        ] {
            if body["limits"][key]
                .as_u64()
                .is_some_and(|n| !(min..=max).contains(&n))
            {
                return Err("body.limits");
            }
        }
        if let Some(fields) = body["extensions"].as_object() {
            static KEY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                regex::Regex::new(
                    r"^[a-z0-9]([a-z0-9.-]{0,61}[a-z0-9])?/[a-z0-9][a-z0-9._-]{0,62}$",
                )
                .unwrap()
            });
            let update = matches!(self, Self::UpdateDepartment { .. });
            if fields.len() > Extensions::MOST * if update { 2 } else { 1 }
                || fields.keys().any(|k| !KEY.is_match(k))
                || (!update && body["extensions"].to_string().len() > 16 * 1024)
            {
                return Err("body.extensions");
            }
        }
        Ok(())
    }
}

pub(super) fn entries(requests: Vec<Value>) -> Result<Vec<Entry>> {
    if !(1..=10).contains(&requests.len()) {
        return Err(schema::issue("requests", "invalid_value"));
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
            if let Target::UpdateDepartment { department_id, .. } = &target
                && !departments.insert(department_id.clone())
            {
                return Err(invalid("department_id"));
            }
            target.validate(&body).map_err(|field| {
                if field.starts_with("body") {
                    target.body_problem(i, &body, field)
                } else {
                    invalid(field)
                }
            })?;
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
