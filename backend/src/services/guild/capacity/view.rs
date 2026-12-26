//! Enrich only visible, already projected rows. No counters, identities or
//! restart estimates from another person's queue cross the response boundary.
use super::*;
use crate::AppState;
use futures::TryStreamExt;
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub(crate) enum Surface {
    Item,
    Items,
    Agents,
    Team,
    Activity,
    Questions,
}

impl Surface {
    pub(super) fn rows(self, page: &mut Value) -> &mut [Value] {
        if matches!(self, Self::Item) {
            return std::slice::from_mut(page);
        }
        let key = if matches!(self, Self::Team) {
            "agents"
        } else {
            "items"
        };
        page.get_mut(key)
            .and_then(Value::as_array_mut)
            .map_or(&mut [], Vec::as_mut_slice)
    }
    fn key(self) -> &'static str {
        match self {
            Self::Agents | Self::Team => "remote_id",
            Self::Questions => "ask",
            _ => "item",
        }
    }
    fn id(self, row: &Value) -> Option<&str> {
        match self {
            Self::Activity => row["item"]["id"].as_str(),
            Self::Item | Self::Items
                if !matches!(
                    row["status"].as_str(),
                    Some("queued" | "waiting" | "in_review" | "working")
                ) =>
            {
                None
            }
            Self::Questions if row["state"] != "open" => None,
            _ => row["id"].as_str(),
        }
    }
}

#[derive(Deserialize)]
struct Stored {
    reason: Reason,
    until: Option<DateTime>,
}

fn project(wait: Stored, budget: Budget, kind: OwnerKind, own: bool) -> Value {
    let mut result = json!({"work":match budget {Budget::Work=>"start",Budget::Questions=>"question"},
        "reason":match wait.reason {
            Reason::Busy=>"busy",
            _ if !own=>"owner_limit",
            other=>other.code(),
        }
    });
    if own && wait.reason != Reason::Busy {
        result["limit"] = json!(budget.limit(kind, wait.reason));
        if let Some(t) = wait.until {
            result["resumes_at"] = json!(t.to_chrono());
        }
    }
    result
}

pub(crate) async fn annotate(
    state: &AppState,
    workspace: &str,
    viewer: Option<&str>,
    surface: Surface,
    page: &mut Value,
) -> AppResult<()> {
    let Some(config) = &state.guild else {
        return Ok(());
    };
    let rows = surface.rows(page);
    let ids: Vec<_> = rows.iter().filter_map(|r| surface.id(r)).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let key = surface.key();
    let mut waits = HashMap::new();
    let mut administration = HashMap::new();
    for (budget, collection, phase) in [
        (Budget::Work, guild_run::COLLECTION_NAME, "offered"),
        (Budget::Questions, guild_answer::COLLECTION_NAME, "pending"),
    ] {
        if matches!((surface, budget), (Surface::Questions, Budget::Work)) {
            continue;
        }
        let filter = doc! {"runtime_id":&config.runtime_id,"workspace_id":workspace,"phase":phase,
        "revoked":{"$ne":true},"local_wait.reason":{"$type":"string"},key:{"$in":ids.clone()}};
        let mut cursor=state.db.collection::<Document>(collection).aggregate([
            doc!{"$match":filter},
            doc!{"$sort":{"sequence":-1}},
            doc!{"$group":{"_id":format!("${key}"),"agent":{"$first":"$remote_id"},"owner":{"$first":"$user_id"},"owner_kind":{"$first":"$owner_kind"},"wait":{"$first":"$local_wait"}}},
        ]).await?;
        while let Some(row) = cursor.try_next().await? {
            let (Ok(id), Ok(owner), Ok(wait)) = (
                row.get_str("_id"),
                row.get_str("owner"),
                row.get_document("wait"),
            ) else {
                continue;
            };
            let Ok(wait) = bson::from_document::<Stored>(wait.clone()) else {
                continue;
            };
            if wait.until.is_some_and(|until| until <= DateTime::now()) {
                continue;
            }
            let agent = row.get_str("agent").ok();
            let Some(visible) = rows.iter().find(|r| surface.id(r) == Some(id)) else {
                continue;
            };
            let assigned = match (surface, budget) {
                (Surface::Item | Surface::Items, Budget::Work) => {
                    if visible["status"] != "queued" || visible["assignee"]["type"] == "member" {
                        continue;
                    }
                    visible["assignee"]["id"]
                        .as_str()
                        .filter(|_| visible["assignee"]["type"] == "agent")
                        .or_else(|| visible["assigned_to"]["agent"].as_str())
                }
                (Surface::Questions, _) => visible["to"]["id"].as_str(),
                (Surface::Agents | Surface::Team, _) => {
                    if visible["runtime_id"]
                        .as_str()
                        .is_some_and(|id| id != config.runtime_id)
                    {
                        continue;
                    }
                    None
                }
                _ => None,
            };
            if assigned.is_some() && assigned != agent {
                continue;
            }
            let (kind, own) = if row.get_str("owner_kind").ok() == Some("organization") {
                let admin = match viewer {
                    Some(viewer) => match administration.entry(owner.to_owned()) {
                        std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                        std::collections::hash_map::Entry::Vacant(entry) => *entry.insert(
                            crate::services::org_service::is_admin(&state.db, viewer, owner)
                                .await?,
                        ),
                    },
                    None => false,
                };
                (OwnerKind::Organization, admin)
            } else {
                (OwnerKind::Person, viewer == Some(owner))
            };
            let detail = project(wait, budget, kind, own);
            let entry = waits.entry(id.to_owned()).or_insert_with(|| detail.clone());
            if entry["reason"] == "busy" {
                *entry = detail;
            }
        }
    }
    for row in rows {
        if let Some(id) = surface.id(row)
            && let Some(wait) = waits.get(id)
        {
            row["local_wait"] = wait.clone();
        }
    }
    Ok(())
}
