use super::super::capacity::{self, Budget, Wait};
use super::*;
use crate::services::{erasure_admission, transaction_service};
use mongodb::{
    IndexModel,
    options::{IndexOptions, ReturnDocument},
};

pub(crate) async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    let index = |keys| IndexModel::builder().keys(keys).build();
    let unique = |keys, partial| {
        IndexModel::builder()
            .keys(keys)
            .options(
                IndexOptions::builder()
                    .unique(true)
                    .partial_filter_expression(partial)
                    .build(),
            )
            .build()
    };
    jobs(db)
        .create_indexes([
            capacity::wait_index(),
            index(doc! {"user_id":1,"_id":1}),
            index(doc! {"runtime_id":1,"due_at":1}),
            index(doc! {"user_id":1,"admitted_at":1}),
            index(doc! {"user_id":1,"workspace_id":1,"root":1,"admitted_at":1}),
            index(doc! {"user_id":1,"active":1}),
            index(doc! {"user_id":1,"runtime_id":1,"phase":1,"created_at":1,"sequence":1,"_id":1}),
            index(doc! {"user_id":1,"workspace_id":1,"sent_at":-1}),
            unique(
                doc! {"workspace_id":1,"item":1,"offer":1,"remote_id":1},
                None,
            ),
            unique(doc! {"workspace_id":1,"item":1}, Some(doc! {"active":true})),
            unique(doc! {"agent_id":1}, Some(doc! {"active":true})),
            unique(
                doc! {"workspace_id":1,"run_id":1},
                Some(doc! {"run_id":{"$type":"string"}}),
            ),
            IndexModel::builder()
                .keys(doc! {"expires_at":1})
                .options(IndexOptions::builder().expire_after(Duration::ZERO).build())
                .build(),
        ])
        .await?;
    Ok(())
}

pub(super) fn jobs(db: &Database) -> mongodb::Collection<Run> {
    db.collection(COLLECTION_NAME)
}

pub(super) async fn acquire(db: &Database, runtime: &str) -> AppResult<Option<Run>> {
    Ok(jobs(db)
        .find_one_and_update(
            doc! {"runtime_id":runtime,"due_at":{"$lte":DateTime::now()},
            "$expr":{"$lte":[{"$ifNull":["$lease_until",null]},"$$NOW"]}},
            vec![doc! {"$set":{"epoch":{"$add":["$epoch",1_i64]},
            "lease_until":{"$add":["$$NOW",limits::LOCAL_LEASE_MS]},
            "due_at":{"$add":["$$NOW",limits::LOCAL_LEASE_MS]}}}],
        )
        .sort(doc! {"due_at":1})
        .return_document(ReturnDocument::After)
        .await?)
}

pub(super) async fn owned(db: &Database, row: &Run) -> AppResult<Run> {
    jobs(db).find_one(local(row)).await?.ok_or_else(invalid)
}

pub(super) fn local(row: &Run) -> Document {
    doc! {"_id":&row.id,"generation":row.generation,"epoch":row.epoch,
    "$expr":{"$gt":["$lease_until","$$NOW"]}}
}

pub(in crate::services::guild) fn live(id: &str, epoch: i64, generation: i64) -> Document {
    doc! {"_id":id,"epoch":epoch,"generation":generation,"active":true,"revoked":{"$ne":true},"reason":null,
    "$expr":{"$and":[{"$gt":["$lease_until","$$NOW"]},{"$gt":["$remote_until","$$NOW"]},
        {"$gt":["$deadline","$$NOW"]}]}}
}

pub(super) async fn change(db: &Database, row: &Run, set: Document) -> AppResult<Run> {
    let mut filter = local(row);
    filter.insert("phase", &row.phase);
    jobs(db)
        .find_one_and_update(filter, doc! {"$set":set})
        .return_document(ReturnDocument::After)
        .await?
        .ok_or(AppError::AssistantTurnRequired)
}

pub(super) async fn renew(db: &Database, row: &Run) -> AppResult<()> {
    let next = doc! {"$add":["$$NOW",limits::LOCAL_LEASE_MS]};
    let result = jobs(db)
        .update_one(
            local(row),
            vec![doc! {"$set":{"lease_until":&next,"due_at":&next}}],
        )
        .await?;
    if result.matched_count != 1 {
        return Err(AppError::AssistantTurnRequired);
    }
    Ok(())
}

