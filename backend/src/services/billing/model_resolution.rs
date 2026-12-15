//! Reconcile private model attempts with complete, still-forwarded reservations.
use super::{BillingStartupDiagnostic, DiagnosticSeverity, ledger, reservation};
use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_ledger::BillingLedgerEntry,
        credits::Credits,
        platform_model_tariff::{ModelChargeVector, ModelTariff},
        usage_meter::{BillingLayer, UsageMeterRow, UsageStatus},
    },
    services::{audit_service, security_readiness_service as readiness, transaction_service},
};
use bson::{Document, doc};
use chrono::Utc;
use futures::TryStreamExt;
use mongodb::{ClientSession, Database, options::ReturnDocument};
use std::collections::BTreeSet;

pub(crate) const READINESS: &str = "billing:model-resolution-v1";
pub(crate) const REVIEW_READINESS: &str = "billing:model-review-v1";
const ATTEMPTS: &str = "platform_model_attempts";
const STATE: &str = "billing_stuck_request_recovery";
const ID: &str = "platform_models";
const CAPPED: &str = "model_writeoff_capped";
const UNCAPPED: &str = "model_writeoff_uncapped";
const REVIEWED: &str = "model_writeoff_reviewed";
const DAILY_CREDITS: Credits = Credits::from_whole(5);
const HOURLY_LIMIT: u64 = 50;

fn hourly_filter(now: bson::DateTime) -> Document {
    doc! {
        "movement": UNCAPPED,
        "created_at": {"$gt": bson::DateTime::from_millis(now.timestamp_millis() - 3_600_000)},
    }
}

pub(crate) async fn paused_count(db: &Database, now: bson::DateTime) -> AppResult<Option<u64>> {
    let count = db
        .collection::<Document>("billing_ledger")
        .count_documents(hourly_filter(now))
        .await?;
    Ok((count > HOURLY_LIMIT).then_some(count))
}

pub(crate) async fn ready(db: &Database) -> bool {
    readiness::require_serving(db, READINESS).await.is_ok()
}

fn invalid() -> AppError {
    AppError::Internal("Incomplete model resolution evidence".into())
}

/// The executor has already validated the vector against the selected tariff.
/// Accounting for it after release cannot reclaim returned customer funds.
pub(super) async fn settle_late(
    db: &Database,
    row: &UsageMeterRow,
    vector: &ModelChargeVector,
    digest: &str,
) -> AppResult<()> {
    let tariff = db
        .collection::<ModelTariff>("platform_model_tariffs")
        .find_one(doc! {"_id":&vector.tariff_id})
        .await?
        .ok_or_else(invalid)?;
    let mut value = Credits::ZERO;
    for component in &tariff.components {
        let rate =
            super::amounts::decimal_to_pico(&component.credits_per_unit).ok_or_else(invalid)?;
        let quantity = *vector
            .quantities
            .get(&component.lago_metric_code)
            .ok_or_else(invalid)?;
        value = value.checked_add(super::amounts::cost(i128::from(rate), quantity)?)?;
    }
    let evidence = bson::to_bson(vector).map_err(|_| invalid())?;
    let filter = doc! {
        "_id": &row.id, "released":true,"status":"abandoned",
        "last_error":"model_usage_written_off",
        "model_tariff.tariff_id": &vector.tariff_id,
        "model_tariff.public_model": &vector.public_model,
        "model_tariff.evidence_digest": {"$in":[bson::Bson::Null, bson::Bson::String(digest.into())]},
    };
    let update =
        doc! {"$set":{"model_tariff.evidence_digest":digest,"model_tariff.evidence":evidence}};
    transaction_service::run_db_only(
        db,
        &(db, row, filter, update, value),
        |session, (db, row, filter, update, value)| {
            Box::pin(async move {
                let result = db
                    .collection::<Document>("usage_meter")
                    .update_one(filter.clone(), update.clone())
                    .session(&mut *session)
                    .await?;
                if result.matched_count != 1 {
                    return Err(AppError::Conflict("Model usage evidence changed".into()));
                }
                if result.modified_count == 1 && *value > Credits::ZERO {
                    let id = &row.billing_request_id;
                    let entry = ledger::exact_entry(
                        &row.billing_owner_id,
                        id,
                        "model_late_usage",
                        format!("model-late-usage:{id}"),
                        ledger::transfer(
                            format!("usage:{}", row.id),
                            "platform:model_usage".into(),
                            *value,
                        ),
                        None,
                    );
                    ledger::append_in_session(db, session, entry).await?;
                }
                Ok(())
            })
        },
    )
    .await
}

