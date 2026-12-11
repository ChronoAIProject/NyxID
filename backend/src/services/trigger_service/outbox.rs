use super::*;
use crate::services::{
    connect_link_service::{WEBHOOK_MAX_DISPATCH_CYCLES, WEBHOOK_REDISPATCH_STALE_SECS},
    erasure_admission, shutdown, transaction_service,
};
use futures::{StreamExt, stream};
use mongodb::ClientSession;

pub(crate) const RECOVERY_CAPABILITY: &str = "triggers:webhook-outbox-v1";

pub(super) fn pending_claim(record: &TriggerDeliveryRecord) -> bson::Document {
    doc! {
        "_id": &record.id,
        "status": "pending",
        "attempts": i64::from(record.attempts),
        "created_at": bson::DateTime::from_chrono(record.created_at),
        "updated_at": bson::DateTime::from_chrono(record.updated_at),
    }
}

fn stale_pending() -> bson::Document {
    let now = Utc::now();
    let cutoff = now - chrono::Duration::seconds(WEBHOOK_REDISPATCH_STALE_SECS);
    doc! {
        "status": "pending",
        "source": { "$in": [null, "webhook"] },
        "updated_at": { "$lte": bson::DateTime::from_chrono(cutoff) },
        "expires_at": { "$gt": bson::DateTime::from_chrono(now) },
    }
}

#[derive(serde::Deserialize)]
struct Candidate {
    #[serde(rename = "_id")]
    id: String,
}

pub(crate) async fn sweep_webhook_deliveries(
    db: &Database,
    keys: &EncryptionKeys,
    max_body_bytes: usize,
) -> AppResult<()> {
    let candidates: Vec<Candidate> = db
        .collection::<Candidate>(TRIGGER_DELIVERIES)
        .find(stale_pending())
        .sort(doc! {"updated_at": 1})
        .projection(doc! {"_id": 1})
        .limit(32)
        .await?
        .try_collect()
        .await?;
    if candidates.is_empty()
        || !crate::services::security_readiness_service::serving_report(db, RECOVERY_CAPABILITY)
            .await?
            .serving_ready
    {
        return Ok(());
    }
    stream::iter(candidates)
        .for_each_concurrent(4, |candidate| async move {
            let Some(_work) = shutdown::process().background() else {
                return;
            };
            if let Err(error) = resume(db, keys, &candidate.id, max_body_bytes).await {
                tracing::warn!(
                    delivery_id = %candidate.id,
                    error_code = error.error_code(),
                    "Trigger delivery recovery failed"
                );
            }
        })
        .await;
    Ok(())
}

async fn resume(
    db: &Database,
    keys: &EncryptionKeys,
    id: &str,
    max_body_bytes: usize,
) -> AppResult<()> {
    let claim = transaction_service::run_db_only(db, &(db, id), |session, &(db, id)| {
        Box::pin(claim_stale(db, id, session))
    })
    .await?;
    let Some((record, trigger)) = claim else {
        return Ok(());
    };
    match crate::services::trigger_record_service::envelope(keys, &record).await {
        Ok(body) => dispatch(db, keys, &trigger, &record, &body, max_body_bytes).await,
        Err(_) => settle(db, &record, &Err(interrupted("invalid_envelope"))).await,
    }
}

async fn claim_stale(
    db: &Database,
    id: &str,
    session: &mut ClientSession,
) -> AppResult<Option<(TriggerDeliveryRecord, Trigger)>> {
    let records = db.collection::<TriggerDeliveryRecord>(TRIGGER_DELIVERIES);
    let mut filter = stale_pending();
    filter.insert("_id", id);
    let Some(mut record) = records.find_one(filter).session(&mut *session).await? else {
        return Ok(None);
    };
    let triggers = db.collection::<Trigger>(TRIGGERS);
    let parent = doc! {"_id": &record.trigger_id, "user_id": &record.user_id};
    let trigger = triggers
        .find_one(parent.clone())
        .session(&mut *session)
        .await?;
    if trigger
        .as_ref()
        .is_some_and(|trigger| trigger.source == TriggerSource::Schedule)
    {
        // Classify an older scheduler row once. Its run owns dispatch.
        let classified = records
            .update_one(pending_claim(&record), doc! {"$set":{"source":"schedule"}})
            .session(session)
            .await?;
        if classified.matched_count != 1 {
            tracing::debug!(
                delivery_id = id,
                "Lost scheduled delivery classification race"
            );
        }
        return Ok(None);
    }
    // An old binary may already have sent once without recording a reservation.
    let cycles = record.dispatch_cycles.unwrap_or(1);
    let reason = if record.envelope_encrypted.is_none() {
        Some("delivery_interrupted")
    } else if cycles >= WEBHOOK_MAX_DISPATCH_CYCLES {
        Some("abandoned")
    } else if !trigger.as_ref().is_some_and(|t| {
        t.status == TriggerStatus::Active && matches!(t.delivery, TriggerDelivery::Webhook { .. })
    }) {
        Some("trigger_unavailable")
    } else {
        match erasure_admission::fence_in_session(db, &record.user_id, session).await {
            Ok(()) => None,
            Err(AppError::Conflict(_)) => Some("owner_erasure"),
            Err(error) => return Err(error),
        }
    };
    if let Some(reason) = reason {
        fail_in_session(db, session, &record, &interrupted(reason)).await?;
        return Ok(None);
    }

    let reserved_at = Utc::now();
    let reservation = doc! { "$set": {
        "dispatch_cycles": i64::from(cycles + 1),
        "updated_at": bson::DateTime::from_chrono(reserved_at),
    }};
    let reserved = records
        .update_one(pending_claim(&record), reservation)
        .session(&mut *session)
        .await?;
    if reserved.matched_count != 1 {
        return Ok(None);
    }

    // The write conflicts with deletion, rotation and edits. Like replay it
    // advances run_version while preserving the configuration's updated_at.
    let mut trigger = trigger.expect("eligible webhook");
    let mut update = doc! {"$inc":{"run_version":1_i64}};
    if trigger.delivery_key_id.is_none() {
        let key_id = webhook_delivery_service::generate_signing_key_id();
        update.insert("$set", doc! {"delivery_key_id": &key_id});
        trigger.delivery_key_id = Some(key_id);
    }
    triggers.update_one(parent, update).session(session).await?;
    record.updated_at = reserved_at;
    record.dispatch_cycles = Some(cycles + 1);
    Ok(Some((record, trigger)))
}