pub(super) async fn defer(db: &Database, row: &Run, delay: Duration) -> AppResult<()> {
    jobs(db)
        .update_one(
            local(row),
            vec![
                doc! {"$set":{"lease_until":null,"capacity_wait":false,"local_wait":null,"wait_signal":Wait::clear_signal(),
                "due_at":{"$add":["$$NOW",delay.as_millis().min(i64::MAX as u128) as i64]}}},
            ],
        )
        .await?;
    Ok(())
}

pub(super) async fn end(db: &Database, row: &Run, reason: &str) -> AppResult<()> {
    finish(db, row, reason).await?;
    wake_next(db, row).await;
    Ok(())
}

async fn finish(db: &Database, row: &Run, reason: &str) -> AppResult<()> {
    if row.reason.as_deref() == Some(authorization::WAIT) {
        authorization::retire(db, row).await?;
    }
    let set = doc! {"active":false,"phase":"ended","local_wait":null,"reason":reason,"sealed":null,
    "expires_at":DateTime::from_chrono(Utc::now()+limits::RECEIPT_TTL),"lease_until":null,"due_at":null};
    if row.phase == "offered" {
        let mut filter = local(row);
        filter.insert("phase", "offered");
        let mut fields = set;
        fields.insert("wait_signal", Wait::clear_signal());
        if jobs(db)
            .update_one(filter, vec![doc! {"$set":fields}])
            .await?
            .matched_count
            != 1
        {
            return Err(invalid());
        }
        return Ok(());
    }
    if !row.has_children && row.round == 0 && row.communication_revision == 0 {
        change(db, row, set).await?;
        return Ok(());
    }
    transaction_service::run_db_only(db,&(db,row,set),|tx,(db,row,set)|{
        Box::pin(async move {
            let mut filter=local(row);
            filter.insert("phase",&row.phase);
            if jobs(db).update_one(filter,doc!{"$set":set}).session(&mut *tx).await?.matched_count!=1 {
                return Err(invalid());
            }
            db.collection::<Document>(crate::models::guild_link::COLLECTION_NAME)
                .update_many(doc!{"parent.run":&row.id,"user_id":&row.user_id,"workspace_id":&row.workspace_id},
                    doc!{"$set":{"phase":"ended","sealed":null,"pending":[],"ack":[],"due_at":null,
                        "lease_until":null,"expires_at":DateTime::from_chrono(Utc::now()+limits::RECEIPT_TTL)}})
                .session(tx).await?;
            Ok(())
        })
    }).await
}

pub(super) async fn share(db: &Database, row: &Run) -> AppResult<Option<Share>> {
    let binding = db
        .collection::<Share>(guild_share::COLLECTION_NAME)
        .find_one(share_filter(row))
        .await?;
    if binding.is_none()
        || !registration::enabled(db, &row.user_id).await?
        || registration::agent(db, &row.user_id, &row.agent_id)
            .await?
            .is_none()
    {
        return Ok(None);
    }
    Ok(binding)
}

pub(super) fn share_filter(row: &Run) -> Document {
    let mut filter = choice(row);
    filter.extend(doc! {"status":"active","observed_generation":row.generation});
    filter
}

fn choice(row: &Run) -> Document {
    doc! {"user_id":&row.user_id,"agent_id":&row.agent_id,"generation":row.generation,
    "runtime_id":&row.runtime_id,"workspace_id":&row.workspace_id,"remote_id":&row.remote_id,
    "desired":true}
}

pub(super) async fn refreshing(db: &Database, row: &Run) -> AppResult<bool> {
    let mut filter = choice(row);
    filter.insert("status", doc! {"$in":["pending","retrying"]});
    Ok(db
        .collection::<Share>(guild_share::COLLECTION_NAME)
        .find_one(filter)
        .await?
        .is_some())
}

pub(super) async fn superseded(db: &Database, row: &Run) -> AppResult<bool> {
    Ok(jobs(db)
        .find_one(doc! {"workspace_id":&row.workspace_id,"item":&row.item,
        "remote_id":&row.remote_id,"offer":{"$gt":row.offer}})
        .await?
        .is_some())
}

pub(super) async fn revoked(db: &Database, row: &Run) -> AppResult<bool> {
    if row.revoked {
        return Ok(true);
    }
    let Some(id) = &row.run_id else {
        return Ok(false);
    };
    Ok(db
        .collection::<Document>(guild_event::COLLECTION_NAME)
        .find_one(doc! {
            "workspace_id":&row.workspace_id,"runtime_id":&row.runtime_id,"route.item":&row.item,
            "route.run":id,"route.fence":row.fence,"route.lost":true
        })
        .projection(doc! {"_id":1})
        .await?
        .is_some())
}

