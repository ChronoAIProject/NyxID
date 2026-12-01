//! Bounded evidence checks on an already accepted create.
use chrono::{DateTime, Duration, Utc};
use mongodb::{
    Database,
    bson::{self, Bson, Document, doc},
};
use std::sync::Arc;

use super::{
    billing::BillingService, remote_machine_operation_service as operations,
    remote_machine_runtime as runtime, remote_machine_service as lifecycle,
};
use crate::{
    errors::{AppError, AppResult},
    models::{
        remote_machine::{ManagedMachine, ResourceState},
        remote_machine_operation::{COLLECTION_NAME, LifecycleAction, MachineOperation},
    },
};

pub const LIMIT: i64 = 10;
const CHECK_INTERVAL: Duration = Duration::minutes(1);
pub const OBSERVATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);

pub fn deadline(op: &MachineOperation) -> DateTime<Utc> {
    let bound = op.created_at + Duration::minutes(15);
    op.deadline_at.map_or(bound, |saved| saved.min(bound))
}

pub fn pending(machine: &ManagedMachine, op: &MachineOperation) -> bool {
    op.action == LifecycleAction::Create
        && op.terminal_at.is_none()
        && machine.active_operation_id.as_deref() == Some(&op.id)
        && op.machine_id.as_deref() == Some(&machine.node_id)
        && op.owner_id == machine.owner_id
        && matches!(
            machine.resource_state,
            ResourceState::Provisioning
                | ResourceState::Resuming
                | ResourceState::Reconciling
                | ResourceState::Degraded
        )
}

pub fn stop_reason(
    machine: &ManagedMachine,
    op: &MachineOperation,
    now: DateTime<Utc>,
) -> Option<&'static str> {
    if let Some(refusal) = refusal_code(op) {
        Some(refusal)
    } else if now >= deadline(op) {
        Some("expansion_deadline_exceeded")
    } else if !machine.writer_admitted
        && op.retry_count >= LIMIT
        && op.create_observation_until.is_none_or(|until| until <= now)
    {
        Some("create_retry_limit_reached")
    } else {
        None
    }
}

pub fn refusal_code(op: &MachineOperation) -> Option<&'static str> {
    match op.create_refusal.as_deref()? {
        "create_quota_exceeded" => Some("create_quota_exceeded"),
        "create_capacity_unavailable" => Some("create_capacity_unavailable"),
        _ => None,
    }
}

fn active_filter(op: &MachineOperation) -> Document {
    doc! {"_id":&op.id, "owner_id":&op.owner_id,"machine_id":&op.machine_id,"action":"create",
    "state":{"$in":["accepted","applying","reconciling"]},"terminal_at":Bson::Null}
}

/// Claim before observation. An interrupted check consumes its attempt and
/// expires with the observation timeout. Owner retries can advance the schedule
/// but cannot displace a live observer.
pub async fn admit(db: &Database, op: &MachineOperation, now: DateTime<Utc>) -> AppResult<bool> {
    if op.retry_count >= LIMIT || now >= deadline(op) {
        return Ok(false);
    }
    let mut filter = active_filter(op);
    filter.insert("create_refusal", Bson::Null);
    let at = bson::DateTime::from_chrono(now);
    filter.insert("$and", vec![
        doc! {"$or":[{"next_attempt_at":Bson::Null},{"next_attempt_at":{"$lte":at}}]},
        doc! {"$or":[{"create_observation_until":Bson::Null},{"create_observation_until":{"$lte":at}}]},
        doc! {"$or":[{"retry_count":{"$exists":false}},{"retry_count":{"$lt":LIMIT}}]},
    ]);
    let next = now + CHECK_INTERVAL;
    let until = now + OBSERVATION_TIMEOUT;
    Ok(db.collection::<Document>(COLLECTION_NAME).update_one(filter, doc! {
        "$inc":{"retry_count":1_i64},"$set":{"next_attempt_at":bson::DateTime::from_chrono(next),
        "create_observation_until":bson::DateTime::from_chrono(until),"updated_at":at}
    }).await?.matched_count == 1)
}

/// Settle the accepted deadline before returning an owner-visible create.
/// A delayed background scan must not leave the owner polling a pending result.
pub async fn settle_overdue_read(
    db: &Database,
    billing: Arc<BillingService>,
    op: MachineOperation,
) -> AppResult<MachineOperation> {
    if op.action != LifecycleAction::Create
        || op.terminal_at.is_some()
        || Utc::now() < deadline(&op)
    {
        return Ok(op);
    }
    let Some(id) = op.machine_id.as_deref() else {
        return Ok(op);
    };
    if let Some(machine) = lifecycle::get_machine(db, &op.owner_id, id).await?
        && pending(&machine, &op)
    {
        let reason = refusal_code(&op).unwrap_or("expansion_deadline_exceeded");
        runtime::safety_pause(db, Some(billing), &machine, reason).await?;
        return operations::get_operation(db, &op.owner_id, &op.id)
            .await?
            .ok_or_else(|| AppError::NotFound("machine create operation not found".into()));
    }
    Ok(op)
}

pub async fn owner_action(
    db: &Database,
    billing: Arc<BillingService>,
    owner: &str,
    operation: &str,
    retry_count: Option<i64>,
) -> AppResult<MachineOperation> {
    let missing = || AppError::NotFound("machine create operation not found".into());
    let load = || operations::get_operation(db, owner, operation);
    let op = load()
        .await?
        .filter(|op| op.action == LifecycleAction::Create)
        .ok_or_else(missing)?;
    let machine = lifecycle::get_machine(db, owner, op.machine_id.as_deref().ok_or_else(missing)?)
        .await?
        .ok_or_else(missing)?;
    if !pending(&machine, &op) {
        return Ok(op);
    }
    let now = Utc::now();
    if let Some(reason) = stop_reason(&machine, &op, now) {
        runtime::safety_pause(db, Some(billing), &machine, reason).await?;
    } else if let Some(expected) = retry_count {
        // A replay with a previous counter observes the result of its check.
        if expected == op.retry_count && expected < LIMIT {
            let mut filter = active_filter(&op);
            filter.insert(
                "$expr",
                doc! {"$eq":[{"$ifNull":["$retry_count",0]},expected]},
            );
            db.collection::<Document>(COLLECTION_NAME)
                .update_one(
                    filter,
                    doc! {
                        "$min":{"next_attempt_at":bson::DateTime::from_chrono(now)}
                    },
                )
                .await?;
        }
    } else {
        runtime::safety_pause(db, Some(billing), &machine, "create_cancelled").await?;
    }
    load().await?.ok_or_else(missing)
}
