use super::super::capacity::{self, Budget, Wait};
use super::*;
use crate::{
    models::{
        guild_answer::COLLECTION_NAME,
        guild_event::{self, Receipt},
        guild_share::{self, Share},
    },
    services::{erasure_admission, transaction_service},
};
use chrono::{TimeDelta, Utc};
use guild_client::contract::event::{AskChanged, AskKind};
use mongodb::{
    ClientSession, Collection, IndexModel,
    options::{IndexOptions, ReturnDocument},
};

pub(in crate::services::guild) async fn ensure_indexes(
    db: &Database,
) -> mongodb::error::Result<()> {
    let index = |keys| IndexModel::builder().keys(keys).build();
    jobs(db)
        .create_indexes([
            capacity::wait_index(),
            IndexModel::builder()
                .keys(doc! {"runtime_id":1,"workspace_id":1,"ask":1,"revision":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
            index(doc! {"user_id":1,"_id":1}),
            index(doc! {"user_id":1,"starts":1}),
            index(doc! {"user_id":1,"phase":1,"created_at":1,"sequence":1,"_id":1}),
            index(doc! {"user_id":1,"workspace_id":1,"root":1}),
            index(doc! {"runtime_id":1,"due_at":1}),
            IndexModel::builder()
                .keys(doc! {"user_id":1})
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(doc! {"phase":"running"})
                        .build(),
                )
                .build(),
            IndexModel::builder()
                .keys(doc! {"expires_at":1})
                .options(IndexOptions::builder().expire_after(Duration::ZERO).build())
                .build(),
        ])
        .await?;
    Ok(())
}

pub(super) fn jobs(db: &Database) -> Collection<Job> {
    db.collection(COLLECTION_NAME)
}

fn ended() -> Document {
    doc! {"phase":"ended","local_wait":null,"wait_signal":Wait::clear_signal(),"lease_until":null,"due_at":null,"sealed":null,
    "expires_at":DateTime::from_chrono(Utc::now()+limits::RECEIPT_TTL)}
}

pub(in crate::services::guild) async fn project(
    db: &Database,
    tx: &mut ClientSession,
    row: &Receipt,
    ask: &AskChanged,
) -> AppResult<()> {
    let id = &row.identity;
    let revision = i64::try_from(ask.revision.0).map_err(|_| invalid())?;
    let mut key =
        doc! {"runtime_id":&id.runtime_id,"workspace_id":&id.workspace_id,"ask":ask.id.as_str()};
    let mut older = key.clone();
    older.extend(doc! {"phase":{"$ne":"ended"},"revision":{"$lt":revision}});
    let changed = jobs(db)
        .update_many(older.clone(), vec![doc! {"$set":ended()}])
        .session(&mut *tx)
        .await?;
    if changed.modified_count > 0 {
        older.insert("phase", "ended");
        if let Some(old) = jobs(db)
            .find_one(older)
            .sort(doc! {"revision":-1})
            .session(&mut *tx)
            .await?
        {
            wake_next(db, &old.user_id, Some(tx)).await?;
        }
    }
    let Party::Agent(remote) = &ask.to else {
        return Ok(());
    };
    if ask.state != AskState::Open
        || id.event_type != "ask.created"
        || !matches!(
            ask.kind,
            AskKind::Question | AskKind::Review | AskKind::Routing
        )
    {
        return Ok(());
    }
    let Some(share) = db
        .collection::<Share>(guild_share::COLLECTION_NAME)
        .find_one(doc! {
            "organization":null,"runtime_id":&id.runtime_id,"workspace_id":&id.workspace_id,"remote_id":remote.as_str(),
            "$or":[{"desired":true},{"may_be_live":true}]
        })
        .session(&mut *tx)
        .await?
    else {
        return Ok(());
    };
    match erasure_admission::fence_in_session(db, &share.user_id, tx).await {
        Err(AppError::Conflict(_)) => return Ok(()),
        other => other?,
    }
    if db
        .collection::<Document>(guild_event::COLLECTION_NAME)
        .find_one(doc! {
            "runtime_id":&id.runtime_id,"workspace_id":&id.workspace_id,"ask_id":ask.id.as_str(),
            "sequence":{"$gt":id.sequence}
        })
        .session(&mut *tx)
        .await?
        .is_some()
    {
        return Ok(());
    }
    key.insert("revision", revision);
    jobs(db).update_one(key,doc!{"$setOnInsert":{
        "_id":uuid::Uuid::new_v4().to_string(),"user_id":share.user_id,"agent_id":share.agent_id,
        "generation":share.generation,"remote_id":remote.as_str(),"sequence":id.sequence,
        "item":ask.work_item_id.as_ref().map(|i|i.as_str()),"created_at":DateTime::from_chrono(row.received_at),
        "phase":"pending","epoch":0_i64,"due_at":DateTime::now()
    }}).upsert(true).session(tx).await?;
    Ok(())
}

// Order by original receipt time, including when an older question has been
// requeued. Sequence breaks ties within a pushed batch.
fn order() -> Document {
    doc! {"created_at":1,"sequence":1,"_id":1}
}

// Release the next waiter as soon as a turn leaves running, including when
// the sealed answer is still waiting for the service. A short due time
// repairs a missed wake. Never move an hourly or daily reset forward.
async fn wake_next(db: &Database, owner: &str, tx: Option<&mut ClientSession>) -> AppResult<()> {
    let rows = jobs(db);
    let wake = rows
        .find_one_and_update(
            doc! {"user_id":owner,"phase":"pending","slot_wait":true,"lease_until":null},
            doc! {"$set":{"due_at":DateTime::now(),"slot_wait":false}},
        )
        .sort(order());
    if let Some(tx) = tx {
        wake.session(tx).await?;
    } else {
        wake.await?;
    }
    Ok(())
}

pub(super) async fn acquire(db: &Database, runtime: &str) -> AppResult<Option<Job>> {
    Ok(jobs(db)
        .find_one_and_update(
            doc! {"runtime_id":runtime,"due_at":{"$lte":DateTime::now()},
            "$expr":{"$lte":[{"$ifNull":["$lease_until",null]},"$$NOW"]}},
            vec![doc! {"$set":{"epoch":{"$add":["$epoch",1_i64]},
            "lease_until":{"$add":["$$NOW",limits::LOCAL_LEASE_MS]},
            "due_at":{"$add":["$$NOW",limits::LOCAL_LEASE_MS]}}}],
        )
        .sort(order())
        .return_document(ReturnDocument::After)
        .await?)
}

fn owned(row: &Job) -> Document {
    doc! {"_id":&row.id,"epoch":row.epoch,"phase":{"$ne":"ended"},
    "$expr":{"$gt":["$lease_until","$$NOW"]}}
}

pub(super) async fn check(db: &Database, row: &Job) -> AppResult<Job> {
    jobs(db).find_one(owned(row)).await?.ok_or_else(invalid)
}

pub(super) async fn unchanged(db: &Database, row: &Job) -> AppResult<()> {
    let mut filter = owned(row);
    filter.insert("stop_check", &row.stop_check);
    jobs(db).find_one(filter).await?.ok_or_else(invalid)?;
    Ok(())
}

/// Give the owner slot back while the workspace waits. Keep every charged
/// turn and any sealed decision. A resume notice advances the due time.
pub(super) async fn wait_for_resume(db: &Database, row: &Job) -> AppResult<Option<DateTime>> {
    let at = DateTime::from_chrono(Utc::now() + limits::SYNC_RETRY);
    if jobs(db)
        .update_one(
            owned(row),
            vec![doc! {"$set":{
                "lease_until":null, "due_at":at, "slot_wait":false,"local_wait":null,"wait_signal":Wait::clear_signal(),
                "phase":{"$cond":[{"$eq":["$phase","running"]},"pending","$phase"]}
            }}],
        )
        .await?
        .matched_count
        == 1
    {
        wake_next(db, &row.user_id, None).await?;
        return Ok(Some(at));
    }
    Ok(None)
}

pub(super) async fn renew(db: &Database, row: &Job) -> AppResult<Job> {
    let until = doc! {"$add":["$$NOW",limits::LOCAL_LEASE_MS]};
    jobs(db)
        .find_one_and_update(
            owned(row),
            vec![doc! {"$set":{"lease_until":&until,"due_at":until}}],
        )
        .await?
        .ok_or_else(invalid)
}

pub(super) async fn end(db: &Database, row: &Job) -> AppResult<()> {
    if jobs(db)
        .update_one(owned(row), vec![doc! {"$set":ended()}])
        .await?
        .modified_count
        == 1
        && row.phase != "sending"
    {
        wake_next(db, &row.user_id, None).await?;
    }
    Ok(())
}
pub(super) async fn defer(db: &Database, row: &Job, at: DateTime) -> AppResult<()> {
    // A failed write after admission must not turn into a voluntary second
    // generation. Running rows are recoverable only by lease expiry.
    let mut filter = owned(row);
    filter.insert("phase", doc! {"$in":["pending","sending"]});
    jobs(db)
        .update_one(filter, doc! {"$set":{"lease_until":null,"due_at":at}})
        .await?;
    Ok(())
}

pub(super) fn share(row: &Job) -> Document {
    doc! {"organization":null,"runtime_id":&row.runtime_id,"workspace_id":&row.workspace_id,"remote_id":&row.remote_id,
    "user_id":&row.user_id,"agent_id":&row.agent_id,"generation":row.generation,
    "desired":true,"status":{"$in":["active","pending","retrying"]},"observed_generation":row.generation}
}

pub(super) enum Admission {
    Admitted(Box<Job>),
    Wait(DateTime),
    Pass(Reason),
}
fn next_slot_check(deadline: DateTime) -> Option<DateTime> {
    let now = Utc::now();
    let cutoff = deadline.to_chrono() - TimeDelta::from_std(limits::ANSWER_TIMEOUT).ok()?;
    (cutoff > now).then(|| DateTime::from_chrono(cutoff.min(now + limits::ANSWER_QUEUE_RETRY)))
}

// A queued row can become due before the preceding turn finishes.
// Only check local capacity then, without refetching workspace facts.
pub(super) async fn still_waiting(db: &Database, row: &Job) -> AppResult<Option<DateTime>> {
    if row.slot_wait
        && let Some(next) = row.deadline.and_then(next_slot_check)
        && jobs(db)
            .find_one(doc! {"user_id":&row.user_id,"phase":"running"})
            .await?
            .is_some()
    {
        defer(db, row, next).await?;
        return Ok(Some(next));
    }
    Ok(None)
}

// The owner fence serializes this check with admission. A newer worker
// finishing its facts first must not overtake an older ready question.
async fn busy(db: &Database, tx: &mut ClientSession, row: &Job) -> AppResult<bool> {
    let earlier = doc! {"$or":[
        {"created_at":{"$lt":row.created_at}},
        {"created_at":row.created_at,"sequence":{"$lt":row.sequence}},
        {"created_at":row.created_at,"sequence":row.sequence,"_id":{"$lt":&row.id}}
    ]};
    let ready = doc! {"$or":[{"slot_wait":true},{"lease_until":{"$type":"date"}},{"due_at":{"$lte":DateTime::now()}}]};
    Ok(jobs(db)
        .find_one(doc! {"user_id":&row.user_id,"_id":{"$ne":&row.id},"$or":[
            {"phase":"running"},
            {"phase":"pending","$and":[earlier,ready]}
        ]})
        .session(tx)
        .await?
        .is_some())
}

pub(super) async fn admit(
    db: &Database,
    row: &Job,
    root: Option<&str>,
    deadline: DateTime,
) -> AppResult<Admission> {
    transaction_service::run_db_only(
        db,
        &(db, row, root, deadline),
        |tx, &(db, row, root, deadline)| Box::pin(admit_in_session(db, tx, row, root, deadline)),
    )
    .await
}

async fn admit_in_session(
    db: &Database,
    tx: &mut ClientSession,
    row: &Job,
    root: Option<&str>,
    deadline: DateTime,
) -> AppResult<Admission> {
    erasure_admission::fence_in_session(db, &row.user_id, tx).await?;
    if DateTime::now() >= deadline {
        return Ok(Admission::Pass(Reason::Timeout));
    }
    if db
        .collection::<Share>(guild_share::COLLECTION_NAME)
        .find_one(share(row))
        .session(&mut *tx)
        .await?
        .is_none()
    {
        return Ok(Admission::Pass(Reason::Stopped));
    }
    if !matches!(row.phase.as_str(), "pending" | "running") || row.admitted_epoch == Some(row.epoch)
    {
        return Err(invalid());
    }
    if row.turns.len() >= limits::ANSWER_ATTEMPTS {
        return Ok(Admission::Pass(Reason::Interrupted));
    }
    let mut filter = owned(row);
    filter.insert("phase", &row.phase);
    filter.insert("stop_check", &row.stop_check);
    filter.insert("admitted_epoch", doc! {"$ne":row.epoch});
    // Only the current epoch can advance its previous turn count.
    filter.insert(format!("turns.{}", row.turns.len()), doc! {"$exists":false});
    let queue = jobs(db);
    // A lost answer gets at most one replacement for this exact revision.
    // Keep its turn receipt without charging the question a second time.
    let windows = if row.starts.is_empty() {
        let goal = root.map(|id| (row.workspace_id.as_str(), id));
        Some(
            Budget::Questions
                .windows(db, tx, &row.user_id, goal)
                .await?,
        )
    } else {
        None
    };
    let wait = match windows.as_ref().and_then(capacity::Windows::blocked) {
        Some(wait) => {
            if let Some(windows) = &windows {
                windows.notify(db, tx).await?;
            }
            let Some(next) = wait.until.filter(|t| *t < deadline) else {
                return Ok(Admission::Pass(Reason::Limit));
            };
            Some((next, false, wait))
        }
        None if row.phase != "running" && busy(db, tx, row).await? => {
            let Some(next) = next_slot_check(deadline) else {
                return Ok(Admission::Pass(Reason::Limit));
            };
            Some((next, true, Wait::BUSY))
        }
        None => None,
    };
    if let Some((next, slot_wait, why)) = wait {
        let mut set = why.fields(&row.workspace_id);
        set.extend(doc! {"phase":"pending","lease_until":null,"due_at":next,
        "deadline":deadline,"slot_wait":slot_wait});
        if queue
            .update_one(filter, doc! {"$set":set})
            .session(&mut *tx)
            .await?
            .matched_count
            != 1
        {
            return Err(invalid());
        }
        if !slot_wait {
            wake_next(db, &row.user_id, Some(tx)).await?;
        }
        return Ok(Admission::Wait(next));
    }
    let mut set = doc! {"phase":"running","local_wait":null,"slot_wait":false,
    "admitted_epoch":row.epoch,"deadline":deadline,"root":root};
    if row.deadline.is_some() && row.phase == "pending" {
        set.insert("wait_signal", &row.workspace_id);
    }
    let mut push = doc! {"turns":uuid::Uuid::new_v4().to_string()};
    if let Some(windows) = windows {
        windows.question_started(db, tx).await?;
        push.insert("starts", DateTime::now());
    }
    let job = queue
        .find_one_and_update(filter, doc! {"$set":set,"$push":push})
        .session(tx)
        .return_document(ReturnDocument::After)
        .await?
        .ok_or_else(invalid)?;
    Ok(Admission::Admitted(Box::new(job)))
}

pub(super) async fn save(
    state: &AppState,
    db: &Database,
    row: &Job,
    reply: &Reply,
) -> AppResult<Job> {
    let generation = row.generation.to_string();
    let path = super::super::record::path("answer", &generation);
    let context =
        crate::crypto::aes::RecordContext::new(COLLECTION_NAME, &row.id, &row.user_id, &path)?;
    let bytes = zeroize::Zeroizing::new(serde_json::to_vec(reply).map_err(|_| invalid())?);
    let sealed = bson::Binary {
        subtype: bson::spec::BinarySubtype::Generic,
        bytes: state
            .encryption_keys
            .encrypt_record(&bytes, &context)
            .await?,
    };
    let mut filter = owned(row);
    filter.insert("phase", &row.phase);
    let saved = jobs(db)
        .find_one_and_update(
            filter,
            vec![doc! {"$set":{"phase":"sending","local_wait":null,"wait_signal":Wait::clear_signal(),"sealed":sealed}}],
        )
        .return_document(ReturnDocument::After)
        .await?
        .ok_or_else(invalid)?;
    if row.phase != "sending" {
        wake_next(db, &row.user_id, None).await?;
    }
    Ok(saved)
}

pub(super) async fn open(state: &AppState, row: &Job) -> AppResult<Reply> {
    let generation = row.generation.to_string();
    let path = super::super::record::path("answer", &generation);
    let context =
        crate::crypto::aes::RecordContext::new(COLLECTION_NAME, &row.id, &row.user_id, &path)?;
    let bytes = state
        .encryption_keys
        .decrypt_record(&row.sealed.as_ref().ok_or_else(invalid)?.bytes, &context)
        .await?;
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}