// The same eligibility rules apply when checking contention and waking a
// waiter. Each lookup stops at the corresponding limit. A temporary remote
// failure has its own retry time and does not hold a place in this line.
fn eligible(row: &Run, waking: bool, continuing: bool, only_continuations: bool) -> Vec<Document> {
    let since = DateTime::from_chrono(Utc::now() - chrono::TimeDelta::days(1));
    let mut filter = doc! {"user_id":&row.user_id,"runtime_id":&row.runtime_id,
    "phase":"offered","revoked":{"$ne":true}};
    if waking {
        filter.extend(doc! {"capacity_wait":true,"lease_until":null});
    } else {
        filter.extend(doc! {"$or":[{"_id":&row.id},{"capacity_wait":true},{"capacity_wait":{"$exists":false}}]});
    }
    // Waiting hints affect ordering only. Reservation classifies the
    // attempt again under the owner fence before granting any capacity.
    let resumed = doc! {"$or":[
        {"wait_continuation":true,"_id":{"$ne":&row.id}},
        {"_id":&row.id,"$expr":{"$eq":[continuing,true]}}
    ]};
    if only_continuations {
        filter.insert("$and", vec![resumed.clone()]);
    }
    vec![
        doc! {"$match":filter},
        doc! {"$sort":{"created_at":1,"sequence":1,"_id":1}},
        doc! {"$lookup":{"from":COLLECTION_NAME,"localField":"agent_id","foreignField":"agent_id",
        "pipeline":[{"$match":{"active":true}},{"$limit":1},{"$project":{"_id":1}}],"as":"busy"}},
        doc! {"$match":{"busy":[]}},
        doc! {"$lookup":{"from":COLLECTION_NAME,"localField":"workspace_id","foreignField":"workspace_id",
        "let":{"item":"$item"},"pipeline":[{"$match":{"active":true,"$expr":{"$eq":["$item","$$item"]}}},
        {"$limit":1},{"$project":{"_id":1}}],"as":"busy"}},
        doc! {"$match":{"busy":[]}},
        doc! {"$lookup":{"from":COLLECTION_NAME,"localField":"workspace_id","foreignField":"workspace_id",
        "let":{"root":"$root"},"pipeline":[{"$match":{"user_id":&row.user_id,"continuation":{"$ne":true},"$expr":{"$eq":["$root","$$root"]},
        "$or":[{"admitted_at":{"$gt":since}},{"active":true,"admitted_at":null}]}},
        {"$skip":i64::from(limits::STARTS_PER_ROOT)-1},{"$limit":1},{"$project":{"_id":1}}],"as":"busy"}},
        doc! {"$match":{"$or":[{"busy":[]},resumed]}},
    ]
}

fn ordered(row: &Run, mut offers: Vec<Document>) -> Vec<Document> {
    // The first offer joins at arrival. Subsequent offers cannot predate
    // their workspace's last reservation, even after a burst of arrivals.
    offers.extend([
        doc!{"$group":{"_id":"$workspace_id","candidate":{"$first":"$_id"},"created":{"$first":"$created_at"}}},
        doc!{"$lookup":{"from":COLLECTION_NAME,"localField":"_id","foreignField":"workspace_id",
            "pipeline":[{"$match":{"user_id":&row.user_id,"sent_at":{"$type":"date"}}},
            {"$sort":{"sent_at":-1}},{"$limit":1},{"$project":{"sent_at":1}}],"as":"prior"}},
        doc!{"$set":{"waiting_since":{"$max":["$created",{"$first":"$prior.sent_at"}]}}},
        doc!{"$sort":{"waiting_since":1,"created":1,"_id":1}},
        doc!{"$limit":1}
    ]);
    offers
}

async fn has_turn(
    db: &Database,
    tx: &mut mongodb::ClientSession,
    row: &Run,
    free: i64,
    continuing: bool,
    only_continuations: bool,
) -> AppResult<bool> {
    let jobs = jobs(db);
    let offers = eligible(row, false, continuing, only_continuations);
    // Stop counting at the first offer that would not fit.
    let mut excess = offers.clone();
    excess.extend([
        doc! {"$skip":free},
        doc! {"$limit":1},
        doc! {"$project":{"_id":1}},
    ]);
    if jobs
        .aggregate(excess)
        .session(&mut *tx)
        .await?
        .next(&mut *tx)
        .await
        .transpose()?
        .is_none()
    {
        return Ok(true);
    }
    let mut selected = jobs
        .aggregate(ordered(row, offers))
        .session(&mut *tx)
        .await?;
    let Some(next) = selected.next(&mut *tx).await.transpose()? else {
        return Ok(false);
    };
    let id = next.get_str("candidate").map_err(|_| invalid())?;
    if id == row.id {
        return Ok(true);
    }
    // Capacity may have returned while the winner was in backoff. Only
    // advance that winner, never a worker which already has its lease.
    wake(db, id, Some(tx)).await?;
    Ok(false)
}

