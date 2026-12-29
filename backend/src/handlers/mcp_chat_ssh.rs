//! Discovery for the certificate-mode adapter. Never require an online node
//! to find a connection, and never expose a host or a backing catalog slug.
use super::{
    AppState, McpAuthContext, SSH_META_TOOL_NAMES, is_guest_chat, is_scoped_api_key, mcp_service,
};
use crate::models::{downstream_service, user_service};
use futures::TryStreamExt;
use mongodb::bson::doc;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;

pub(super) fn available(auth: &McpAuthContext) -> bool {
    auth.chat.is_some() && !is_guest_chat(auth) && !is_scoped_api_key(auth)
}

#[derive(Deserialize)]
struct Connection {
    #[serde(rename = "_id")]
    id: String,
    slug: String,
    catalog_service_id: String,
}

#[derive(Deserialize)]
struct Catalog {
    #[serde(rename = "_id")]
    id: String,
    name: String,
    ssh_config: Principals,
}

#[derive(Deserialize)]
struct Principals {
    allowed_principals: Vec<String>,
}

async fn inventory(state: &AppState, owner: &str) -> mongodb::error::Result<Vec<Value>> {
    let connections: Vec<Connection> =
        crate::services::service_history::collection(&state.db, user_service::COLLECTION_NAME)
            .find(
                doc! {"user_id":owner,"is_active":true,"deleted_at":null,"service_type":"ssh",
                "ssh_auth_mode":"cert","catalog_service_id":{"$type":"string"}},
            )
            .projection(doc! {"slug":1,"catalog_service_id":1})
            .await?
            .try_collect()
            .await?;
    if connections.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<_> = connections
        .iter()
        .map(|c| c.catalog_service_id.as_str())
        .collect();
    let catalogs: HashMap<_, _> = state
        .db
        .collection::<Catalog>(downstream_service::COLLECTION_NAME)
        .find(
            doc! {"_id":{"$in":ids},"is_active":true,"service_type":"ssh",
            "ssh_config.certificate_auth_enabled":true},
        )
        .projection(doc! {"name":1,"ssh_config.allowed_principals":1})
        .await?
        .map_ok(|c| (c.id.clone(), c))
        .try_collect()
        .await?;
    Ok(connections
        .into_iter()
        .filter_map(|connection| {
            let catalog = catalogs.get(&connection.catalog_service_id)?;
            Some(json!({
                "service_id":connection.id, "slug":connection.slug, "name":catalog.name,
                "allowed_principals":catalog.ssh_config.allowed_principals
            }))
        })
        .collect())
}

/// Words that say what a computer is, not which one.
const COMMON_WORDS: &[&str] = &[
    "command", "commands", "computer", "exec", "execute", "host", "machine", "node", "remote",
    "run", "server", "service", "shell", "ssh", "terminal",
];

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.len() > 2 && !COMMON_WORDS.contains(word))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Match {
    /// The request shares a distinctive word with the name.
    Word,
    /// The request is part of the name, or contains all of it.
    Name,
}

fn name_match(name: &str, query: &str) -> Option<Match> {
    let name = name.to_lowercase();
    if name.contains(query) || (!name.is_empty() && query.contains(&name)) {
        return Some(Match::Name);
    }
    words(&name)
        .any(|word| words(query).any(|asked| asked == word))
        .then_some(Match::Word)
}

async fn matching(
    state: &AppState,
    auth: &McpAuthContext,
    query: &str,
) -> (Vec<Value>, Option<Match>) {
    let query = query.trim().to_lowercase();
    let Ok(rows) = inventory(state, &auth.user_id).await else {
        // A failed advisory lookup must not hide tools or other services.
        tracing::warn!("SSH discovery unavailable");
        return (Vec::new(), None);
    };
    let mut found: Vec<_> = rows
        .into_iter()
        .filter_map(|row| {
            let exact = row["service_id"]
                .as_str()
                .is_some_and(|id| id.eq_ignore_ascii_case(&query))
                .then_some(Match::Name);
            let named = ["name", "slug"]
                .iter()
                .filter_map(|key| name_match(row[*key].as_str()?, &query))
                .max();
            Some((exact.max(named)?, row))
        })
        .collect();
    found.sort_by_key(|(quality, _)| std::cmp::Reverse(*quality));
    let best = found.first().map(|(quality, _)| *quality);
    (found.into_iter().map(|(_, row)| row).collect(), best)
}

