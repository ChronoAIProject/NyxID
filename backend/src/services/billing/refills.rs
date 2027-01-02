use bson::{Bson, Document, doc};
use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use mongodb::{ClientSession, Database, options::ReturnDocument};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use utoipa::ToSchema;
use uuid::Uuid;

use super::{
    grants,
    offers::{
        self,
        admin::{Page, timestamp},
    },
    schedules, targets,
};
use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_target::BillingTargetKind,
        credit_grant::{
            COLLECTION_NAME as GRANTS, CreditGrant, CreditGrantRefillOrigin, CreditGrantStatus,
        },
        credit_refill::{
            COLLECTION_NAME as JOBS, CreditRefill as Job, CreditRefillItem as Item,
            ITEMS_COLLECTION_NAME as ITEMS, RefillAction as Action, RefillMode,
            RefillState as State,
        },
        credit_schedule::{
            COLLECTION_NAME as SCHEDULES, CreditSchedule as Schedule, SchedulePeriod,
            ScheduleTiming,
        },
        credit_schedule_period::{COLLECTION_NAME as PERIODS, CreditSchedulePeriod as Period},
        credit_schedule_recipient::{
            COLLECTION_NAME as RECIPIENTS, CreditScheduleRecipient as Recipient,
        },
        credits::Credits,
        user::COLLECTION_NAME as USERS,
    },
    services::{
        audit_service::{self, AuditActor},
        security_effect_service, security_readiness_service,
        transaction_service::{durable_database, run_db_only},
    },
};
mod worker;
pub(crate) use worker::tick;
#[cfg(test)]
pub(crate) use worker::{SKIP_POSTING, TEST_PAYOUT_NOW, advance};

pub const READINESS: &str = "billing:refills-v1";
const MAX_COUNT: i64 = 9_007_199_254_740_991;

pub(crate) async fn require_ready(db: &Database) -> AppResult<()> {
    security_readiness_service::require_serving_all(db, &[offers::READINESS, READINESS]).await
}

fn identity(kind: &str, left: &str, right: &str) -> String {
    Uuid::new_v5(
        &Uuid::NAMESPACE_OID,
        format!("{kind}:{left}:{right}").as_bytes(),
    )
    .to_string()
}

fn missing() -> AppError {
    AppError::NotFound("Credit refill not found".into())
}

fn invalid() -> AppError {
    AppError::ValidationError("Invalid credit refill request".into())
}

#[derive(Debug)]
struct InvalidRefill;

