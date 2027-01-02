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
    let mut filter =
        doc! {"is_active":true,"client_ownership.client_id":{"$eq":client,"$type":"string"}};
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

pub(in crate::services::key_service) async fn creation_time(
    db: &Database,
    tx: &mut ClientSession,
    client: &str,
    user: &str,
    mut floor: DateTime<Utc>,
) -> AppResult<DateTime<Utc>> {
    for (collection, id) in [
        (CLIENTS, client.to_owned()),
        (
            consent_service::REVOCATION_FENCES,
            format!("{user}:{client}"),
        ),
    ] {
        let row = db
            .collection::<Document>(collection)
            .find_one(doc! {"_id":id})
            .projection(doc! {"client_keys_revoked_at":1})
            .session(&mut *tx)
            .await?;
        if let Some(value) = row
            .as_ref()
            .and_then(|row| row.get("client_keys_revoked_at"))
        {
            let at = value.as_datetime().ok_or_else(inconsistent)?;
            let next = at
                .timestamp_millis()
                .checked_add(1)
                .and_then(DateTime::<Utc>::from_timestamp_millis)
                .ok_or_else(inconsistent)?;
            floor = floor.max(next);
        }
    }
    Ok(floor)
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

pub(crate) trait KeyRow {
    fn app_identity(&self) -> AppResult<Option<(&str, &str, &str)>>;
}

impl KeyRow for ApiKey {
    fn app_identity(&self) -> AppResult<Option<(&str, &str, &str)>> {
        Ok(self.client_ownership.as_ref().map(|app| {
            (
                self.id.as_str(),
                self.user_id.as_str(),
                app.client_id.as_str(),
            )
        }))
    }
}

impl KeyRow for Document {
    fn app_identity(&self) -> AppResult<Option<(&str, &str, &str)>> {
        if matches!(self.get("client_ownership"), None | Some(bson::Bson::Null)) {
            return Ok(None);
        }
        Ok(Some((
            self.get_str("_id").map_err(|_| inconsistent())?,
            self.get_str("user_id").map_err(|_| inconsistent())?,
            self.get_document("client_ownership")
                .and_then(|own| own.get_str("client_id"))
                .map_err(|_| inconsistent())?,
        )))
    }
}

pub(crate) async fn allowed(
    db: &Database,
    key: &impl KeyRow,
    tx: Option<&mut ClientSession>,
) -> AppResult<bool> {
    let Some((id, owner, client)) = key.app_identity()? else {
        return Ok(true);
    };
    let query = db.collection::<Document>(API_KEYS);
    let read = query.aggregate(status(vec![
        doc! {"$match":{"_id":id,"user_id":owner,"client_ownership.client_id":client}},
    ]));
    let row = match tx {
        Some(tx) => read.session(&mut *tx).await?.next(tx).await.transpose()?,
        None => read.await?.try_next().await?,
    };
    Ok(row.is_some_and(|r| matches!(r.get_bool("allowed"), Ok(true))))
}

pub(crate) async fn require_current(db: &Database, key: &impl KeyRow) -> AppResult<()> {
    if !allowed(db, key, None).await? {
        return Err(AppError::Unauthorized("Invalid API key".into()));
    }
    Ok(())
}

pub(crate) async fn fence_current(
    db: &Database,
    tx: &mut ClientSession,
    filter: Document,
    update: Document,
) -> AppResult<bool> {
    let Some(key) = db
        .collection::<Document>(API_KEYS)
        .find_one_and_update(filter, update)
        .projection(doc! {"user_id":1, "client_ownership.client_id":1})
        .session(&mut *tx)
        .await?
    else {
        return Ok(false);
    };
    allowed(db, &key, Some(tx)).await
}

pub(crate) async fn retain_current(
    db: &Database,
    keys: &mut Vec<impl KeyRow>,
    tx: Option<&mut ClientSession>,
) -> AppResult<()> {
    let mut ids = Vec::new();
    for key in keys.iter() {
        if let Some((id, _, _)) = key.app_identity()? {
            ids.push(id);
        }
    }
    if ids.is_empty() {
        return Ok(());
    }
    let collection = db.collection::<Document>(API_KEYS);
    let read = collection.aggregate(status(vec![doc! {"$match":{"_id":{"$in":ids}}}]));
    let rows = match tx {
        Some(tx) => {
            let mut cursor = read.session(&mut *tx).await?;
            crate::db::read_documents(&mut cursor, tx).await?
        }
        None => read.await?.try_collect().await?,
    };
    let mut keep = std::collections::HashSet::new();
    for row in &rows {
        if matches!(row.get_bool("allowed"), Ok(true)) {
            keep.insert(row.get_str("_id").map_err(|_| inconsistent())?);
        }
    }
    keys.retain(|k| {
        k.app_identity()
            .is_ok_and(|app| app.is_none_or(|(id, _, _)| keep.contains(id)))
    });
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

pub(crate) async fn active_count(
    db: &Database,
    tx: &mut ClientSession,
    client: &str,
) -> AppResult<u64> {
    let pending = issuance::count(db, tx, client).await?;
    let renewal_floor = bson::DateTime::from_chrono(now() - WINDOW);
    let mut stages = status(vec![
        doc! {"$match":{"is_active":true,"client_ownership.client_id":{"$eq":client,"$type":"string"},
        "$or":[{"expires_at":null},{"expires_at":{"$gte":renewal_floor}}]}},
    ]);
    stages.extend([doc! {"$match":{"allowed":true}}, doc! {"$count":"count"}]);
    let mut cursor = db
        .collection::<Document>(API_KEYS)
        .aggregate(stages)
        .session(&mut *tx)
        .await?;
    Ok(pending
        + crate::services::oauth_broker_service::caller::count(cursor.next(tx).await.transpose()?)?)
}
