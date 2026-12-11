//! Durable update policy, admission, reconnect fencing and thread watches.
use crate::{
    errors::{AppError, AppResult},
    models::{
        machine_update::{
            ATTEMPTS_COLLECTION_NAME, COLLECTION_NAME, MachineUpdate, MachineUpdateAttempt,
        },
        node::{COLLECTION_NAME as NODES, Node},
    },
};
use chrono::{Duration, Utc};
use mongodb::{
    Database,
    bson::{self, doc},
    options::ReturnDocument,
};
use nyxid_machine::update::{Installation, Phase, Progress};

pub const TARGET: &str = env!("CARGO_PKG_VERSION");

pub fn current(node: &Node) -> &str {
    node.metadata
        .as_ref()
        .and_then(|m| m.agent_version.as_deref())
        .unwrap_or("unknown")
}

pub fn update_available(node: &Node) -> bool {
    match (
        nyxid_machine::update::version(current(node)),
        nyxid_machine::update::version(TARGET),
    ) {
        (Ok(current), Ok(target)) => current < target,
        _ => false,
    }
}

pub fn installation(node: &Node) -> Installation {
    node.machine
        .as_ref()
        .and_then(|m| m.installation)
        .unwrap_or_else(|| {
            if node
                .machine
                .as_ref()
                .is_some_and(|m| m.os == "linux" && m.roots == ["/workspace"] && m.browser_isolated)
            {
                Installation::Container
            } else {
                Installation::Native
            }
        })
}

pub fn companion_status(node: &Node) -> Option<nyxid_machine::update::CompanionStatus> {
    use nyxid_machine::update::CompanionStatus;
    if installation(node) != Installation::Container {
        return None;
    }
    let machine = node.machine.as_ref()?;
    machine
        .updater
        .clone()
        .filter(CompanionStatus::valid)
        .or_else(|| {
            // Before 0.41.4 the node cannot read companion metadata. An absent field
            // on those nodes means unknown, not evidence of an old companion.
            (machine.updater_ready
                && nyxid_machine::update::version(current(node))
                    .is_ok_and(|v| v >= nyxid_machine::update::version("0.41.4").expect("release")))
            .then(CompanionStatus::legacy)
        })
}

pub fn legacy_companion(node: &Node) -> bool {
    companion_status(node).is_some_and(|status| status.phase == "legacy")
}

pub async fn owner_node(db: &Database, actor: &str, id: &str) -> AppResult<Node> {
    super::node_service::guard_retired_hosted_node_mutation(db, id, "update").await?;
    let node = super::node_service::get_node_by_id(db, id)
        .await?
        .filter(|n| n.is_active && n.machine.as_ref().is_some_and(|m| m.enabled()))
        .ok_or_else(|| AppError::NodeNotFound("Machine not found".into()))?;
    if !super::org_service::resolve_owner_access(db, actor, &node.user_id)
        .await?
        .can_write()
    {
        return Err(AppError::MachineNotAllowed);
    }
    Ok(node)
}

pub async fn get(db: &Database, node: &Node) -> AppResult<MachineUpdate> {
    Ok(db
        .collection::<MachineUpdate>(COLLECTION_NAME)
        .find_one(doc! {"_id":&node.id,"user_id":&node.user_id})
        .await?
        .unwrap_or_else(|| MachineUpdate::new(&node.id, &node.user_id)))
}

async fn fence_node_and_owner_in_session(
    db: &Database,
    session: &mut mongodb::ClientSession,
    actor: &str,
    node_id: &str,
    owner_user_id: &str,
) -> AppResult<()> {
    let fenced = db
        .collection::<bson::Document>(NODES)
        .update_one(
            doc! {
                "_id": node_id,
                "user_id": owner_user_id,
                "is_active": true,
            },
            doc! {"$inc": {"machine_authority_fence": 1_i64}},
        )
        .session(&mut *session)
        .await?;
    if fenced.matched_count != 1 {
        return Err(AppError::NodeNotFound("Machine not found".into()));
    }
    if !super::org_membership_authority::fence_owner_write_in_session(
        db,
        session,
        actor,
        owner_user_id,
    )
    .await?
    {
        return Err(AppError::MachineNotAllowed);
    }
    Ok(())
}

