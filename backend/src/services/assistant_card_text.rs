//! Card creation only. Labels and translation keys never participate in execution.
use super::assistant_team_service as team;
use crate::models::{
    self,
    assistant_acknowledgement::{CardLine, CardPresentation},
};
use futures::TryStreamExt;
use mongodb::{
    Database,
    bson::{Document, doc},
};
use serde_json::Value;
use std::collections::BTreeMap;

pub(crate) fn clean(value: &str) -> String {
    static INVISIBLE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]").expect("Unicode categories")
    });
    let text = INVISIBLE.replace_all(value, " ");
    let text = text.trim();
    if text.is_empty()
        || team::looks_secret(value)
        || team::looks_secret(text)
        || team::workspace_credential(text).is_some()
        || text.contains("://")
    {
        return "Unavailable".into();
    }
    text.chars().take(120).collect()
}

pub(crate) fn label(value: &str) -> String {
    let name = clean(value);
    if value == name
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        name
    } else {
        serde_json::json!(name).to_string()
    }
}

// A service is a standalone row. Keep ordinary catalog titles literal.
pub(crate) fn service_label(value: &str) -> String {
    let s = clean(value);
    if s == value
        && s.chars()
            .all(|c| c.is_alphanumeric() || " ()._-".contains(c))
    {
        s
    } else {
        label(value)
    }
}