pub(super) async fn search(
    state: &AppState,
    auth: &McpAuthContext,
    query: &str,
    ranked: &mut Vec<mcp_service::McpToolDefinition>,
) -> Vec<Value> {
    let (mut rows, best) = matching(state, auth, query).await;
    let service_match = best == Some(Match::Name);
    // Keep both schemas together within NyxAgent's escaped result budget.
    let mut budget = 2048usize;
    rows.retain(|row| {
        let Some(left) = budget.checked_sub(json!(row.to_string()).to_string().len()) else {
            return false;
        };
        budget = left;
        true
    });
    let mut tools: Vec<_> = mcp_service::generate_tool_definitions(&[], None)
        .into_iter()
        .filter(|t| SSH_META_TOOL_NAMES.contains(&t.name.as_str()))
        .collect();
    for tool in &mut tools {
        tool.description
            .push_str(" For SSH services that run remote shell or terminal commands.");
    }
    let matcher = mcp_service::ToolSearch::new(query);
    if best.is_some()
        || tools
            .iter()
            .any(|t| matcher.matches_all(&t.name, &t.description))
    {
        // Preserve the leading full match for an ambiguous request such
        // as "execute command" on a chat with a machine assignment.
        let position = usize::from(
            !service_match
                && ranked
                    .first()
                    .is_some_and(|t| matcher.matches_all(&t.name, &t.description)),
        );
        ranked.splice(position..position, tools);
        ranked.truncate(mcp_service::MAX_SEARCH_RESULTS);
    }
    rows
}

pub(super) async fn annotate(state: &AppState, auth: &McpAuthContext, result: &mut Value) {
    let Some(rows) = result["items"].as_array_mut() else {
        return;
    };
    let (ssh, _) = matching(state, auth, "").await;
    for row in rows {
        if ssh.iter().any(|service| service["service_id"] == row["id"]) {
            row["run_commands_with"] = json!("nyx__ssh_exec");
        }
    }
}

pub(super) async fn list(
    state: &AppState,
    auth: &McpAuthContext,
    query: Option<&str>,
    result: &mut Value,
) {
    let Some(rows) = result["services"].as_array_mut() else {
        return;
    };
    let (ssh, _) = matching(state, auth, query.unwrap_or_default()).await;
    for mut row in ssh {
        row.as_object_mut()
            .expect("SSH discovery row")
            .remove("allowed_principals");
        row["category"] = json!("ssh");
        row["owner_kind"] = json!("personal");
        row["source"] = json!("user_service");
        row["run_commands_with"] = json!("nyx__ssh_exec");
        rows.push(row);
    }
    result["count"] = json!(rows.len());
}

/// A person asks for a computer, not for how it is connected. The machine list
/// also names the computers that run commands over SSH.
pub(super) async fn computers(state: &AppState, auth: &McpAuthContext, result: &mut Value) {
    let (mut ssh, _) = matching(state, auth, "").await;
    if ssh.is_empty() || !result["machines"].is_array() {
        return;
    }
    ssh.truncate(20);
    for row in &mut ssh {
        row["run_commands_with"] = json!("nyx__ssh_exec");
    }
    result["ssh_connections"] = json!(ssh);
    let over_ssh = "Computers in ssh_connections run commands with nyx__ssh_exec.";
    let machines = result["machines"].as_array().is_some_and(|m| !m.is_empty());
    result["instructions"] = match result["instructions"].as_str().filter(|_| machines) {
        Some(text) => json!(format!("{text} {over_ssh}")),
        None => json!(over_ssh),
    };
}