fn amount(rows: &[UsageMeterRow], tariff: &ModelTariff) -> AppResult<Credits> {
    let first = rows.first().ok_or_else(invalid)?;
    let mut codes = BTreeSet::new();
    let mut total = Credits::ZERO;
    if rows.len() != tariff.components.len() {
        return Err(invalid());
    }
    for row in rows {
        let binding = row.model_tariff.as_ref().ok_or_else(invalid)?;
        if row.billing_owner_id.is_empty()
            || row.billing_owner_id != first.billing_owner_id
            || row.layer != BillingLayer::Platform
            || row.wallet_id != first.wallet_id
            || row.service_id != first.service_id
            || row.org_channel_guest.is_some()
            || !codes.insert(&row.lago_metric_code)
            || !tariff
                .components
                .iter()
                .any(|c| c.lago_metric_code == row.lago_metric_code && c.metric == row.metric)
            || binding.tariff_id != tariff.id
            || binding.public_model != tariff.public_model
            || row.reserved_credits < Credits::ZERO
            || (row.wallet_id.is_none() && row.reserved_credits > Credits::ZERO)
        {
            return Err(invalid());
        }
        total = total.checked_add(row.reserved_credits)?;
        if let Some(f) = &row.funding {
            if f.settled
                || f.settlement_claim_id.is_some()
                || !f.grant_consumptions.is_empty()
                || !f.allowance_consumptions.is_empty()
            {
                return Err(invalid());
            }
            for grant in &f.grant_reservations {
                if grant.amount < Credits::ZERO {
                    return Err(invalid());
                }
                total = total.checked_add(grant.amount)?;
            }
        }
    }
    Ok(total)
}

async fn uncapped(db: &Database, session: &mut ClientSession, row: &Document) -> AppResult<bool> {
    if row.get_bool("output_possible") != Ok(false) {
        return Ok(false);
    }
    let reason = row.get_str("reason").unwrap_or_default();
    if matches!(
        reason,
        "provider_refusal_ambiguous" | "uncertified_provider_refusal"
    ) {
        return Ok(matches!(row.get_i32("provider_status"), Ok(300..=599)));
    }
    if reason != "executor_lost" {
        return Ok(false);
    }
    let (Ok(generation), Ok(start), Ok(end)) = (
        row.get_str("executor_generation"),
        row.get_datetime("created_at"),
        row.get_datetime("lease_until"),
    ) else {
        return Ok(false);
    };
    // A stale observation alone cannot distinguish a restart from a paused worker.
    Ok(db
        .collection::<Document>("audit_log")
        .find_one(doc! {
            "event_type":"backend_shutdown_drain", "event_data.generation":generation,
            "seq":{"$exists":true}, "created_at":{"$gte":start,"$lte":end},
        })
        .projection(doc! {"_id":1})
        .session(session)
        .await?
        .is_some())
}

fn utc_day(now: bson::DateTime) -> bson::DateTime {
    bson::DateTime::from_chrono(
        now.to_chrono()
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc(),
    )
}

