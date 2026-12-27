//! Bounded, identity-free cohorts over existing financial records.
use super::{QUERY_TIMEOUT, free_grants::retry_snapshot_read, query_error};
use crate::{
    errors::{AppError, AppResult},
    models::{billing_ledger, billing_topup_session, usage_meter, user},
};
use chrono::{DateTime, Datelike, Duration, Utc};
use futures::TryStreamExt;
use mongodb::{
    Database,
    bson::{self, Document, doc},
    options::ReadConcern,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use utoipa::ToSchema;

const MIN_CELL_SIZE: i64 = 10;
const MAX_OWNERS: i64 = 20_000;
const CORE_METRICS: &[&str] = &[
    "requests",
    "bytes",
    "tokens",
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
    "reasoning_tokens",
    "image_input_tokens",
    "image_output_tokens",
    "audio_input_tokens",
    "audio_output_tokens",
    "images",
    "voice_seconds",
];
static REPORT_SLOT: Semaphore = Semaphore::const_new(1);
#[cfg(test)]
pub(crate) static COHORT_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
pub(crate) fn occupy_report_slot() -> tokio::sync::SemaphorePermit<'static> {
    REPORT_SLOT.try_acquire().unwrap()
}

/// The only report window is a complete UTC week, followed through day 14.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query {}

