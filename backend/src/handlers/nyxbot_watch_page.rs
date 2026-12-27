//! Read watch targets by kind. A possible match always goes back through
//! the individual resolver, including reconciliation and the live claim.
use super::{NyxbotWatch, canonical_platform};
use crate::{
    errors::AppResult,
    models::{
        assistant_acknowledgement, channel_bot, channel_connect_link, connect_link,
        machine_desktop, machine_setup, machine_update, node, trigger,
    },
};
use chrono::{Duration, Utc};
use futures::TryStreamExt;
use mongodb::{
    Database,
    bson::{self, Document, doc},
};
use std::collections::HashSet;

async fn rows(
    db: &Database,
    name: &str,
    filter: Document,
    fields: Document,
) -> AppResult<Vec<Document>> {
    Ok(db
        .collection(name)
        .find(filter)
        .projection(fields)
        .await?
        .try_collect()
        .await?)
}

fn same(row: &Document, field: &str, value: &str) -> bool {
    row.get_str(field) == Ok(value)
}

async fn legacy_bots(
    db: &Database,
    watches: &[NyxbotWatch],
    selected: &mut HashSet<String>,
) -> AppResult<()> {
    let old: Vec<_> = watches
        .iter()
        .filter(|w| w.kind == "channel_bot" && w.connect_link_id.is_none())
        .collect();
    if old.is_empty() {
        return Ok(());
    }
    let since =
        |watch: &NyxbotWatch| bson::DateTime::from_chrono(watch.created_at - Duration::seconds(5));
    let windows: Vec<_> = old
        .iter()
        .map(|w| doc! {"user_id":&w.user_id,"created_at":{"$gte":since(w)}})
        .collect();
    let bots: Vec<_> = db.collection::<Document>(channel_bot::COLLECTION_NAME).aggregate([
        doc!{"$match":{"is_active":true,"$or":windows}},
        doc!{"$group":{"_id":{"owner":"$user_id","platform":"$platform"},"latest":{"$max":"$created_at"}}}
    ]).await?.try_collect().await?;
    for watch in old {
        if bots.iter().any(|row| {
            row.get_document("_id").is_ok_and(|key| {
                same(key, "owner", &watch.user_id)
                    && key
                        .get_str("platform")
                        .is_ok_and(|p| Some(canonical_platform(p)) == watch.platform.as_deref())
            }) && row
                .get_datetime("latest")
                .is_ok_and(|time| *time >= since(watch))
        }) {
            selected.insert(watch.id.clone());
        }
    }
    Ok(())
}