// A wake is a scheduling hint after a committed transition. It cannot
// undo a claim or a finish. The original retry covers a missed wake.
pub(super) async fn wake_next(db: &Database, row: &Run) {
    if wake_waiter(db, row).await.is_err() {
        tracing::warn!("Workspace capacity wake deferred");
    }
}

async fn wake_waiter(db: &Database, row: &Run) -> AppResult<()> {
    let jobs = jobs(db);
    let mut waiting = jobs
        .aggregate(ordered(row, eligible(row, true, false, false)))
        .await?;
    if let Some(next) = waiting.next().await.transpose()? {
        let id = next.get_str("candidate").map_err(|_| invalid())?;
        wake(db, id, None).await?;
    }
    Ok(())
}

async fn wake(db: &Database, id: &str, tx: Option<&mut mongodb::ClientSession>) -> AppResult<()> {
    let jobs = jobs(db);
    let wake = jobs.update_one(
        doc!{"_id":id,"phase":"offered","capacity_wait":true,"lease_until":null,"revoked":{"$ne":true}},
        doc!{"$currentDate":{"due_at":true},"$unset":{"capacity_wait":""}},
    );
    if let Some(tx) = tx {
        wake.session(tx).await?;
    } else {
        wake.await?;
    }
    Ok(())
}

async fn wait_for_capacity(
    db: &Database,
    tx: &mut mongodb::ClientSession,
    row: &Run,
    wait: Wait,
    continuing: bool,
) -> AppResult<(Option<Run>, bool)> {
    let mut fields = wait.fields(&row.workspace_id);
    let retry = doc! {"$add":["$$NOW",limits::CAPACITY_WAIT_SECONDS*1000]};
    let due = match wait.until {
        Some(at) => doc! {"$min":[retry,at]},
        None => retry,
    };
    fields.extend(
        doc! {"capacity_wait":wait.reason != capacity::Reason::Root, "lease_until":null,
        "wait_continuation":continuing,"due_at":due},
    );
    jobs(db)
        .update_one(local(row), vec![doc! {"$set":fields}])
        .session(tx)
        .await?;
    Ok((None, false))
}

// Mirror recovery's latest actual admission, ignoring unsuccessful claims.
// This is only an accounting decision. The new claim must still prove the
// checkpoint, share and fence before it can run.
async fn continuing(db: &Database, tx: &mut mongodb::ClientSession, row: &Run) -> AppResult<bool> {
    let prior = db
        .collection::<Document>(COLLECTION_NAME)
        .find_one(doc! {"workspace_id":&row.workspace_id,"item":&row.item,
        "phase":{"$in":["waiting","ended"]},"admitted_at":{"$type":"date"}})
        .sort(doc! {"fence":-1})
        .projection(
            doc! {"user_id":1,"runtime_id":1,"remote_id":1,"generation":1,"agent_id":1,
            "root":1,"sequence":1,"reason":1,"answered":1,"revoked":1},
        )
        .session(tx)
        .await?;
    Ok(prior.is_some_and(|p| {
        p.get_str("user_id").ok() == Some(row.user_id.as_str())
            && p.get_str("runtime_id").ok() == Some(row.runtime_id.as_str())
            && p.get_str("agent_id").ok() == Some(row.agent_id.as_str())
            && p.get_str("remote_id").ok() == Some(row.remote_id.as_str())
            && p.get_str("root").ok() == Some(row.root.as_str())
            && p.get_i64("generation").ok() == Some(row.generation)
            && p.get_i64("sequence").is_ok_and(|s| s < row.sequence)
            && match p.get_str("reason").ok() {
                Some(authorization::WAIT) => {
                    p.get_bool("answered").ok() == Some(true)
                        && p.get_bool("revoked").ok() != Some(true)
                }
                Some(
                    "released" | "lost" | "restart_required" | "finish_unknown" | "finish_refused"
                    | "authority_lost",
                ) => true,
                _ => false,
            }
    }))
}

/// Serialize reservations per owner with the same write used to exclude
/// erasure. Unadmitted reservations hold capacity without billing a start.
pub(super) async fn reserve(db: &Database, row: &Run) -> AppResult<Option<Run>> {
    let (reserved, more) = transaction_service::run_db_only(db, &(db, row), |tx, &(db, row)| {
        Box::pin(reserve_in_session(db, tx, row))
    })
    .await?;
    if more && reserved.is_some() {
        wake_next(db, row).await;
    }
    Ok(reserved)
}