fn corrupt() -> AppError {
    AppError::DatabaseError(mongodb::error::Error::custom(InvalidRefill))
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateRefill {
    request_id: Uuid,
    expected_updated_at: String,
    schedule_id: Uuid,
    #[serde(default)]
    mode: RefillMode,
    target_kind: BillingTargetKind,
    #[serde(default)]
    target_user_ids: Vec<String>,
    #[serde(default)]
    target_org_ids: Vec<String>,
    #[serde(default)]
    target_group_ids: Vec<String>,
}

pub async fn list(db: &Database, page: Page) -> AppResult<(Vec<Job>, Option<String>)> {
    let limit = page.size()?;
    let filter = page
        .after
        .map_or_else(Document::new, |id| doc! {"_id":{"$gt":id.to_string()}});
    let mut items: Vec<Job> = durable_database(db)
        .collection(JOBS)
        .find(filter)
        .sort(doc! {"_id":1})
        .limit(limit + 1)
        .await?
        .try_collect()
        .await?;
    let next = if items.len() > limit as usize {
        items.pop();
        items.last().map(|job| job.id.clone())
    } else {
        None
    };
    Ok((items, next))
}

pub async fn get(db: &Database, id: &str) -> AppResult<Job> {
    durable_database(db)
        .collection(JOBS)
        .find_one(doc! {"_id":id})
        .await?
        .ok_or_else(missing)
}

async fn audit(
    db: &Database,
    tx: &mut ClientSession,
    actor: &AuditActor,
    event: &str,
    job: &Job,
    grant: Option<&CreditGrant>,
) -> AppResult<()> {
    let intent = audit_service::required::intent(
        Some(actor),
        event,
        Some(serde_json::json!({
            "refill_id":job.id,"schedule_id":job.schedule_id,"grant_id":grant.map(|g|&g.id)
        })),
    )?;
    security_effect_service::enqueue_in_session(db, tx, &[intent]).await
}

fn calendar_start(schedule: &Schedule) -> Option<DateTime<Utc>> {
    (schedule.timing == ScheduleTiming::Calendar)
        .then(|| schedules::schedule_period(schedule.recurrence, schedules::calendar_now()).start)
}

async fn fence_schedule(
    db: &Database,
    tx: &mut ClientSession,
    job: &Job,
) -> AppResult<Option<Schedule>> {
    let rows = db.collection::<Schedule>(SCHEDULES);
    let result = rows
        .find_one_and_update(
            doc! {
                "_id":&job.schedule_id,"is_active":true,
                "updated_at":bson::DateTime::from_chrono(job.expected_updated_at),
                "$or":[{"refill_seq":{"$exists":false}},{"refill_seq":{"$gte":0,"$lt":MAX_COUNT}}]
            },
            doc! {"$inc":{"refill_seq":1_i64}},
        )
        .session(&mut *tx)
        .await?;
    if let Some(s) = result {
        return Ok((calendar_start(&s) == job.calendar_start).then_some(s));
    }
    if let Some(s) = rows
        .find_one(doc! {"_id":&job.schedule_id})
        .session(tx)
        .await?
        && s.is_active
        && s.updated_at == job.expected_updated_at
    {
        return Err(corrupt());
    }
    Ok(None)
}

pub async fn create(db: &Database, actor: &AuditActor, body: CreateRefill) -> AppResult<Job> {
    let db = durable_database(db);
    for (kind, ids) in [
        (BillingTargetKind::SelectedUsers, &body.target_user_ids),
        (BillingTargetKind::OrgMembers, &body.target_org_ids),
        (BillingTargetKind::Groups, &body.target_group_ids),
    ] {
        if (kind == body.target_kind) == ids.is_empty() {
            return Err(invalid());
        }
        let mut seen = std::collections::HashSet::new();
        for id in ids {
            if Uuid::parse_str(id).map_err(|_| invalid())?.to_string() != *id || !seen.insert(id) {
                return Err(invalid());
            }
        }
    }
    let expected = body
        .expected_updated_at
        .parse::<DateTime<Utc>>()
        .map_err(|_| invalid())?;
    if timestamp(expected) != body.expected_updated_at
        && expected.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true) != body.expected_updated_at
    {
        return Err(invalid());
    }
    let expected = bson::DateTime::from_chrono(expected).to_chrono();
    let id = identity("refill", &actor.user_id, &body.request_id.to_string());
    let hash = hex::encode(Sha256::digest(
        serde_json::to_vec(&body).map_err(|_| invalid())?,
    ));
    let replay = |job: Job| {
        if job.request_hash == hash {
            Ok(job)
        } else {
            Err(AppError::CreditOfferConflict("key_reused"))
        }
    };
    let rows = db.collection::<Job>(JOBS);
    if let Some(job) = rows.find_one(doc! {"_id":&id}).await? {
        return replay(job);
    }
    let result = run_db_only(
        &db,
        &(&db, actor, &body, &id, &hash, expected),
        |tx, (db, actor, body, id, hash, expected)| {
            Box::pin(async move {
                #[derive(Deserialize)]
                struct Snapshot {
                    schedule: Schedule,
                    now: bson::DateTime,
                    cluster: bson::Timestamp,
                }
                let snapshot = db
                    .collection::<Snapshot>(SCHEDULES)
                    .find_one(doc! {"_id":body.schedule_id.to_string()})
                    .projection(
                        doc! {"_id":0,"schedule":"$$ROOT","now":"$$NOW","cluster":"$$CLUSTER_TIME"},
                    )
                    .session(&mut *tx)
                    .await?
                    .ok_or_else(|| AppError::NotFound("Credit schedule not found".into()))?;
                let s = snapshot.schedule;
                if !s.is_active {
                    return Err(AppError::CreditOfferConflict("invalid_state"));
                }
                if s.updated_at != *expected {
                    return Err(AppError::CreditOfferConflict("stale"));
                }
                let job = Job {
                    id: id.to_string(),
                    created_by: actor.user_id.clone(),
                    created_at: snapshot.now.to_chrono(),
                    confirmed_at: None,
                    calendar_start: calendar_start(&s),
                    schedule_id: s.id,
                    mode: body.mode,
                    target_kind: body.target_kind,
                    target_user_ids: body.target_user_ids.clone(),
                    target_org_ids: body.target_org_ids.clone(),
                    target_group_ids: body.target_group_ids.clone(),
                    state: State::Previewing,
                    people: 0,
                    missing: 0,
                    nothing: 0,
                    maximum: Credits::ZERO,
                    processed: 0,
                    skipped: 0,
                    issued: Credits::ZERO,
                    confirm_by: None,
                    request_hash: hash.to_string(),
                    expected_updated_at: *expected,
                    snapshot: snapshot.cluster,
                    cursor: None,
                };
                if fence_schedule(db, tx, &job).await?.is_none() {
                    return Err(AppError::CreditOfferConflict("stale"));
                }
                db.collection::<Job>(JOBS)
                    .insert_one(&job)
                    .session(&mut *tx)
                    .await?;
                audit(db, tx, actor, "billing.refill.created", &job, None).await?;
                Ok(job)
            })
        },
    )
    .await;
    match result {
        Ok(job) => Ok(job),
        Err(err) => rows
            .find_one(doc! {"_id":id})
            .await?
            .map_or(Err(err), replay),
    }
}