pub(crate) fn operation(raw: &str) -> String {
    let raw = clean(raw);
    if !raw
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
    {
        return raw;
    }
    super::mcp_service::humanize_operation_name(&raw)
        .split_whitespace()
        .map(|s| match s {
            "repo" => "repository",
            "repos" => "repositories",
            "Repo" => "Repository",
            "Repos" => "Repositories",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn line(
    template: &'static str,
    name: impl Into<String>,
    detail: impl Into<String>,
) -> CardLine {
    CardLine {
        template: template.into(),
        name: name.into(),
        detail: detail.into(),
    }
}

pub(crate) fn render(row: &CardLine) -> String {
    // Never expand placeholders contained in a substitution.
    let mut out = String::new();
    for part in row.template.split_inclusive("}}") {
        if let Some(prefix) = part.strip_suffix("{{name}}") {
            out.push_str(prefix);
            out.push_str(&row.name);
        } else if let Some(prefix) = part.strip_suffix("{{detail}}") {
            out.push_str(prefix);
            out.push_str(&row.detail);
        } else {
            out.push_str(part);
        }
    }
    out
}

pub(crate) fn summary(text: &CardPresentation) -> String {
    text.lines.iter().map(render).collect::<Vec<_>>().join("\n")
}

pub(crate) fn add_id(text: &mut CardPresentation, id: &str) {
    if !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        && !team::looks_secret(id)
        && team::workspace_credential(id).is_none()
        && !text.identifiers.iter().any(|v| v == id)
    {
        text.identifiers.push(id.into());
    }
}

pub(crate) fn identifiers(tool: &str, args: &Value) -> CardPresentation {
    let mut text = CardPresentation::default();
    if tool.starts_with("nyxid__") || tool == "nyxid.service_execution" || tool.starts_with("nyx__")
    {
        for key in [
            "api_key_id",
            "agent_api_key_id",
            "binding_id",
            "user_api_key_id",
            "user_service_id",
            "connection_id",
            "service_id",
            "request_id",
            "bot_id",
            "bot",
            "host_machine",
            "trigger_id",
            "cma_agent_id",
            "channel_agent_id",
            "route_id",
            "resource_id",
            "platform_conversation_id",
            "id",
            "note_id",
            "pairing_id",
            "node_id",
            "machine",
            "login",
            "job_id",
            "skill_id",
            "workspace_id",
            "reviewer_id",
            "department_id",
            "agent_id",
            "group_id",
            "attachment_id",
            "skill",
            "agent",
            "subagent",
            "group",
            "node",
            "login_id",
        ] {
            if let Some(id) = args[key].as_str() {
                add_id(&mut text, id);
            }
        }
        for id in [
            args["operation"]["endpoint_id"].as_str(),
            args["change"]["agent_id"].as_str(),
            args["_reminder"][0].as_str(),
        ]
        .into_iter()
        .flatten()
        {
            add_id(&mut text, id);
        }
        for field in [
            "services",
            "machines",
            "logins",
            "allowed_service_ids",
            "allowed_node_ids",
        ] {
            for item in args[field].as_array().into_iter().flatten().take(100) {
                if let Some(id) = item
                    .as_str()
                    .or_else(|| item["id"].as_str())
                    .or_else(|| item["service_id"].as_str())
                {
                    add_id(&mut text, id);
                }
                for op in item["endpoint_ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(256)
                    .filter_map(Value::as_str)
                {
                    add_id(&mut text, op);
                }
            }
        }
        for pin in args["selection"]["skills"]
            .as_array()
            .into_iter()
            .flatten()
            .take(16)
        {
            if let Some(id) = pin["skill_id"].as_str() {
                add_id(&mut text, id);
            }
        }
        for key in ["saved_login_ids", "endpoint_ids"] {
            for id in args["selection"][key]
                .as_array()
                .into_iter()
                .flatten()
                .take(256)
                .filter_map(Value::as_str)
            {
                add_id(&mut text, id);
            }
        }
    }
    text
}

#[derive(Default)]
pub(crate) struct Names(BTreeMap<(String, String), (String, String)>);

impl Names {
    pub(crate) fn get(&self, kind: &str, selector: &str) -> Option<&str> {
        self.0
            .get(&(kind.to_owned(), selector.trim().to_owned()))
            .map(|(_, name)| name.as_str())
    }

    pub(crate) fn remember(&self, text: &mut CardPresentation) {
        for (id, _) in self.0.values() {
            add_id(text, id);
        }
    }

    /// A single aggregate, scoped to this person in every branch and join.
    pub(crate) async fn load(
        db: &Database,
        actor: &str,
        args: &Value,
    ) -> crate::errors::AppResult<Self> {
        let mut pipeline = vec![];
        let mut first = None;
        let mut branch = |kind: &str,
                          collection: &'static str,
                          name: &str,
                          alias: &str,
                          selectors: Vec<&str>| {
            let keys: Vec<_> = selectors
                .into_iter()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 256)
                .take(100)
                .collect();
            if keys.is_empty() {
                return;
            }
            let mut filter = doc! {"user_id":actor, "_id":{"$in": &keys}};
            if !alias.is_empty() {
                filter.remove("_id");
                filter.insert(
                    "$or",
                    vec![doc! {"_id":{"$in": &keys}}, doc! {(alias):{"$in": &keys}}],
                );
            }
            if kind == "service" {
                filter.insert("deleted_at", mongodb::bson::Bson::Null);
            }
            if kind == "agent" {
                filter.insert("destroyed_at", mongodb::bson::Bson::Null);
            }
            let mut stages = vec![
                doc! {"$match":filter},
                doc! {"$limit":(keys.len()*2) as i64},
            ];
            let mut display = format!("${name}");
            if kind == "service" {
                stages.push(doc!{"$lookup":{"from":models::user_endpoint::COLLECTION_NAME,
                    "localField":"endpoint_id","foreignField":"_id","pipeline":[{"$match":{"user_id":actor}},{"$project":{"label":1}}],"as":"endpoint"}});
                stages.push(doc! {"$set":{"display":{"$first":"$endpoint.label"}}});
                display = "$display".into();
            }
            stages.push(doc! {"$project":{"kind":{"$literal":kind},"name":display,
            "alias":if alias.is_empty() {"$_id".to_owned()}else{format!("${alias}")}}});
            if first.is_none() {
                first = Some(collection);
                pipeline = stages;
            } else {
                pipeline.push(doc! {"$unionWith":{"coll":collection,"pipeline":stages}});
            }
        };
        let values = |key: &str| {
            args[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
        };
        let fields = |keys: &[&str]| {
            keys.iter()
                .filter_map(|key| args[*key].as_str())
                .collect::<Vec<_>>()
        };
        let mut agents = fields(&["subagent", "agent", "agent_id"]);
        agents.extend(args["change"]["agent_id"].as_str());
        branch(
            "agent",
            models::assistant_agent::COLLECTION_NAME,
            "name",
            "name",
            agents,
        );
        branch(
            "group",
            models::assistant_group::COLLECTION_NAME,
            "name",
            "name",
            fields(&["group", "group_id"]),
        );
        branch(
            "channel",
            models::nyxbot_channel::COLLECTION_NAME,
            "bot_label",
            "",
            fields(&["channel_agent_id"]),
        );
        branch(
            "bot",
            models::channel_bot::COLLECTION_NAME,
            "label",
            "label",
            fields(&["bot", "bot_id"]),
        );
        branch(
            "schedule",
            models::trigger::COLLECTION_NAME,
            "label",
            "",
            fields(&["id"]),
        );
        branch(
            "machine",
            models::node::COLLECTION_NAME,
            "name",
            "name",
            [values("machines"), values("allowed_node_ids")].concat(),
        );
        branch(
            "login",
            models::saved_login::COLLECTION_NAME,
            "label",
            "label",
            values("logins")
                .into_iter()
                .chain(
                    args["selection"]["saved_login_ids"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str),
                )
                .collect(),
        );
        branch(
            "credential",
            models::user_api_key::COLLECTION_NAME,
            "label",
            "",
            fields(&["user_api_key_id"]),
        );
        let mut services = [values("services"), values("allowed_service_slugs")].concat();
        services.extend(fields(&["service", "service_id", "user_service_id"]));
        branch(
            "service",
            models::user_service::COLLECTION_NAME,
            "label",
            "slug",
            services,
        );
        let Some(first) = first else {
            return Ok(Self::default());
        };
        let rows: Vec<Document> = db
            .collection::<Document>(first)
            .aggregate(pipeline)
            .await?
            .try_collect()
            .await?;
        let mut names = Self::default();
        let mut counts = BTreeMap::new();
        for row in &rows {
            if let (Ok(kind), Ok(raw)) = (row.get_str("kind"), row.get_str("name")) {
                *counts
                    .entry((
                        kind,
                        if kind == "service" {
                            service_label(raw)
                        } else {
                            label(raw)
                        },
                    ))
                    .or_insert(0usize) += 1;
            }
        }
        for row in &rows {
            let (Ok(kind), Ok(id), Ok(raw)) =
                (row.get_str("kind"), row.get_str("_id"), row.get_str("name"))
            else {
                continue;
            };
            let mut name = if kind == "service" {
                service_label(raw)
            } else {
                label(raw)
            };
            if counts
                .get(&(kind, name.clone()))
                .copied()
                .unwrap_or_default()
                > 1
            {
                name.push_str(&format!(" ({})", label(id)));
            }
            // A name selector is never allowed to shadow a concrete record ID.
            if let Ok(alias) = row.get_str("alias")
                && alias != id
            {
                names
                    .0
                    .entry((kind.into(), alias.into()))
                    .or_insert_with(|| (id.into(), name.clone()));
            }
            names.0.insert((kind.into(), id.into()), (id.into(), name));
        }
        Ok(names)
    }
}

pub(crate) fn target_label(value: &str) -> String {
    if value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
    {
        clean(value)
    } else {
        label(value)
    }
}

/// The prepared route carries no query. Project only recognized target slots,
/// never arbitrary URLs, bodies, parameters or instructions into a notice.
pub(crate) fn service_action(
    service: &super::mcp_service::McpToolService,
    endpoint: &super::mcp_service::McpToolEndpoint,
    path: &str,
    catalog: Option<&str>,
) -> CardPresentation {
    let mut text = CardPresentation::default();
    add_id(&mut text, &service.service_id);
    add_id(&mut text, &endpoint.endpoint_id);
    let mut title = operation(&endpoint.name);
    if !endpoint
        .name
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
    {
        title = label(&title);
    }
    let target = if matches!(catalog, Some("api-github" | "api-github-pat")) {
        let mut segments = path
            .strip_prefix("/repos/")
            .into_iter()
            .flat_map(|p| p.split('/'));
        segments
            .next()
            .zip(segments.next())
            .filter(|(org, repo)| {
                [org, repo].iter().all(|part| {
                    !part.is_empty()
                        && part.len() <= 100
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                })
            })
            .map(|(org, repo)| format!("{org}/{repo}"))
    } else {
        endpoint
            .path
            .split('/')
            .zip(path.split('/'))
            .find(|(key, _)| matches!(*key, "{path}" | "{file_path}" | "{file}"))
            .map(|(_, file)| file.to_string())
    };
    text.lines.push(match target {
        Some(target) => line("{{name}} · {{detail}}", title, target_label(&target)),
        None => line("{{name}}", title, ""),
    });
    text.lines.push(line(
        "Service · {{name}}",
        service_label(&service.service_name),
        "",
    ));
    text
}