/// Load the current owner's `MachineUpdate` row inside the caller's session.
/// If a row from a previous owner exists (after node ownership transfer),
/// archive and remove it so ownership transfer never inherits an earlier
/// owner's automatic-update consent or attempt state.
async fn load_or_clear_owner_row_in_session(
    db: &Database,
    session: &mut mongodb::ClientSession,
    node_id: &str,
    owner_user_id: &str,
) -> AppResult<Option<MachineUpdate>> {
    let Some(existing) = db
        .collection::<MachineUpdate>(COLLECTION_NAME)
        .find_one(doc! {"_id": node_id})
        .session(&mut *session)
        .await?
    else {
        return Ok(None);
    };
    if existing.user_id != owner_user_id {
        let mut previous = existing;
        previous.phase = "failed".into();
        previous.code = Some("machine_ownership_changed".into());
        archive_in_session(db, session, &previous).await?;
        db.collection::<MachineUpdate>(COLLECTION_NAME)
            .delete_one(doc! {"_id": node_id, "user_id": &previous.user_id})
            .session(&mut *session)
            .await?;
        return Ok(None);
    }
    Ok(Some(existing))
}

#[cfg(test)]
pub async fn policy(db: &Database, node: &Node, automatic: bool) -> AppResult<()> {
    policy_for_actor(
        db,
        &super::audit_service::AuditActor {
            user_id: node.user_id.clone(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        },
        node,
        automatic,
    )
    .await
}

pub async fn policy_for_actor(
    db: &Database,
    actor: &super::audit_service::AuditActor,
    node: &Node,
    automatic: bool,
) -> AppResult<()> {
    use super::{
        api_key_mutation_service as transactions,
        audit_service::required::{self, TextField},
    };
    super::node_service::guard_retired_hosted_node_mutation(db, &node.id, "update").await?;
    let intent = required::intent_preserving_actor(
        actor,
        "machine_update_policy_changed",
        Some(serde_json::json!({
            "node_id": required::text(TextField::Identifier, &node.id),
            "automatic": automatic,
        })),
    )?;
    let mut initial = bson::to_document(&MachineUpdate::new(&node.id, &node.user_id))
        .map_err(|_| AppError::Internal("Could not encode machine update policy".into()))?;
    for field in ["automatic", "updated_at"] {
        initial.remove(field);
    }
    let db = db.clone();
    let actor_id = actor.user_id.clone();
    let node_id = node.id.clone();
    let owner_user_id = node.user_id.clone();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .write_concern(mongodb::options::WriteConcern::majority())
        .and_run2(async move |session| {
            let result: AppResult<()> = async {
                fence_node_and_owner_in_session(&db, session, &actor_id, &node_id, &owner_user_id)
                    .await?;
                let existing =
                    load_or_clear_owner_row_in_session(&db, session, &node_id, &owner_user_id)
                        .await?;
                let previous_automatic = existing.as_ref().is_some_and(|row| row.automatic);
                db.collection::<MachineUpdate>(COLLECTION_NAME)
                    .update_one(
                        doc! {"_id": &node_id, "user_id": &owner_user_id},
                        doc! {
                            "$setOnInsert": initial.clone(),
                            "$set": {
                                "automatic": automatic,
                                "updated_at": bson::DateTime::now(),
                            },
                        },
                    )
                    .upsert(true)
                    .session(&mut *session)
                    .await?;
                if previous_automatic != automatic {
                    super::security_effect_service::enqueue_in_session(
                        &db,
                        session,
                        std::slice::from_ref(&intent),
                    )
                    .await?;
                }
                Ok(())
            }
            .await;
            transactions::transaction_result(result)
        })
        .await
        .map_err(transactions::map_transaction_error)
}

pub async fn idle(db: &Database, node: &str) -> AppResult<bool> {
    use crate::models::{assistant_conversation, machine_job};
    if db
        .collection::<bson::Document>(machine_job::COLLECTION_NAME)
        .find_one(doc! {"node_id":node,"state":"running"})
        .await?
        .is_some()
    {
        return Ok(false);
    }
    if db
        .collection::<bson::Document>(assistant_conversation::COLLECTION_NAME)
        .find_one(doc! {"active_turn.machine_node_ids":node})
        .await?
        .is_some()
    {
        return Ok(false);
    }
    for display in [
        nyxid_machine::desktop::Display::Secure,
        nyxid_machine::desktop::Display::Dev,
    ] {
        if super::machine_desktop_service::get(db, &display.key(node))
            .await?
            .is_some_and(|d| {
                !((d.status == "closed"
                    || d.status == "agent" && d.updated_at < Utc::now() - Duration::seconds(40))
                    && d.controller.is_none())
            })
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub async fn begin(
    db: &Database,
    node: &Node,
    actor: &str,
    conversation: Option<&str>,
    automatic: bool,
    manual: bool,
    provenance: &super::nyxbot_watch_service::ReportProvenance,
) -> AppResult<MachineUpdate> {
    super::node_service::guard_retired_hosted_node_mutation(db, &node.id, "update").await?;
    if automatic && !idle(db, &node.id).await? {
        return Err(AppError::Conflict("Machine is busy".into()));
    }
    use super::api_key_mutation_service as transactions;
    let now = Utc::now();
    let attempt = uuid::Uuid::new_v4().to_string();
    let deadline = now + Duration::minutes(if manual { 30 } else { 20 });
    let phase = if manual { "manual_step" } else { "queued" };
    let previous_version = current(node).to_owned();
    let replace_companion = manual && legacy_companion(node);
    let filter = doc! {
        "_id": &node.id,
        "user_id": &node.user_id,
        "phase": {"$nin": ["manual_step", "queued", "verifying", "downloading", "restarting"]},
    };
    let update = doc! {"$set": {
        "attempt_id": &attempt,
        "requested_by": actor,
        "previous_version": &previous_version,
        "target_version": TARGET,
        "phase": phase,
        "replace_companion": replace_companion,
        "code": null,
        "notify_pending": true,
        "requested_at": bson::DateTime::from_chrono(now),
        "deadline": bson::DateTime::from_chrono(deadline),
        "updated_at": bson::DateTime::from_chrono(now),
    }};
    let fresh_row = MachineUpdate {
        node_id: node.id.clone(),
        user_id: node.user_id.clone(),
        automatic: false,
        attempt_id: Some(attempt.clone()),
        requested_by: Some(actor.to_owned()),
        previous_version: Some(previous_version),
        target_version: Some(TARGET.into()),
        phase: phase.into(),
        replace_companion,
        code: None,
        notify_pending: true,
        requested_at: Some(now),
        deadline: Some(deadline),
        updated_at: now,
    };
    let watch = conversation.map(|conversation| {
        let mut watch = doc! {
            "_id": uuid::Uuid::new_v4().to_string(),
            "user_id": actor,
            "kind": "machine_update",
            "conversation_id": conversation,
            "connect_link_id": &attempt,
            "status": "pending",
            "created_at": bson::DateTime::from_chrono(now),
            "expires_at": bson::DateTime::from_chrono(deadline + Duration::hours(1)),
        };
        watch.extend(provenance.fields());
        watch
    });
    let intent = super::audit_service::required::intent_preserving_actor(
        &super::audit_service::AuditActor {
            user_id: actor.to_owned(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        },
        "machine_update_requested",
        Some(serde_json::json!({
            "node_id": super::audit_service::required::text(
                super::audit_service::required::TextField::Identifier,
                &node.id,
            ),
            "target_version": super::audit_service::required::text(
                super::audit_service::required::TextField::Identifier,
                TARGET,
            ),
            "automatic": automatic,
            "manual_step": manual,
        })),
    )?;
    let mut session = db.client().start_session().await?;
    let database = db.clone();
    let node_id = node.id.clone();
    let owner_user_id = node.user_id.clone();
    let actor = actor.to_owned();
    let row = session
        .start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .write_concern(mongodb::options::WriteConcern::majority())
        .and_run2(async move |session| {
            let result: AppResult<MachineUpdate> = async {
                fence_node_and_owner_in_session(
                    &database,
                    session,
                    &actor,
                    &node_id,
                    &owner_user_id,
                )
                .await?;
                let existing = load_or_clear_owner_row_in_session(
                    &database,
                    session,
                    &node_id,
                    &owner_user_id,
                )
                .await?;
                let row = if let Some(existing) = existing {
                    if existing.pending() {
                        return Err(AppError::Conflict(
                            "A machine update is already in progress".into(),
                        ));
                    }
                    // Archive in the same transaction as replacement, so a delayed
                    // change-stream watcher always finds the terminal outcome.
                    archive_in_session(&database, session, &existing).await?;
                    database
                        .collection::<MachineUpdate>(COLLECTION_NAME)
                        .find_one_and_update(filter.clone(), update.clone())
                        .return_document(ReturnDocument::After)
                        .session(&mut *session)
                        .await?
                        .ok_or_else(|| {
                            AppError::Conflict("A machine update was already admitted".into())
                        })?
                } else {
                    database
                        .collection::<MachineUpdate>(COLLECTION_NAME)
                        .insert_one(&fresh_row)
                        .session(&mut *session)
                        .await?;
                    fresh_row.clone()
                };
                if let Some(watch) = &watch {
                    if !super::assistant_invocation_service::fence_in_session(
                        &database,
                        session,
                        &actor,
                        watch.get_str("invocation_id").ok(),
                    )
                    .await?
                    {
                        return Err(AppError::AssistantTurnRequired);
                    }
                    database
                        .collection::<bson::Document>(
                            crate::models::nyxbot_channel::WATCHES_COLLECTION_NAME,
                        )
                        .insert_one(watch)
                        .session(&mut *session)
                        .await?;
                }
                super::security_effect_service::enqueue_in_session(
                    &database,
                    session,
                    std::slice::from_ref(&intent),
                )
                .await?;
                Ok(row)
            }
            .await;
            transactions::transaction_result(result)
        })
        .await
        .map_err(transactions::map_transaction_error)?;
    Ok(row)
}

pub async fn finish(
    db: &Database,
    row: &MachineUpdate,
    phase: &str,
    code: Option<&str>,
) -> AppResult<()> {
    db.collection::<MachineUpdate>(COLLECTION_NAME).update_one(
        doc!{"_id":&row.node_id,"attempt_id":&row.attempt_id,"phase":{"$in":["manual_step","queued","verifying","downloading","restarting"]}},
        doc!{"$set":{"phase":phase,"code":code,"notify_pending":true,"updated_at":bson::DateTime::now()}}
    ).await?;
    Ok(())
}

pub async fn observe(db: &Database, node: &Node, report: Option<&Progress>) -> AppResult<()> {
    let row = get(db, node).await?;
    if !row.pending() {
        return Ok(());
    }
    #[cfg(test)]
    if let Ok((arrived, resume)) = tests::OBSERVE_GATE.try_with(Clone::clone) {
        arrived.wait().await;
        resume.notified().await;
    }
    if row.replace_companion {
        // Companion replacement never restarts the machine. A fresh capabilities
        // report with real updater metadata is the completion signal, not an old
        // Connected progress file or an unrelated node reconnect.
        if node.status == crate::models::node::NodeStatus::Online
            && node.machine.as_ref().is_some_and(|m| m.updater_ready)
            && companion_status(node).is_some_and(|s| s.phase != "legacy")
        {
            return finish(db, &row, "connected", None).await;
        }
        if row.deadline.is_some_and(|deadline| deadline <= Utc::now()) {
            return finish(
                db,
                &row,
                "failed",
                Some("update_companion:companion_replacement_timeout"),
            )
            .await;
        }
        return Ok(());
    }
    if let Some(report) =
        report.filter(|p| Some(p.target.as_str()) == row.target_version.as_deref())
    {
        // A stale status file from an older attempt cannot settle a new one.
        let fresh = row.requested_at.is_some_and(|at| {
            report.started_at_ms.saturating_add(1000) >= at.timestamp_millis() as u64
        });
        if fresh {
            match report.phase {
                Phase::Failed | Phase::RolledBack => {
                    return finish(
                        db,
                        &row,
                        if report.phase == Phase::RolledBack {
                            "rolled_back"
                        } else {
                            "failed"
                        },
                        Some(
                            report
                                .code
                                .as_deref()
                                .filter(|code| {
                                    nyxid_machine::update::failure_guidance(code).is_some()
                                })
                                .unwrap_or("update_failed_or_rolled_back"),
                        ),
                    )
                    .await;
                }
                Phase::Queued | Phase::Verifying | Phase::Downloading | Phase::Restarting => {
                    let phase = match report.phase {
                        Phase::Queued => "queued",
                        Phase::Verifying => "verifying",
                        Phase::Downloading => "downloading",
                        _ => "restarting",
                    };
                    // Only advance within this attempt. Equal/earlier observations
                    // and every terminal phase leave both progress and timestamps intact.
                    let predecessors: &[&str] = match report.phase {
                        Phase::Queued => &["manual_step"],
                        Phase::Verifying => &["manual_step", "queued"],
                        Phase::Downloading => &["manual_step", "queued", "verifying"],
                        _ => &["manual_step", "queued", "verifying", "downloading"],
                    };
                    db.collection::<MachineUpdate>(COLLECTION_NAME)
                        .update_one(
                            doc! {"_id":&node.id,"attempt_id":&row.attempt_id,"phase":{"$in":predecessors}},
                            doc! {"$set":{"phase":phase,"updated_at":bson::DateTime::now()}},
                        )
                        .await?;
                }
                Phase::Connected => {
                    // A signed status response can acknowledge an updater-only
                    // retry while the already-current node stays connected.
                    if node.status == crate::models::node::NodeStatus::Online
                        && current(node) == report.target
                    {
                        return finish(db, &row, "connected", None).await;
                    }
                }
            }
        }
    }
    let reconnected = node
        .connected_at
        .zip(row.requested_at)
        .is_some_and(|(connected, requested)| connected > requested);
    if reconnected
        && node.status == crate::models::node::NodeStatus::Online
        && current(node) == row.target_version.as_deref().unwrap_or("")
    {
        return finish(db, &row, "connected", None).await;
    }
    if row.deadline.is_some_and(|deadline| deadline <= Utc::now()) {
        return finish(
            db,
            &row,
            "failed",
            Some(if reconnected {
                "reconnected_old_version"
            } else {
                "update_reconnect_timeout"
            }),
        )
        .await;
    }
    Ok(())
}

async fn archive_in_session(
    db: &Database,
    session: &mut mongodb::ClientSession,
    row: &MachineUpdate,
) -> AppResult<()> {
    if let Some(id) = &row.attempt_id {
        db.collection::<MachineUpdateAttempt>(ATTEMPTS_COLLECTION_NAME)
            .replace_one(
                doc! {"_id": id},
                MachineUpdateAttempt {
                    id: id.clone(),
                    user_id: row.user_id.clone(),
                    state: row.clone(),
                },
            )
            .upsert(true)
            .session(session)
            .await?;
    }
    Ok(())
}

pub async fn watched(db: &Database, attempt: &str) -> AppResult<Option<MachineUpdate>> {
    if let Some(row) = db
        .collection::<MachineUpdate>(COLLECTION_NAME)
        .find_one(doc! {"attempt_id": attempt})
        .await?
    {
        return Ok(Some(row));
    }
    Ok(db
        .collection::<MachineUpdateAttempt>(ATTEMPTS_COLLECTION_NAME)
        .find_one(doc! {"_id": attempt})
        .await?
        .map(|snapshot| snapshot.state))
}

pub async fn node_for_record(db: &Database, row: &MachineUpdate) -> AppResult<Option<Node>> {
    Ok(db
        .collection::<Node>(NODES)
        .find_one(doc! {"_id":&row.node_id,"user_id":&row.user_id,"is_active":true})
        .await?)
}

pub async fn seed_policy(db: &Database, node_id: &str) -> AppResult<()> {
    let Some(setup) = db
        .collection::<crate::models::machine_setup::MachineSetup>(
            crate::models::machine_setup::COLLECTION_NAME,
        )
        .find_one(doc! {"_id":node_id})
        .await?
    else {
        return Ok(());
    };
    let Some(automatic) = setup.choices.automatic_updates else {
        return Ok(());
    };
    let Some(node) = super::node_service::get_node_by_id(db, node_id).await? else {
        return Ok(());
    };
    if node.user_id != setup.choices.owner_id.as_deref().unwrap_or(&setup.user_id) {
        return Ok(());
    }
    let mut row = MachineUpdate::new(&node.id, &node.user_id);
    row.automatic = automatic;
    let doc = bson::to_document(&row)
        .map_err(|_| AppError::Internal("Could not encode update policy".into()))?;
    db.collection::<MachineUpdate>(COLLECTION_NAME)
        .update_one(doc! {"_id":node_id}, doc! {"$setOnInsert":doc})
        .upsert(true)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::sync::{Barrier, Notify};
    tokio::task_local! {
        pub(super) static OBSERVE_GATE: (Arc<Barrier>, Arc<Notify>);
    }

    #[tokio::test]
    async fn machine_progress_only_advances_within_the_current_attempt() {
        Box::pin(async {
            let f =
                super::super::assistant_authority_tests::fixture("monotonic_update_progress").await;
            let node = super::super::machine_integration_tests::node(&f, &f.owner).await;
            let mut row = MachineUpdate::new(&node.id, &node.user_id);
            row.attempt_id = Some(uuid::Uuid::new_v4().to_string());
            row.target_version = Some(TARGET.into());
            row.phase = "manual_step".into();
            row.requested_at = Some(Utc::now());
            row.deadline = Some(Utc::now() + Duration::minutes(20));
            let rows = f.state.db.collection::<MachineUpdate>(COLLECTION_NAME);
            rows.insert_one(&row).await.unwrap();
            for (phase, expected) in [
                (Phase::Queued, "queued"),
                (Phase::Verifying, "verifying"),
                (Phase::Downloading, "downloading"),
                (Phase::Restarting, "restarting"),
            ] {
                let report = Progress {
                    target: TARGET.into(),
                    phase,
                    started_at_ms: Utc::now().timestamp_millis() as u64,
                    code: None,
                    updater: None,
                };
                observe(&f.state.db, &node, Some(&report)).await.unwrap();
                assert_eq!(get(&f.state.db, &node).await.unwrap().phase, expected);
            }
            let before = get(&f.state.db, &node).await.unwrap();
            for phase in [
                Phase::Downloading,
                Phase::Verifying,
                Phase::Queued,
                Phase::Restarting,
            ] {
                let report = Progress {
                    target: TARGET.into(),
                    phase,
                    started_at_ms: Utc::now().timestamp_millis() as u64,
                    code: None,
                    updater: None,
                };
                observe(&f.state.db, &node, Some(&report)).await.unwrap();
                let after = get(&f.state.db, &node).await.unwrap();
                assert_eq!(after.phase, "restarting");
                assert_eq!(after.updated_at, before.updated_at);
            }
            for terminal in ["failed", "rolled_back"] {
                rows.update_one(doc! {"_id":&node.id}, doc! {"$set":{"phase":"queued"}})
                    .await
                    .unwrap();
                finish(&f.state.db, &row, terminal, None).await.unwrap();
                let report = Progress {
                    target: TARGET.into(),
                    phase: Phase::Downloading,
                    started_at_ms: Utc::now().timestamp_millis() as u64,
                    code: None,
                    updater: None,
                };
                observe(&f.state.db, &node, Some(&report)).await.unwrap();
                assert_eq!(get(&f.state.db, &node).await.unwrap().phase, terminal);
            }
            f.state.db.drop().await.unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn late_machine_progress_cannot_reopen_a_completed_attempt() {
        Box::pin(async {
            let f = super::super::assistant_authority_tests::fixture("late_update_progress").await;
            let node = super::super::machine_integration_tests::node(&f, &f.owner).await;
            let mut row = MachineUpdate::new(&node.id, &node.user_id);
            row.attempt_id = Some(uuid::Uuid::new_v4().to_string());
            row.target_version = Some(TARGET.into());
            row.phase = "queued".into();
            row.requested_at = Some(Utc::now());
            row.deadline = Some(Utc::now() + Duration::minutes(20));
            f.state
                .db
                .collection::<MachineUpdate>(COLLECTION_NAME)
                .insert_one(&row)
                .await
                .unwrap();
            let report = Progress {
                target: TARGET.into(),
                phase: Phase::Downloading,
                started_at_ms: Utc::now().timestamp_millis() as u64,
                code: None,
                updater: None,
            };
            let arrived = Arc::new(Barrier::new(2));
            let resume = Arc::new(Notify::new());
            let (late, ()) = tokio::join!(
                OBSERVE_GATE.scope(
                    (arrived.clone(), resume.clone()),
                    observe(&f.state.db, &node, Some(&report))
                ),
                async {
                    arrived.wait().await;
                    finish(&f.state.db, &row, "connected", None).await.unwrap();
                    resume.notify_one();
                }
            );
            late.unwrap();
            assert_eq!(
                get(&f.state.db, &node).await.unwrap().phase,
                "connected",
                "a late downloading observation must not reopen Connected"
            );
            f.state.db.drop().await.unwrap();
        })
        .await;
    }
}
