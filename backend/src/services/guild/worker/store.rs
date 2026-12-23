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
            index(doc! {"user_id":1,"_id":1}),
            index(doc! {"runtime_id":1,"due_at":1}),
            index(doc! {"user_id":1,"admitted_at":1}),
            index(doc! {"user_id":1,"workspace_id":1,"root":1,"admitted_at":1}),
            index(doc! {"user_id":1,"active":1}),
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
            vec![doc! {"$set":{"lease_until":null,
            "due_at":{"$add":["$$NOW",delay.as_millis().min(i64::MAX as u128) as i64]}}}],
        )
        .await?;
    Ok(())
}

pub(super) async fn end(db: &Database, row: &Run, reason: &str) -> AppResult<()> {
    let set = doc! {"active":false,"phase":"ended","reason":reason,"sealed":null,
    "expires_at":DateTime::from_chrono(Utc::now()+limits::RECEIPT_TTL),"lease_until":null,"due_at":null};
    if !row.has_children && row.round == 0 {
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
                .update_many(doc!{"parent.run":&row.id,"user_id":&row.user_id},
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

pub(super) async fn interrupted(db: &Database, row: &Run) -> AppResult<bool> {
    Ok(jobs(db).find_one(doc!{"workspace_id":&row.workspace_id,"item":&row.item,
        "phase":"ended","admitted_at":{"$type":"date"},
        "reason":{"$in":["lost","turn_lost","released","finish_unknown","finish_refused","authority_lost"]}}).await?.is_some())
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

/// Serialize reservations per owner with the same write used to exclude
/// erasure. Unadmitted reservations hold capacity without billing a start.
pub(super) async fn reserve(db: &Database, row: &Run) -> AppResult<Option<Run>> {
    transaction_service::run_db_only(db, &(db, row), |tx, (db, row)| {
        Box::pin(async move {
            erasure_admission::fence_in_session(db, &row.user_id, tx).await?;
            let now = Utc::now();
            let hour = now
                .with_minute(0)
                .unwrap()
                .with_second(0)
                .unwrap()
                .with_nanosecond(0)
                .unwrap();
            let day = hour.with_hour(0).unwrap();
            let jobs = jobs(db);
            let in_window = |since| {
                doc! {
                    "user_id": &row.user_id,
                    "$or": [
                        {"admitted_at":{"$gte":DateTime::from_chrono(since)}},
                        {"active":true,"admitted_at":null}
                    ]
                }
            };
            let root = doc! {
                "user_id":&row.user_id,"workspace_id":&row.workspace_id,"root":&row.root,
                "$or":[{"admitted_at":{"$type":"date"}},{"active":true}]
            };
            for (filter, max) in [
                (
                    doc! {"active":true,"user_id":&row.user_id},
                    limits::ACTIVE_PER_OWNER,
                ),
                (
                    doc! {"active":true,"agent_id":&row.agent_id},
                    limits::ACTIVE_PER_AGENT,
                ),
                (
                    doc! {"active":true,"workspace_id":&row.workspace_id,"item":&row.item},
                    1,
                ),
                (in_window(hour), limits::STARTS_PER_HOUR),
                (in_window(day), limits::STARTS_PER_DAY),
                (root, limits::STARTS_PER_ROOT),
            ] {
                let count = jobs
                    .count_documents(filter)
                    .limit(u64::from(max))
                    .session(&mut *tx)
                    .await?;
                if count >= u64::from(max) {
                    return Ok(None);
                }
            }
            let mut filter = local(row);
            filter.insert("phase", "offered");
            let set = doc! {
                "phase":"claiming","active":true,"sent_at":"$$NOW",
                "deadline":{"$add":["$$NOW",i64::from(limits::RUN_MINUTES)*60_000]}
            };
            jobs.find_one_and_update(filter, vec![doc! {"$set":set}])
                .session(tx)
                .return_document(ReturnDocument::After)
                .await
                .map_err(Into::into)
        })
    })
    .await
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
