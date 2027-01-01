use super::*;

pub(crate) async fn first_use(db: &Database, observed: &ApiKey) -> AppResult<()> {
    transaction_service::run_db_only(db, &(db, observed), |tx, (db, observed)| {
        Box::pin(async move {
            let denied = || AppError::Unauthorized("Invalid API key".into());
            let at = now();
            let current = latest(db, tx, &ownership(observed)?.slot)
                .await?
                .ok_or_else(denied)?;
            if current.id != observed.id
                || !current.is_active
                || current.expires_at.is_none_or(|t| t <= at)
            {
                return Err(denied());
            }
            let app = ownership(&current)?;
            if app.confirmed_at.is_some() {
                return Ok(());
            }
            // This is a use of an already issued key. The switch gates issuance.
            // Serialize with withdrawal even if no predecessor exists.
            let result = db
                .collection::<Consent>(CONSENTS)
                .update_one(
                    doc! {"user_id":&current.user_id,"client_id":&app.client_id},
                    doc! {"$set":{"issuance_fence":Uuid::new_v4().to_string()}},
                )
                .session(&mut *tx)
                .await?;
            if result.matched_count != 1 {
                return Err(denied());
            }
            confirm_use(db, tx, &current, at).await
        })
    })
    .await
}

/// Using a key to renew it also makes it the winner of its own slot.
/// The caller has already serialized with withdrawal in this transaction.
pub(super) async fn confirm_use(
    db: &Database,
    tx: &mut ClientSession,
    key: &ApiKey,
    at: DateTime<Utc>,
) -> AppResult<()> {
    let app = ownership(key)?;
    if app.confirmed_at.is_some() {
        return Ok(());
    }
    confirm(db, tx, key, at).await?;
    if let Some(id) = &app.predecessor_id {
        let old = predecessor(db, tx, key, id).await?;
        if old.is_active {
            let grace = at + Duration::minutes(10);
            let deadline =
                bson::DateTime::from_chrono(old.expires_at.map_or(grace, |t| t.min(grace)));
            let changed = key_mutations::update_one(
                db,
                doc! {"_id":id,"is_active":true},
                doc! {"$set":{"expires_at":deadline, "client_ownership.retire_at":deadline}},
                Some(&mut *tx),
            )
            .await?;
            if changed.matched_count != 1 {
                return Err(inconsistent());
            }
        }
    }
    audit(db, tx, key, "client_key_first_used", None).await
}

/// Expiry itself is enforced by credential validation. Sleeping keys have
/// no retirement date and stay out of the partial index even after expiry.
pub(crate) async fn expire_overlaps(db: &Database) -> AppResult<()> {
    let due = doc! {
        "is_active":true,
        "client_ownership.retire_at":{"$type":"date", "$lte":bson::DateTime::now()},
    };
    let mut cursor = db
        .collection::<bson::Document>(API_KEYS)
        .find(due.clone())
        .sort(doc! {"client_ownership.retire_at":1})
        .projection(doc! {"_id":1})
        .limit(64)
        .await?;
    while let Some(row) = cursor.try_next().await? {
        let mut filter = due.clone();
        filter.insert("_id", row.get_str("_id").map_err(|_| inconsistent())?);
        transaction_service::run_db_only(db, &(db, filter), |tx, (db, filter)| {
            Box::pin(async move {
                if let Some(key) = db
                    .collection::<ApiKey>(API_KEYS)
                    .find_one(filter.clone())
                    .session(&mut *tx)
                    .await?
                {
                    end(db, tx, &key).await?;
                }
                Ok(())
            })
        })
        .await?;
    }
    Ok(())
}

/// The caller owns the revocation transaction. The active set shrinks on
/// each pass, including when ending a key also retires a pending attempt.
pub(crate) async fn withdraw(
    db: &Database,
    tx: &mut ClientSession,
    user: Option<&str>,
    client: Option<&str>,
) -> AppResult<()> {
    if user.is_none() && client.is_none() {
        return Err(inconsistent());
    }
    let mut filter = doc! {"is_active":true,"client_ownership.client_id":{"$type":"string"}};
    if let Some(id) = client {
        filter.insert("client_ownership.client_id", id);
    }
    if let Some(id) = user {
        filter.insert("user_id", id);
    }
    while let Some(key) = db
        .collection::<ApiKey>(API_KEYS)
        .find_one(filter.clone())
        .session(&mut *tx)
        .await?
    {
        if ownership(&key)?.ended_at.is_some() {
            return Err(inconsistent());
        }
        end(db, tx, &key).await?;
    }
    Ok(())
}