pub(super) async fn candidates(
    db: &Database,
    watches: &[NyxbotWatch],
) -> AppResult<HashSet<String>> {
    let mut selected = HashSet::new();
    legacy_bots(db, watches, &mut selected).await?;
    for kind in [
        "connect_link",
        "channel_bot",
        "machine_update",
        "machine_setup",
        "machine_control",
        "trigger_created",
    ] {
        let targets: Vec<_> = watches
            .iter()
            .filter(|w| w.kind == kind)
            .filter_map(|w| {
                let id = if kind == "trigger_created" {
                    w.id.as_str()
                } else {
                    w.connect_link_id.as_deref()?
                };
                Some((w, id))
            })
            .collect();
        if targets.is_empty() {
            continue;
        }
        let ids: Vec<_> = targets.iter().map(|(_, id)| *id).collect();
        let by_id = doc! {"_id":{"$in":&ids}};
        match kind {
            "connect_link" => {
                let pending = rows(
                    db,
                    connect_link::COLLECTION_NAME,
                    doc! {"_id":{"$in":ids},"status":"pending"},
                    doc! {"user_id":1},
                )
                .await?;
                for (w, id) in targets {
                    // A missing connection settles its watch on the live path.
                    if !pending
                        .iter()
                        .any(|r| same(r, "_id", id) && same(r, "user_id", &w.user_id))
                    {
                        selected.insert(w.id.clone());
                    }
                }
            }
            "channel_bot" => {
                let links: Vec<_> = db
                    .collection::<channel_connect_link::ChannelConnectLink>(
                        channel_connect_link::COLLECTION_NAME,
                    )
                    .find(by_id)
                    .await?
                    .try_collect()
                    .await?;
                for (w, id) in targets {
                    if links.iter().any(|link| {
                        link.id == id && link.user_id == w.user_id && link.created_by_user_id == w.user_id
                            && Some(canonical_platform(&link.platform)) == w.platform.as_deref()
                            && (link.status != channel_connect_link::LinkStatus::Pending
                                || link.telegram_request_id.is_some() || link.bot_id.is_some()
                                || crate::services::channel_connect_link_service::effective_deadline(link) <= Utc::now())
                    }) {
                        selected.insert(w.id.clone());
                    }
                }
            }
            "machine_update" => {
                let current = rows(
                    db,
                    machine_update::COLLECTION_NAME,
                    doc! {"attempt_id":{"$in":ids}},
                    doc! {"attempt_id":1,"requested_by":1},
                )
                .await?;
                let history = rows(
                    db,
                    machine_update::ATTEMPTS_COLLECTION_NAME,
                    by_id,
                    doc! {"state.requested_by":1},
                )
                .await?;
                for (w, id) in targets {
                    if current
                        .iter()
                        .any(|r| same(r, "attempt_id", id) && same(r, "requested_by", &w.user_id))
                        || history.iter().any(|r| {
                            same(r, "_id", id)
                                && r.get_document("state")
                                    .is_ok_and(|s| same(s, "requested_by", &w.user_id))
                        })
                    {
                        selected.insert(w.id.clone());
                    }
                }
            }
            "machine_setup" => {
                let setups = rows(
                    db,
                    machine_setup::COLLECTION_NAME,
                    by_id,
                    doc! {"user_id":1,"status":1,"expires_at":1},
                )
                .await?;
                if setups.is_empty() {
                    continue;
                }
                let nodes = rows(
                    db,
                    node::COLLECTION_NAME,
                    doc! {"_id":{"$in":&ids},"is_active":true},
                    doc! {"_id":1},
                )
                .await?;
                let conversations: Vec<_> = targets
                    .iter()
                    .map(|(watch, _)| &watch.conversation_id)
                    .collect();
                let denied = rows(
                    db,
                    assistant_acknowledgement::COLLECTION_NAME,
                    doc! {
                        "conversation_id":{"$in":conversations}, "status":"denied",
                        "service_id":{"$in":ids}, "tool_name":"nyxid__machine_pair"
                    },
                    doc! {"service_id":1,"user_id":1,"conversation_id":1},
                )
                .await?;
                for (w, id) in targets {
                    if setups.iter().any(|r| {
                        same(r, "_id", id)
                            && (!same(r, "user_id", "") && !same(r, "user_id", &w.user_id)
                                || same(r, "status", "declined")
                                || same(r, "status", "failed")
                                || !r
                                    .get_datetime("expires_at")
                                    .is_ok_and(|expires| *expires > bson::DateTime::now())
                                || nodes.iter().any(|n| same(n, "_id", id))
                                || denied.iter().any(|d| {
                                    same(d, "service_id", id)
                                        && same(d, "user_id", &w.user_id)
                                        && same(d, "conversation_id", &w.conversation_id)
                                }))
                    }) {
                        selected.insert(w.id.clone());
                    }
                }
            }
            "machine_control" => {
                let desktops=rows(db,machine_desktop::COLLECTION_NAME,
                    doc!{"_id":{"$in":ids},"status":"agent","$or":[{"task_note_until":null},{"task_note_until":{"$lte":bson::DateTime::now()}}]},
                    doc!{"user_id":1,"conversation_id":1}).await?;
                for (w, id) in targets {
                    if desktops.iter().any(|r| {
                        same(r, "_id", id)
                            && same(r, "user_id", &w.user_id)
                            && same(r, "conversation_id", &w.conversation_id)
                    }) {
                        selected.insert(w.id.clone());
                    }
                }
            }
            "trigger_created" => {
                let owners: Vec<_> = targets.iter().map(|(watch, _)| &watch.user_id).collect();
                let triggers = rows(
                    db,
                    trigger::COLLECTION_NAME,
                    doc! {"user_id":{"$in":owners},"setup_watch_id":{"$in":ids}},
                    doc! {"setup_watch_id":1,"user_id":1},
                )
                .await?;
                for (w, id) in targets {
                    if triggers
                        .iter()
                        .any(|r| same(r, "setup_watch_id", id) && same(r, "user_id", &w.user_id))
                    {
                        selected.insert(w.id.clone());
                    }
                }
            }
            _ => unreachable!(),
        }
    }
    Ok(selected)
}
