//! A withdrawal changes one authority row, independent of the number of keys.
//! The worker can restart anywhere. Its cursor is never evidence of authority.
use super::*;
use mongodb::bson::Document;

/// Issuance writes the same client and consent as withdrawal. Include even
/// an issuer whose clock was ahead, using the newest indexed live key.
pub(crate) async fn cutoff(
    db: &Database,
    tx: &mut ClientSession,
    client: &str,
    user: Option<&str>,
) -> AppResult<bson::DateTime> {
    let mut filter = doc! {"is_active":true,"client_ownership.client_id":client};
    if let Some(user) = user {
        filter.insert("user_id", user);
    }
    let latest = db
        .collection::<Document>(API_KEYS)
        .find_one(filter)
        .sort(doc! {"created_at":-1})
        .projection(doc! {"created_at":1})
        .session(tx)
        .await?;
    let now = bson::DateTime::now();
    match latest {
        Some(row) => Ok(now.max(*row.get_datetime("created_at").map_err(|_| inconsistent())?)),
        None => Ok(now),
    }
}

/// Join by primary key in a single read. A regrant replaces the consent,
/// but never the person's revocation fence. Missing apps fail closed too.
/// Keep the projection small even for the inventory and cleanup queries.
fn status(mut stages: Vec<Document>) -> Vec<Document> {
    stages.extend([
        doc! {"$project":{"created_at":1,"user_id":1,"app":"$client_ownership.client_id",
            "pair":{"$concat":["$user_id",":","$client_ownership.client_id"]}}},
        doc! {"$lookup":{"from":CLIENTS,"localField":"app","foreignField":"_id",
            "pipeline":[{"$project":{"is_active":1,"client_keys_revoked_at":1}}],"as":"client"}},
        doc! {"$lookup":{"from":consent_service::REVOCATION_FENCES,"localField":"pair","foreignField":"_id",
            "pipeline":[{"$project":{"client_keys_revoked_at":1}}],"as":"withdrawal"}},
        doc! {"$lookup":{"from":USERS,"localField":"user_id","foreignField":"_id",
            "pipeline":[{"$match":{"platform_personal_deleting":{"$ne":true}}},{"$project":{"_id":1}}],"as":"owner"}},
        doc! {"$project":{"allowed":{"$and":[
            {"$eq":[{"$first":"$client.is_active"},true]},
            {"$eq":[{"$size":"$owner"},1]},
            {"$gt":["$created_at",{"$ifNull":[{"$first":"$client.client_keys_revoked_at"},null]}]},
            {"$gt":["$created_at",{"$ifNull":[{"$first":"$withdrawal.client_keys_revoked_at"},null]}]},
        ]}}},
    ]);
    stages
}

pub(crate) async fn allowed(
    db: &Database,
    key: &ApiKey,
    tx: Option<&mut ClientSession>,
) -> AppResult<bool> {
    let Some(own) = &key.client_ownership else {
        return Ok(true);
    };
    let query = db.collection::<Document>(API_KEYS);
    let read = query.aggregate(status(vec![
        doc! {"$match":{"_id":&key.id,"user_id":&key.user_id,
        "client_ownership.client_id":&own.client_id}},
    ]));
    let row = match tx {
        Some(tx) => read.session(&mut *tx).await?.next(tx).await.transpose()?,
        None => read.await?.try_next().await?,
    };
    Ok(row.is_some_and(|r| matches!(r.get_bool("allowed"), Ok(true))))
}

pub(crate) async fn require_current(db: &Database, key: &ApiKey) -> AppResult<()> {
    if !allowed(db, key, None).await? {
        return Err(AppError::Unauthorized("Invalid API key".into()));
    }
    Ok(())
}

pub(in crate::services::key_service) async fn retain_current(
    db: &Database,
    keys: &mut Vec<ApiKey>,
) -> AppResult<()> {
    let ids: Vec<_> = keys
        .iter()
        .filter(|k| k.client_ownership.is_some())
        .map(|k| &k.id)
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let mut rows = db
        .collection::<Document>(API_KEYS)
        .aggregate(status(vec![doc! {"$match":{"_id":{"$in":ids}}}]))
        .await?;
    let mut keep = std::collections::HashSet::new();
    while let Some(row) = rows.try_next().await? {
        if matches!(row.get_bool("allowed"), Ok(true)) {
            keep.insert(row.get_str("_id").map_err(|_| inconsistent())?.to_owned());
        }
    }
    keys.retain(|k| k.client_ownership.is_none() || keep.contains(&k.id));
    Ok(())
}

/// Make rotation and first use conflict with both forms of withdrawal.
pub(in crate::services::key_service) async fn fence_use(
    db: &Database,
    key: &ApiKey,
    tx: &mut ClientSession,
) -> AppResult<()> {
    let app = ownership(key)?;
    let nonce = Uuid::new_v4().to_string();
    if !allowed(db, key, Some(&mut *tx)).await?
        || db
            .collection::<Document>(CLIENTS)
            .update_one(
                doc! {"_id":&app.client_id,"is_active":true},
                doc! {"$set":{"oauth_issuance_fence":&nonce}},
            )
            .session(&mut *tx)
            .await?
            .matched_count
            != 1
        || db
            .collection::<Document>(CONSENTS)
            .update_one(
                doc! {"user_id":&key.user_id,"client_id":&app.client_id},
                doc! {"$set":{"issuance_fence":nonce}},
            )
            .session(tx)
            .await?
            .matched_count
            != 1
    {
        return Err(AppError::Unauthorized("Invalid API key".into()));
    }
    Ok(())
}

const PAGE: i64 = 64;

pub(crate) async fn clean_withdrawn(db: &Database, after: &mut String) -> AppResult<()> {
    let mut rows = db.collection::<Document>(API_KEYS).aggregate(status(vec![
        doc! {"$match":{"_id":{"$gt":after.as_str()},"is_active":true,"client_ownership.client_id":{"$type":"string"}}},
        doc! {"$sort":{"_id":1}},
        doc! {"$limit":PAGE},
    ])).await?;
    let mut count = 0;
    while let Some(row) = rows.try_next().await? {
        count += 1;
        let id = row.get_str("_id").map_err(|_| inconsistent())?;
        // Advance even on a failed transaction so one bad row cannot starve
        // the rest of the page. The next pass picks it up again.
        id.clone_into(after);
        if row.get_bool("allowed").map_err(|_| inconsistent())? {
            continue;
        }
        transaction_service::run_db_only(db, &(db, id), |tx, (db, id)| {
            Box::pin(async move {
                if let Some(key) = db
                    .collection::<ApiKey>(API_KEYS)
                    .find_one(doc! {"_id":*id,"is_active":true})
                    .session(&mut *tx)
                    .await?
                    && key.client_ownership.is_some()
                    && !allowed(db, &key, Some(&mut *tx)).await?
                {
                    // Every related key is independently refused. Don't walk
                    // the lineage or put an entire family in this transaction.
                    deactivate_related(db, &key.user_id, &key.id, tx).await?;
                    record_end(db, &key, false, bson::DateTime::now(), tx).await?;
                }
                Ok(())
            })
        })
        .await?;
    }
    if count < PAGE {
        after.clear();
    }
    Ok(())
}