async fn within_budget(
    db: &Database,
    session: &mut ClientSession,
    owner: &str,
    start: bson::DateTime,
    held: Credits,
) -> AppResult<bool> {
    let mut cursor = db
        .collection::<BillingLedgerEntry>("billing_ledger")
        .find(doc! {
            "movement":CAPPED,"owner_id":owner,"created_at":{"$gte":start}
        })
        .limit(3)
        .session(&mut *session)
        .await?;
    let previous: Vec<_> = cursor.stream(session).try_collect().await?;
    if previous.len() >= 3 {
        return Ok(false);
    }
    let mut sum = held;
    for entry in previous {
        ledger::validate_postings(&entry)?;
        if let Some(posting) = entry.postings.first() {
            sum = sum.checked_add(posting.amount)?;
        }
    }
    Ok(sum <= DAILY_CREDITS)
}

struct Decision<'a> {
    actor: &'a audit_service::AuditActor,
    key: &'a [u8],
    reason: &'a str,
}

fn conflict() -> AppError {
    AppError::Conflict(
        "Model attempt is no longer pending or has evidence or settlement activity".into(),
    )
}

async fn resolve(
    db: &Database,
    session: &mut ClientSession,
    id: &str,
    decision: Option<&Decision<'_>>,
) -> AppResult<Option<Credits>> {
    let attempts = db.collection::<Document>(ATTEMPTS);
    let filter = doc! {"_id":id,"state":"pending_review"};
    let Some(attempt) = attempts
        .find_one(doc! {"_id":id})
        .session(&mut *session)
        .await?
    else {
        return if decision.is_some() {
            Err(AppError::NotFound("Model attempt not found".into()))
        } else {
            Ok(None)
        };
    };
    if attempt.get_str("state") != Ok("pending_review") {
        if decision.is_some()
            && attempt.get_str("state") == Ok("written_off")
            && attempt.get_str("writeoff_category") == Ok("reviewed")
        {
            let stored = attempt.get("held_credits").ok_or_else(invalid)?;
            return Ok(Some(Credits::from_bson(stored.clone(), 1)?));
        }
        return Ok(None);
    }
    if decision.is_none() && attempt.get_bool("over_daily_cap") == Ok(true) {
        return Ok(None);
    }
    let mut cursor = db
        .collection::<UsageMeterRow>("usage_meter")
        .find(doc! {"billing_request_id":id})
        .limit(129)
        .session(&mut *session)
        .await?;
    let rows: Vec<_> = cursor.stream(&mut *session).try_collect().await?;
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    if rows.len() > 128 {
        return Err(invalid());
    }
    if rows.iter().any(|r| {
        r.model_tariff
            .as_ref()
            .is_some_and(|m| m.evidence_digest.is_some())
    }) {
        attempts
            .update_one(
                filter,
                doc! {"$set":{"state":"evidence_saved","updated_at":bson::DateTime::now()}},
            )
            .session(&mut *session)
            .await?;
        return Ok(None);
    }
    if rows.iter().any(|r| {
        r.status != UsageStatus::Forwarded
            || r.released
            || !r.forwarded
            || r.quantity.is_some()
            || r.pending_platform_usage.is_some()
            || r.pending_resale_quantity.is_some()
            || r.model_tariff.as_ref().is_none_or(|m| m.evidence.is_some())
            || r.usage_checkpoint.as_ref().is_some_and(|c| c.final_report)
    }) {
        return Ok(None);
    }
    let tariff_id = &first.model_tariff.as_ref().ok_or_else(invalid)?.tariff_id;
    let tariff = db
        .collection::<ModelTariff>("platform_model_tariffs")
        .find_one(doc! {"_id":tariff_id})
        .session(&mut *session)
        .await?
        .ok_or_else(invalid)?;
    let held = amount(&rows, &tariff)?;
    let owner = &first.billing_owner_id;

    // All workers write the same fence before reading rolling and daily
    // totals. A conflicting snapshot restarts with the winner's ledger entry.
    let state = db.collection::<Document>(STATE);
    let clock = state
        .find_one_and_update(
            doc! {"_id":ID},
            doc! {"$inc":{"revision":1_i64},"$currentDate":{"observed_at":true}},
        )
        .return_document(ReturnDocument::After)
        .session(&mut *session)
        .await?
        .ok_or_else(invalid)?;
    let now = *clock.get_datetime("observed_at").map_err(|_| invalid())?;
    let (category, movement) = if decision.is_some() {
        ("reviewed", REVIEWED)
    } else {
        let day = utc_day(now);
        if attempt
            .get_datetime("manual_review_day")
            .is_ok_and(|held_day| *held_day >= day)
        {
            return Ok(None);
        }
        let recent = db
            .collection::<Document>("billing_ledger")
            .count_documents(hourly_filter(now))
            .limit(HOURLY_LIMIT + 1)
            .session(&mut *session)
            .await?;
        if recent > HOURLY_LIMIT {
            return Ok(None);
        }
        if uncapped(db, session, &attempt).await? {
            ("uncapped", UNCAPPED)
        } else if held > DAILY_CREDITS || !within_budget(db, session, owner, day, held).await? {
            let mut fields = doc! {"manual_review":true,"manual_review_at":now,"manual_review_day":day,"updated_at":now};
            if held > DAILY_CREDITS {
                fields.insert("over_daily_cap", true);
            }
            attempts
                .update_one(filter, doc! {"$set":fields})
                .session(&mut *session)
                .await?;
            return Ok(None);
        } else {
            ("capped", CAPPED)
        }
    };
    // Evidence persistence writes the coordinator. Updating every component
    // here rules out a concurrent checkpoint, intent or partial release.
    let result=db.collection::<Document>("usage_meter").update_many(
        doc!{"billing_request_id":id,"status":"forwarded","released":false,"quantity":null},
        doc!{"$set":{"released":true,"status":"abandoned","last_error":"model_usage_written_off",
            "finalized_at":now,"updated_at":now}},
    ).session(&mut *session).await?;
    if result.modified_count != rows.len() as u64 {
        return Err(invalid());
    }
    for row in &rows {
        reservation::return_wallet_reservation(db, session, row).await?;
    }
    let mut entry = ledger::exact_entry(
        owner,
        id,
        movement,
        format!("model-writeoff:{id}"),
        ledger::transfer(
            "writeoff:model_usage".into(),
            "platform:model_reservations".into(),
            held,
        ),
        None,
    );
    entry.created_at = now.to_chrono();
    ledger::append_in_session(db, session, entry).await?;
    let event = "platform_model_usage_written_off";
    let mut metadata =
        serde_json::json!({"attempt_id":id,"category":category,"held_credits":held.to_string()});
    if let Some(review) = decision {
        metadata["reason"] = review.reason.into();
        audit_service::log_actor_event_in_session(
            db,
            session,
            review.key,
            review.actor,
            event,
            metadata,
        )
        .await?;
    } else {
        audit_service::log_system_event_in_session(
            db,
            session,
            audit_service::audit_chain_hmac_key().ok_or_else(invalid)?,
            event,
            metadata,
        )
        .await?;
    }
    let updated=attempts.update_one(filter,doc!{"$set":{"state":"written_off","updated_at":now,"writeoff_category":category,"held_credits":held}})
        .session(&mut *session).await?;
    if updated.modified_count != 1 {
        return Err(invalid());
    }
    let mut inc = doc! {};
    inc.insert(format!("{category}_count"), 1_i64);
    inc.insert(format!("{category}_credits"), held);
    state
        .update_one(doc! {"_id":ID}, doc! {"$inc":inc})
        .session(session)
        .await?;
    Ok(Some(held))
}