fn terminal_fields(state: State) -> AppResult<Document> {
    Ok(doc! {
        "state": bson::to_bson(&state).map_err(|_| corrupt())?,
        "ended_at": "$$NOW",
        "cleanup_pending": {"$cond":[
            {"$in":["$state",["previewing","ready"]]}, true, "$$REMOVE"
        ]}
    })
}

async fn end(db: &Database, tx: &mut ClientSession, job: &Job, state: State) -> AppResult<Job> {
    let filter = doc! {
        "_id": &job.id, "cursor": job.cursor.as_deref(),
        "state": bson::to_bson(&job.state).map_err(|_| corrupt())?,
    };
    let update = vec![doc! {"$set":terminal_fields(state)?}];
    let rows = db.collection::<Job>(JOBS);
    let Some(updated) = rows
        .find_one_and_update(filter, update)
        .return_document(ReturnDocument::After)
        .session(&mut *tx)
        .await?
    else {
        return rows
            .find_one(doc! {"_id":&job.id})
            .session(tx)
            .await?
            .ok_or_else(missing);
    };
    Ok(updated)
}

pub async fn stop(db: &Database, actor: &AuditActor, id: &str) -> AppResult<Job> {
    let db = durable_database(db);
    run_db_only(&db, &(&db, actor, id), |tx, (db, actor, id)| {
        Box::pin(async move {
            let job = db
                .collection::<Job>(JOBS)
                .find_one(doc! {"_id":*id})
                .session(&mut *tx)
                .await?
                .ok_or_else(missing)?;
            if !matches!(job.state, State::Previewing | State::Ready | State::Running) {
                return Ok(job);
            }
            let stopped = end(db, tx, &job, State::Stopped).await?;
            audit(db, tx, actor, "billing.refill.stopped", &stopped, None).await?;
            Ok(stopped)
        })
    })
    .await
}

fn confirmed(job: &Job, actor: &AuditActor) -> AppResult<bool> {
    if job.created_by != actor.user_id {
        return Err(AppError::CreditOfferForbidden("not_creator"));
    }
    match job.state {
        State::Running | State::Completed => Ok(true),
        State::Stopped if job.confirmed_at.is_some() => Ok(true),
        State::Stale => Err(AppError::CreditOfferConflict("stale")),
        _ => Ok(false),
    }
}

pub async fn confirm(db: &Database, actor: &AuditActor, id: &str) -> AppResult<Job> {
    let db = durable_database(db);
    let result = run_db_only(&db, &(&db, actor, id), |tx, (db, actor, id)| {
        Box::pin(async move {
            let rows = db.collection::<Job>(JOBS);
            let job = rows
                .find_one(doc! {"_id":*id})
                .session(&mut *tx)
                .await?
                .ok_or_else(missing)?;
            if confirmed(&job, actor)? {
                return Ok(job);
            }
            if fence_schedule(db, tx, &job).await?.is_none() {
                if matches!(job.state, State::Failed | State::Stopped) {
                    return Err(AppError::CreditOfferConflict("stale"));
                }
                return end(db, tx, &job, State::Stale).await;
            }
            if job.state != State::Ready {
                if let Some(by) = job.confirm_by
                    && by <= super::database_now(db).await?
                {
                    return Err(AppError::CreditOfferConflict("stale"));
                }
                return Err(AppError::CreditOfferConflict("invalid_state"));
            }
            let saved = rows
                .find_one_and_update(
                    doc! {"_id":*id,"state":"ready","created_by":&actor.user_id,
                    "$expr":{"$gt":["$confirm_by","$$NOW"]}},
                    doc! {"$set":{"state":"running"},"$currentDate":{"confirmed_at":true}},
                )
                .return_document(ReturnDocument::After)
                .session(&mut *tx)
                .await?;
            if let Some(saved) = saved {
                audit(db, tx, actor, "billing.refill.confirmed", &saved, None).await?;
                return Ok(saved);
            }
            let current = rows
                .find_one(doc! {"_id":*id})
                .session(&mut *tx)
                .await?
                .ok_or_else(missing)?;
            if confirmed(&current, actor)? {
                return Ok(current);
            }
            end(db, tx, &current, State::Stale).await
        })
    })
    .await;
    match result {
        Ok(job) if job.state == State::Stale => Err(AppError::CreditOfferConflict("stale")),
        Err(error) => {
            let current = get(&db, id).await?;
            if confirmed(&current, actor)? {
                Ok(current)
            } else {
                Err(error)
            }
        }
        ok => ok,
    }
}
