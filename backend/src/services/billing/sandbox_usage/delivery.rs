use chrono::{Duration, Utc};
use mongodb::{
    ClientSession, Database,
    bson::{DateTime, Document, doc},
};
use reqwest::StatusCode;

use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_usage_delivery::{BillingUsageDelivery, COLLECTION_NAME as DELIVERIES},
        billing_wallet::{BillingWallet, COLLECTION_NAME as WALLETS},
        credits::{Credits, SCALE},
        usage_meter::{COLLECTION_NAME, UsageMeterRow},
    },
    services::{
        billing::{
            BillingStartupDiagnostic, DiagnosticSeverity,
            lago_client::{LagoError, LagoErrorKind},
        },
        transaction_service,
    },
};

use super::{fleet::require_raw_financial_fleet_in_session, sandbox_runtime::METRICS};

pub(in crate::services::billing) const RAW_ORIGIN: &str = "raw_usage_v2";

pub(in crate::services::billing) fn is_raw_origin(row: &UsageMeterRow) -> bool {
    row.operation.as_deref() == Some(RAW_ORIGIN) && METRICS.contains(&row.metric)
}

pub(in crate::services::billing) fn raw_usage_filter() -> Document {
    doc! { "operation": RAW_ORIGIN, "metric": { "$in": METRICS.map(|metric| metric.as_str()).to_vec() } }
}

pub(in crate::services::billing) const ACK_PENDING_REFRESH: &str = "raw_ack_pending_refresh";