async fn ensure_state(db: &Database) -> AppResult<()> {
    db.collection::<Document>(STATE)
        .update_one(doc! {"_id":ID}, doc! {"$setOnInsert":{"revision":0_i64}})
        .upsert(true)
        .await?;
    Ok(())
}

pub(crate) async fn write_off(
    db: &Database,
    id: &str,
    reason: &str,
    actor: &audit_service::AuditActor,
    key: &[u8],
) -> AppResult<Credits> {
    if uuid::Uuid::parse_str(id).is_err()
        || reason.trim().is_empty()
        || reason.chars().count() > 256
        || reason.chars().any(char::is_control)
    {
        return Err(AppError::ValidationError(
            "A valid attempt ID and single-line reason of 1 to 256 characters are required".into(),
        ));
    }
    readiness::require_serving(db, READINESS).await?;
    readiness::require_serving(db, REVIEW_READINESS).await?;
    ensure_state(db).await?;
    let decision = Decision {
        actor,
        key,
        reason: reason.trim(),
    };
    transaction_service::run_db_only(db, &(db, id, decision), |session, (db, id, decision)| {
        Box::pin(resolve(db, session, id, Some(decision)))
    })
    .await?
    .ok_or_else(conflict)
}

async fn resolve_one(db: &Database, id: &str) -> AppResult<bool> {
    super::usage_checkpoint::recover_request(db, id, None).await?;
    transaction_service::run_db_only(db, &(db, id), |session, (db, id)| {
        Box::pin(resolve(db, session, id, None))
    })
    .await
    .map(|amount| amount.is_some())
}