#[derive(Serialize, ToSchema)]
pub struct Response {
    cohort_start: DateTime<Utc>,
    cohort_end: DateTime<Utc>,
    minimum_cell_size: i64,
    cells: Vec<Cell>,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct Cell {
    account_kind: String,
    activity: String,
    funding: String,
    purchase: String,
    conversion: String,
    owners: i64,
}

fn window(now: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
    // D14 is complete even for the latest entrant. Keep the oldest cohort
    // entrants inside the raw meter's minimum 30-day retention.
    let monday = now.date_naive() - Duration::days(i64::from(now.weekday().num_days_from_monday()));
    let end = (monday - Duration::days(14))
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc();
    (end - Duration::days(7), end)
}

pub async fn report(db: &Database, now: DateTime<Utc>) -> AppResult<Response> {
    let _slot = REPORT_SLOT
        .try_acquire()
        .map_err(|_| AppError::RateLimitedWithRetry { retry_after: 5 })?;
    let (cohort_start, cohort_end) = window(now);
    let pipeline = pipeline(cohort_start, cohort_end);
    let too_large = || AppError::Conflict("Cohort exceeds the owner limit".into());
    let users = db.collection::<Document>(user::COLLECTION_NAME);
    let rows: Vec<Document> =
        tokio::time::timeout(QUERY_TIMEOUT + std::time::Duration::from_secs(2), async {
            // Refuse a cohort that is too large before reading what each owner used.
            let size = users
                .count_documents(members(cohort_start, cohort_end))
                .limit(MAX_OWNERS as u64 + 1)
                .max_time(QUERY_TIMEOUT)
                .await
                .map_err(query_error)?;
            if size > MAX_OWNERS as u64 {
                return Err(too_large());
            }
            retry_snapshot_read(|| async {
                users
                    .aggregate(pipeline.clone())
                    .max_time(QUERY_TIMEOUT)
                    .read_concern(ReadConcern::snapshot())
                    .await?
                    .try_collect()
                    .await
            })
            .await
        })
        .await
        .map_err(|_| AppError::AdminUsageQueryTimeout)??;

    let mut cells = Vec::new();
    let mut population = 0;
    for row in rows {
        let mut cell: Cell = bson::from_document(row)
            .map_err(|_| AppError::Internal("Invalid cohort aggregate".into()))?;
        population += cell.owners;
        if cell.owners >= MIN_CELL_SIZE {
            // Use disjoint cells only and round down. No marginal totals or
            // suppressed labels from which to recover small-cell counts.
            cell.owners -= cell.owners % MIN_CELL_SIZE;
            cells.push(cell);
        }
    }
    if population > MAX_OWNERS {
        return Err(too_large());
    }

    Ok(Response {
        cohort_start,
        cohort_end,
        minimum_cell_size: MIN_CELL_SIZE,
        cells,
    })
}

fn members(start: DateTime<Utc>, end: DateTime<Utc>) -> Document {
    doc! {
        "created_at":{"$gte":bson::DateTime::from_chrono(start),"$lt":bson::DateTime::from_chrono(end)},
        "user_type":{"$in":["person","org",null]},"is_active":true,"is_admin":{"$ne":true},
        "is_operator":{"$ne":true},"platform_personal_deleting":{"$ne":true},
    }
}

fn pipeline(start: DateTime<Utc>, end: DateTime<Utc>) -> Vec<Document> {
    vec![
        doc! {"$match":members(start, end)},
        doc! {"$limit":MAX_OWNERS + 1},
        doc! {"$project":{
            "user_type":{"$ifNull":["$user_type","person"]},"start":"$created_at",
            "day7":{"$dateAdd":{"startDate":"$created_at","unit":"day","amount":7}},
            "day14":{"$dateAdd":{"startDate":"$created_at","unit":"day","amount":14}},
        }},
        doc! {"$lookup":{
            "from":usage_meter::COLLECTION_NAME, "localField":"_id", "foreignField":"billing_owner_id",
            "let":{"owner":"$_id","kind":"$user_type","start":"$start","day7":"$day7","day14":"$day14"},
            "pipeline": usage(), "as":"usage",
        }},
        doc! {"$lookup":{
            "from":billing_ledger::COLLECTION_NAME, "localField":"_id", "foreignField":"owner_id",
            "let":{"owner":"$_id","start":"$start","day14":"$day14"},
            "pipeline": purchases(), "as":"purchase",
        }},
        doc! {"$set":{
            "usage":{"$first":"$usage"}, "purchase":{"$first":"$purchase"},
        }},
        doc! {"$set":{
            "rank":{"$ifNull":["$purchase.rank",0]},
            "paid_at":{"$min":[
                {"$ifNull":["$purchase.stripe_paid_at","$day14"]},
                {"$ifNull":["$purchase.lago_paid_at","$day14"]},
            ]},
        }},
        doc! {"$project":{
            "_id":0, "account_kind":"$user_type",
            "activity":{"$switch":{"branches":[
                {"case":{"$and":["$usage.early","$usage.later"]},"then":"observed_by_day7_and_returned_by_day14"},
                {"case":"$usage.early","then":"observed_by_day7_only"},
                {"case":"$usage.later","then":"first_observed_days7_to14"},
            ],"default":"no_observed_core_usage"}},
            "funding":{"$switch":{"branches":[
                {"case":{"$not":[{"$or":["$usage.early","$usage.later"]}]},"then":"no_observed_core_usage"},
                {"case":{"$and":["$usage.unknown","$usage.free","$usage.wallet"]},"then":"mixed_with_unknown"},
                {"case":{"$and":["$usage.unknown","$usage.free"]},"then":"free_funded_with_unknown"},
                {"case":{"$and":["$usage.unknown","$usage.wallet"]},"then":"wallet_funded_with_unknown"},
                {"case":{"$and":["$usage.free","$usage.wallet"]},"then":"mixed"},
                {"case":"$usage.free","then":"free_funded"},
                {"case":"$usage.wallet","then":"wallet_funded"},
            ],"default":"unknown"}},
            "conversion":{"$switch":{"branches":[
                {"case":{"$and":["$usage.early",{"$lt":["$paid_at","$day14"]},
                    {"$gt":["$paid_at","$usage.first"]}]},"then":"early_usage_then_purchase_by_day14"},
                {"case":{"$and":[{"$or":["$usage.early","$usage.later"]},{"$lt":["$paid_at","$day14"]},
                    {"$lte":["$paid_at","$usage.first"]}]},"then":"purchase_before_or_at_first_usage"},
            ],"default":"no_observed_early_usage_then_purchase"}},
            "purchase":{"$switch":{"branches":[
                {"case":{"$eq":["$rank",4]},"then":"stripe_live_net_paid"},
                {"case":{"$eq":["$rank",3]},"then":"stripe_pending_or_unverified"},
                {"case":{"$eq":["$rank",2]},"then":"lago_provider_reported"},
                {"case":{"$eq":["$rank",1]},"then":"stripe_reversed"},
            ],"default":"no_observed_purchase"}},
        }},
        doc! {"$group":{"_id":{"kind":"$account_kind","activity":"$activity","funding":"$funding","purchase":"$purchase","conversion":"$conversion"},"owners":{"$sum":1_i64}}},
        doc! {"$project":{"_id":0,"account_kind":"$_id.kind","activity":"$_id.activity","funding":"$_id.funding","purchase":"$_id.purchase","conversion":"$_id.conversion","owners":1}},
        doc! {"$sort":{"account_kind":1,"activity":1,"funding":1,"purchase":1,"conversion":1}},
    ]
}

fn usage() -> Vec<Document> {
    vec![
        doc! {"$match":{
            "layer":"platform","status":"finalized","forwarded":true,"quantity":{"$gt":0},
            "metric":{"$in":CORE_METRICS}, "org_channel_guest":null,
            "pool_attempt.completion_cause":{"$in":[null,"complete"]},
            "$expr":{"$and":[
                {"$gte":["$created_at","$$start"]},{"$lt":["$created_at","$$day14"]},
                {"$gte":["$finalized_at","$$start"]},{"$lt":["$finalized_at","$$day14"]},
                {"$or":[{"$eq":["$$kind","org"]},{"$eq":["$actor_user_id","$$owner"]}]},
            ]},
        }},
        doc! {"$project":{
            "finalized_at":1,"early":{"$lt":["$finalized_at","$$day7"]},
            "later":{"$gte":["$finalized_at","$$day7"]},
            "settled":{"$eq":["$funding.settled",true]},
            "free":{"$or":[positive_funding("allowance_funded"),positive_funding("grant_funded"),
                {"$gt":[{"$ifNull":["$funding.allowance_funded_quantity",0]},0]}]},
            "wallet":positive_funding("wallet_funded"),
        }},
        doc! {"$group":{
            "_id":null,"first":{"$min":"$finalized_at"},"early":{"$max":"$early"},"later":{"$max":"$later"},
            "free":{"$max":{"$and":["$settled","$free"]}},
            "wallet":{"$max":{"$and":["$settled","$wallet"]}},
            "unknown":{"$max":{"$not":[{"$and":["$settled",{"$or":["$free","$wallet"]}]}]}},
        }},
    ]
}

fn positive_funding(field: &str) -> Document {
    doc! {"$gt":[{"$ifNull":[format!("$funding.{field}_micros"),format!("$funding.{field}"),0]},0]}
}

fn purchases() -> Vec<Document> {
    vec![
        doc! {"$match":{
            "$or":[{"event_type":"wallet_credited"},{"event_type":"accounting_v2","movement":{"$in":["wallet_credited","stripe_purchase"]}}],
            "$expr":{"$and":[{"$gte":["$created_at","$$start"]},{"$lt":["$created_at","$$day14"]}]},
        }},
        doc! {"$lookup":{
            "from":billing_topup_session::COLLECTION_NAME,"localField":"reference_id","foreignField":"_id",
            "let":{"owner":"$$owner"},
            "pipeline":[
                {"$match":{"$expr":{"$eq":["$owner_id","$$owner"]}}},
                {"$project":{"_id":0,"stripe_purchase.livemode":1,"stripe_purchase.credits_available_at":1,
                    "stripe_purchase.reversal_review_required":1,"stripe_purchase.reversal_totals_agree":1,
                    "stripe_purchase.refunded_minor":1,"stripe_purchase.total_minor":1,
                    "stripe_purchase.reversals.status":1,"stripe_purchase.reversals.amount_minor":1,
                    "stripe_purchase.reversals.decision.action":1,"stripe_purchase.reversals.decision.state":1}},
            ],"as":"orders",
        }},
        doc! {"$set":{"stripe":{"$first":"$orders.stripe_purchase"}}},
        // Refund and dispute observations may cover the same money. Require
        // one independently full reversal and keep partial adverse evidence pending.
        doc! {"$set":{
            "lost_dispute":{"$max":{"$map":{
                "input":{"$ifNull":["$stripe.reversals",[]]},"as":"reversal",
                "in":{"$cond":[{"$in":["$$reversal.status",["lost","charge_refunded"]]},
                    {"$ifNull":["$$reversal.amount_minor",0]},0]},
            }}},
            "applied_credit_reversal":{"$anyElementTrue":[{"$map":{
                "input":{"$ifNull":["$stripe.reversals",[]]},"as":"reversal",
                "in":{"$and":[{"$eq":["$$reversal.decision.action","reverse_credits"]},
                    {"$eq":["$$reversal.decision.state","applied"]}]},
            }}]},
        }},
        doc! {"$project":{"created_at":1,"rank":{"$switch":{"branches":[
            {"case":{"$ne":[{"$ifNull":["$movement",""]},"stripe_purchase"]},"then":2},
            {"case":{"$eq":["$stripe.livemode",false]},"then":0},
            {"case":{"$or":[
                {"$ne":["$stripe.livemode",true]},
                {"$ne":[{"$type":"$stripe.credits_available_at"},"date"]},
                {"$gte":["$stripe.credits_available_at","$$day14"]},
                {"$ne":["$stripe.reversal_totals_agree",true]},
                {"$lte":[{"$ifNull":["$stripe.total_minor",0]},0]},
            ]},"then":3},
            {"case":{"$or":[
                {"$gte":[{"$ifNull":["$stripe.refunded_minor",0]},"$stripe.total_minor"]},
                {"$gte":["$lost_dispute","$stripe.total_minor"]},
            ]},"then":1},
            {"case":{"$or":[
                {"$eq":["$stripe.reversal_review_required",true]},
                {"$gt":["$lost_dispute",0]},
                "$applied_credit_reversal",
            ]},"then":3},
        ],"default":4}}}},
        doc! {"$group":{
            "_id":null,"rank":{"$max":"$rank"},
            "stripe_paid_at":{"$min":{"$cond":[{"$eq":["$rank",4]},"$created_at","$$day14"]}},
            "lago_paid_at":{"$min":{"$cond":[{"$eq":["$rank",2]},"$created_at","$$day14"]}},
        }},
    ]
}

#[cfg(test)]
mod tests;