pub(in crate::services::billing) fn exclude_refused(filter: &mut Document) {
    let mut refused = raw_usage_filter();
    // An unanswered replay retains its token and the transient schedule.
    refused.extend(doc! {"raw_refusal":{"$type":"string"}, "raw_attempt":{"$exists":false}});
    filter.insert("$nor", vec![refused]);
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::services::billing) enum Failure {
    Duplicate,
    Unanswered,
    Refused(&'static str),
}

pub(in crate::services::billing) fn failure(error: &LagoError) -> Failure {
    let Some(status) = error.status else {
        return Failure::Unanswered;
    };
    if !status.is_client_error() || status == StatusCode::REQUEST_TIMEOUT {
        return Failure::Unanswered;
    }
    // Ordinary duplicate detection also accepts unrelated uniqueness errors.
    // Every raw acknowledgement needs evidence for the single event we sent.
    let code = error.code.as_deref();
    if status == StatusCode::UNPROCESSABLE_ENTITY && error.kind == LagoErrorKind::Duplicate {
        return if error.closed_period {
            Failure::Refused("closed_period")
        } else if code == Some("transaction_id_taken") || error.transaction_id_conflict {
            Failure::Duplicate
        } else {
            Failure::Refused("duplicate_unconfirmed")
        };
    }
    Failure::Refused(match code {
        _ if error.closed_period => "closed_period",
        Some("closed_period") => "closed_period",
        Some("billable_metric_not_found") => "billable_metric_not_found",
        Some("subscription_not_found") => "subscription_not_found",
        Some("customer_not_found") => "customer_not_found",
        Some("invalid_subscription") => "invalid_subscription",
        Some("wallet_not_found") => "wallet_not_found",
        _ => "provider_refused",
    })
}

// Record even the first dispatch before I/O. An unanswered attempt survives
// process loss and a later refusal cannot establish that it was never counted.
pub(in crate::services::billing) async fn start(
    db: &Database,
    raw: &Document,
    row: &UsageMeterRow,
    receipt: &BillingUsageDelivery,
    token: &str,
) -> AppResult<bool> {
    let filter = doc! {"_id":&row.id,"lago_acked":false,"attempt":row.attempt,"raw_attempt":raw.get("raw_attempt")};
    let update = doc! {"$set":{"raw_attempt":token,"updated_at":DateTime::now()}};
    transition(db, receipt, filter, update, false).await
}

pub(in crate::services::billing) async fn refuse(
    db: &Database,
    raw: &Document,
    receipt: &BillingUsageDelivery,
    token: &str,
    reason: &str,
) -> AppResult<()> {
    let uncertain = raw.contains_key("raw_attempt")
        || raw.get_bool("raw_uncertain") == Ok(true)
        || reason == "duplicate_unconfirmed";
    let filter = doc! {"_id":&receipt.transaction_id,"lago_acked":false,"raw_attempt":token};
    let update = doc! {"$set":{"raw_refusal":reason,"raw_uncertain":uncertain,"updated_at":DateTime::now()},
    "$unset":{"raw_attempt":""},"$inc":{"attempt":1}};
    transition(db, receipt, filter, update, true).await?;
    Ok(())
}

// A stale sender cannot undo a successor's claim. The wallet write orders
// each change of publication eligibility against concurrent provider reads.
async fn transition(
    db: &Database,
    receipt: &BillingUsageDelivery,
    filter: Document,
    update: Document,
    rejected: bool,
) -> AppResult<bool> {
    let context = (db.clone(), receipt.id.clone(), receipt.wallet_id.clone());
    transaction_service::run_db_only(db, &context, |tx, (db, id, wallet)| {
        let filter = filter.clone();
        let update = update.clone();
        Box::pin(async move {
            // A batch can outlive the check that admitted it, so each new
            // attempt reads the fleet. A refusal already happened at Lago.
            if !rejected {
                require_raw_financial_fleet_in_session(db, tx).await?;
            }
            let changed = db
                .collection::<Document>(COLLECTION_NAME)
                .update_one(filter, update)
                .session(&mut *tx)
                .await?;
            if changed.matched_count == 0 {
                return Ok(false);
            }
            if rejected {
                let rejection = doc! {"$set":{"state":"rejected","last_rejected_at":DateTime::now(),
                "resolved_at":null,"expires_at":null},"$inc":{"rejection_count":1_i64}};
                let saved = db
                    .collection::<Document>(DELIVERIES)
                    .update_one(doc! {"_id":id,"state":{"$ne":"acknowledged"}}, rejection)
                    .session(&mut *tx)
                    .await?;
                if saved.matched_count != 1 {
                    return Err(AppError::Conflict("Sandbox delivery changed".into()));
                }
            }
            let bumped = db
                .collection::<Document>(WALLETS)
                .update_one(
                    doc! {"_id":wallet},
                    doc! {"$inc":{"snapshot_generation":1_i64}},
                )
                .session(tx)
                .await?;
            if bumped.matched_count != 1 {
                return Err(AppError::Conflict("Sandbox delivery wallet changed".into()));
            }
            Ok(true)
        })
    })
    .await
}

/// A refund counted at Lago can still offset a local charge or reservation in
/// signed pending. Both callers fence wallets with raw history by generation
/// when claiming a void. Retries retain their original IDs.
pub(in crate::services::billing) async fn can_start_void(
    db: &Database,
    wallet: &BillingWallet,
    raw: &Document,
) -> AppResult<bool> {
    use crate::services::billing::{sandbox_financial_revision::REVISION_FIELD, webhook};
    if !raw.contains_key(REVISION_FIELD) {
        return Ok(true);
    }
    let mut filter = raw_usage_filter();
    filter.extend(doc! {
        "wallet_id": &wallet.id, "lago_acked": false,
        "$or": [{"raw_attempt": {"$exists": true}}, {"raw_uncertain": true}],
    });
    if raw.get_bool(ACK_PENDING_REFRESH) == Ok(true)
        || db
            .collection::<Document>(COLLECTION_NAME)
            .find_one(filter)
            .projection(doc! {"_id":1})
            .await?
            .is_some()
    {
        // An older refresh may have committed and still be deleting its token.
        webhook::queue_refresh(db, &wallet.id, None).await?;
        return Ok(false);
    }
    Ok(true)
}

pub(in crate::services::billing) fn resting(wallet: &BillingWallet) -> Document {
    let mut filter = raw_usage_filter();
    filter.extend(
        doc! {"wallet_id":&wallet.id,"lago_acked":false,"status":"finalized","released":true,
        "raw_attempt":{"$exists":false},"raw_uncertain":{"$ne":true},
        "funding.wallet_charge_credits":{"$type":"number"}},
    );
    filter
}

pub(in crate::services::billing) async fn publishable_pending(
    db: &Database,
    session: &mut ClientSession,
    wallet: &BillingWallet,
    clear: bool,
) -> AppResult<Option<Credits>> {
    match require_raw_financial_fleet_in_session(db, session).await {
        Ok(()) => (),
        Err(AppError::SecurityReadinessUnavailable) => return Ok(None),
        Err(error) => return Err(error),
    }
    let rows = db.collection::<Document>(COLLECTION_NAME);
    let mut filter = raw_usage_filter();
    filter.insert("wallet_id", wallet.id.as_str());
    filter.insert("lago_acked", false);
    filter.insert("$nor", vec![resting(wallet)]);
    if rows
        .find_one(filter)
        .projection(doc! {"_id":1})
        .session(&mut *session)
        .await?
        .is_some()
    {
        return Ok(None);
    }
    if !clear {
        return Ok(Some(wallet.pending_lago_debits));
    }
    Ok(Some(resting_totals(db, session, wallet).await?.pending))
}

#[derive(Default)]
pub(in crate::services::billing) struct RestingTotals {
    pub pending: Credits,
    pub charges: Credits,
}

pub(in crate::services::billing) async fn resting_totals(
    db: &Database,
    session: &mut ClientSession,
    wallet: &BillingWallet,
) -> AppResult<RestingTotals> {
    let mut local = db
        .collection::<Document>(COLLECTION_NAME)
        .find(resting(wallet))
        .projection(doc! {"amount":"$funding.wallet_charge_credits"})
        .session(&mut *session)
        .await?;
    let mut totals = RestingTotals::default();
    while let Some(row) = local.next(&mut *session).await.transpose()? {
        let amount = Credits::from_bson(row.get("amount").cloned().unwrap_or_default(), SCALE)?;
        totals.pending = totals.pending.checked_add(amount)?;
        if amount > Credits::ZERO {
            totals.charges = totals.charges.checked_add(amount)?;
        }
    }
    Ok(totals)
}

pub(in crate::services::billing) async fn diagnostics(
    db: &Database,
) -> AppResult<Vec<BillingStartupDiagnostic>> {
    let mut items = Vec::new();
    for (kind, query, action) in [
        (
            "unsent",
            doc! {"raw_refusal":{"$exists":false}, "raw_attempt":{"$exists":false},
            "raw_uncertain":{"$ne":true},
            "created_at":{"$lte":DateTime::from_chrono(Utc::now()-Duration::minutes(15))}},
            "Check the pinned subscription, wallet and metric rates. No event has been sent.",
        ),
        (
            "uncertain",
            doc! {"raw_uncertain":true},
            "Check transaction identity and the actual charge before resolution. Wallet publication waits for proof.",
        ),
        (
            "closed",
            doc! {"raw_uncertain":false,"raw_refusal":"closed_period"},
            "Ask Finance to reconcile the closed period. Automatic delivery is paused.",
        ),
        (
            "retry",
            doc! {"raw_uncertain":false,"raw_refusal":{"$type":"string","$ne":"closed_period"}},
            "Check provider setup. Delivery retries with the same transaction ID.",
        ),
    ] {
        let mut filter = raw_usage_filter();
        filter.extend(doc! {"status":"finalized","lago_acked":false});
        filter.extend(query);
        if let Some(row) = db
            .collection::<Document>(COLLECTION_NAME)
            .find_one(filter)
            .projection(doc! {"raw_refusal":1,"updated_at":1})
            .sort(doc! {"updated_at":1})
            .await?
        {
            items.push(BillingStartupDiagnostic {
                code: format!("sandbox_delivery_{kind}"),
                severity: DiagnosticSeverity::Action,
                technical_details: None,
                summary: "Sandbox usage delivery needs attention".into(),
                detail: format!(
                    "Transaction {} · {}",
                    row.get_str("_id").unwrap_or("unknown"),
                    row.get_str("raw_refusal").unwrap_or("before POST")
                ),
                remediation: action.into(),
                detected_at: row
                    .get_datetime("updated_at")
                    .map_or_else(|_| Utc::now(), |at| at.to_chrono()),
            });
        }
    }
    Ok(items)
}