pub(crate) async fn sweep(db: &Database) -> AppResult<u64> {
    if !ready(db).await {
        return Ok(0);
    }
    let attempts = db.collection::<Document>(ATTEMPTS);
    // Missing day includes both unreviewed attempts and legacy daily holds.
    let day = utc_day(bson::DateTime::now());
    let eligible = doc! {"state":"pending_review","over_daily_cap":null,
    "$or":[{"manual_review_day":null},{"manual_review_day":{"$lt":day}}]};
    let rows: Vec<_> = attempts
        .find(eligible.clone())
        .sort(doc! {"last_review_at":1,"_id":1})
        .projection(doc! {"_id":1})
        .limit(super::recovery_batch::limit(100))
        .await?
        .try_collect()
        .await?;
    if rows.is_empty() {
        return Ok(0);
    }
    ensure_state(db).await?;
    let mut n = 0;
    let mut failures = super::recovery_batch::Failures::default();
    for row in rows {
        if !super::reconcile::continue_reconcile() || !ready(db).await {
            break;
        }
        let result = failures
            .unit(async {
                let id = row.get_str("_id").map_err(|_| invalid())?;
                uuid::Uuid::parse_str(id).map_err(|_| invalid())?;
                let mut claim = eligible.clone();
                claim.insert("_id", id);
                let result = attempts
                    .update_one(claim, doc! {"$currentDate":{"last_review_at":true}})
                    .await?;
                if result.matched_count == 0 {
                    return Ok(false);
                }
                resolve_one(db, id).await
            })
            .await;
        if result == Some(true) {
            n += 1
        }
    }
    failures.finish(n)
}

pub(super) async fn diagnostics(db: &Database) -> AppResult<Vec<BillingStartupDiagnostic>> {
    let Some(row) = db
        .collection::<Document>(STATE)
        .find_one(doc! {"_id":ID})
        .await?
    else {
        return Ok(vec![]);
    };
    let mut lines = Vec::new();
    let mut count = 0;
    for category in ["capped", "uncapped", "reviewed"] {
        let n = row.get_i64(format!("{category}_count")).unwrap_or_default();
        count += n;
        let credits = row
            .get_decimal128(format!("{category}_credits"))
            .map(|v| v.to_string())
            .unwrap_or_else(|_| "0".into());
        lines.push(format!("category={category} count={n} credits={credits}"));
    }
    if count == 0 {
        return Ok(vec![]);
    }
    Ok(vec![BillingStartupDiagnostic {
        code: "platform_model_usage_written_off".into(),
        severity: DiagnosticSeverity::Info,
        summary: "Platform model write-offs".into(),
        detail: format!("{count} platform model write-offs"),
        technical_details: Some(lines.join("\n")),
        remediation: "Review the category totals and the billing ledger.".into(),
        detected_at: Utc::now(),
    }])
}