async fn reserve_in_session(
    db: &Database,
    tx: &mut mongodb::ClientSession,
    row: &Run,
) -> AppResult<(Option<Run>, bool)> {
    erasure_admission::fence_in_session(db, &row.user_id, tx).await?;
    let jobs = jobs(db);
    let slots = capacity::slots(db, &row.user_id, Some(&mut *tx)).await?;
    let mut active = db
        .collection::<Document>(COLLECTION_NAME)
        .find(doc! {"user_id":&row.user_id,"active":true})
        .projection(doc! {"admitted_at":1,"continuation":1,"agent_id":1,"workspace_id":1,"root":1})
        .limit(i64::from(slots))
        .session(&mut *tx)
        .await?;
    let mut free = slots;
    let mut pending = 0;
    let mut pending_root = 0;
    let mut busy = false;
    while let Some(r) = active.next(&mut *tx).await.transpose()? {
        free -= 1;
        busy |= r.get_str("agent_id").ok() == Some(row.agent_id.as_str());
        if r.get_datetime("admitted_at").is_err() && r.get_bool("continuation").ok() != Some(true) {
            pending += 1;
            if r.get_str("workspace_id").ok() == Some(row.workspace_id.as_str())
                && r.get_str("root").ok() == Some(row.root.as_str())
            {
                pending_root += 1;
            }
        }
    }
    let continuing = continuing(db, tx, row).await?;
    if free == 0
        || busy
        || jobs
            .count_documents(doc! {"active":true,"workspace_id":&row.workspace_id,"item":&row.item})
            .limit(1)
            .session(&mut *tx)
            .await?
            > 0
    {
        return wait_for_capacity(db, tx, row, Wait::BUSY, continuing).await;
    }
    let windows = Budget::Work
        .windows(db, tx, &row.user_id, Some((&row.workspace_id, &row.root)))
        .await?;
    let starts = windows.owner_available().saturating_sub(pending);
    if !continuing {
        if let Some(wait) = windows.blocked() {
            windows.notify(db, tx).await?;
            return wait_for_capacity(db, tx, row, wait, false).await;
        }
        if starts == 0 || windows.root_available() <= pending_root {
            return wait_for_capacity(db, tx, row, Wait::BUSY, false).await;
        }
        free = free.min(starts);
    }
    if !has_turn(db, tx, row, i64::from(free), continuing, starts == 0).await? {
        return wait_for_capacity(db, tx, row, Wait::BUSY, continuing).await;
    }
    let mut filter = local(row);
    filter.insert("phase", "offered");
    let set = doc! {
        "phase":"claiming","active":true,"continuation":continuing,"local_wait":null,
        "wait_signal":Wait::clear_signal(),"capacity_wait":false,"sent_at":"$$NOW",
        "deadline":{"$add":["$$NOW",i64::from(limits::RUN_MINUTES)*60_000]}
    };
    let reserved = jobs
        .find_one_and_update(filter, vec![doc! {"$set":set}])
        .session(tx)
        .return_document(ReturnDocument::After)
        .await?;
    Ok((reserved, free > 1))
}

pub(super) async fn seal(
    state: &AppState,
    row: &Run,
    purpose: &str,
    body: &impl serde::Serialize,
) -> AppResult<bson::Binary> {
    let bytes = zeroize::Zeroizing::new(serde_json::to_vec(body).map_err(|_| invalid())?);
    let generation = row.generation.to_string();
    let parts = super::super::record::path(purpose, &generation);
    let context =
        crate::crypto::aes::RecordContext::new(COLLECTION_NAME, &row.id, &row.user_id, &parts)?;
    Ok(bson::Binary {
        subtype: bson::spec::BinarySubtype::Generic,
        bytes: state
            .encryption_keys
            .encrypt_record(&bytes, &context)
            .await?,
    })
}

pub(super) async fn open<T: serde::de::DeserializeOwned>(
    state: &AppState,
    row: &Run,
    purpose: &str,
) -> AppResult<T> {
    let generation = row.generation.to_string();
    let parts = super::super::record::path(purpose, &generation);
    let context =
        crate::crypto::aes::RecordContext::new(COLLECTION_NAME, &row.id, &row.user_id, &parts)?;
    let bytes = state
        .encryption_keys
        .decrypt_record(&row.sealed.as_ref().ok_or_else(invalid)?.bytes, &context)
        .await?;
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}