fn interrupted(reason: &'static str) -> DeliveryFailure {
    DeliveryFailure {
        attempts: 0,
        reason,
        last_status: None,
    }
}

pub(super) async fn dispatch(
    db: &Database,
    keys: &EncryptionKeys,
    trigger: &Trigger,
    record: &TriggerDeliveryRecord,
    body: &[u8],
    max_body_bytes: usize,
) -> AppResult<()> {
    let outcome = send_reserved(keys, trigger, record, body, max_body_bytes).await?;
    settle(db, record, &outcome).await?;
    if outcome.is_ok() {
        audit_service::log_async(
            db.clone(),
            Some(record.user_id.clone()),
            "trigger_event_forwarded".into(),
            Some(serde_json::json!({
                "trigger_id": &record.trigger_id,
                "event_id": &record.event_id,
                "delivery_type": "webhook",
            })),
            None,
            None,
            None,
            None,
        );
    }
    Ok(())
}

pub(super) async fn send_reserved(
    keys: &EncryptionKeys,
    trigger: &Trigger,
    record: &TriggerDeliveryRecord,
    body: &[u8],
    max_body_bytes: usize,
) -> AppResult<Result<(), DeliveryFailure>> {
    let expires = (record.updated_at + chrono::Duration::seconds(WEBHOOK_REDISPATCH_STALE_SECS))
        .min(record.expires_at);
    let remaining = (expires - Utc::now()).to_std().map_err(|_| lost_claim())?;
    tokio::time::timeout(
        remaining,
        deliver_webhook_body(keys, trigger, &record.event_id, body, max_body_bytes),
    )
    .await
    .map_err(|_| lost_claim())
}

pub(super) async fn settle(
    db: &Database,
    record: &TriggerDeliveryRecord,
    outcome: &Result<(), DeliveryFailure>,
) -> AppResult<()> {
    if let Err(failure) = outcome {
        return transaction_service::run_db_only(
            db,
            &(db, record, failure),
            |session, &(db, record, failure)| {
                Box::pin(fail_in_session(db, session, record, failure))
            },
        )
        .await;
    }
    update_delivery_after_attempt(db, record, outcome, None).await
}

pub(super) fn lost_claim() -> AppError {
    AppError::Conflict("The delivery claim changed. Refresh its delivery history.".into())
}

async fn fail_in_session(
    db: &Database,
    session: &mut ClientSession,
    record: &TriggerDeliveryRecord,
    failure: &DeliveryFailure,
) -> AppResult<()> {
    update_delivery_after_attempt(db, record, &Err(failure.clone()), Some(session)).await?;
    let actor = audit_service::AuditActor {
        user_id: record.user_id.clone(),
        ip_address: None,
        user_agent: None,
        api_key_id: None,
        api_key_name: None,
    };
    let metadata = serde_json::json!({
        "trigger_id": &record.trigger_id,
        "event_id": &record.event_id,
        "delivery_type": "webhook",
        "attempts": failure.attempts,
        "reason": failure.reason,
        "last_status": failure.last_status,
    });
    audit_service::log_actor_event_in_transaction(
        db,
        session,
        &actor,
        "trigger_webhook_delivery_failed",
        metadata,
    )
    .await?;
    tracing::error!(
        trigger_id = %record.trigger_id,
        event_id = %record.event_id,
        attempts = failure.attempts,
        reason = failure.reason,
        last_status = failure.last_status,
        "Trigger webhook delivery exhausted"
    );
    Ok(())
}
