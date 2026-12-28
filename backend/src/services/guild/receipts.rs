use std::{collections::HashMap, time::Duration};

use chrono::Utc;
use mongodb::{
    Collection, Database, IndexModel, bson::doc, error::ErrorKind, options::IndexOptions,
};

use crate::{
    errors::{AppError, AppResult},
    models::guild_event::{COLLECTION_NAME, Identity, Receipt},
    services::transaction_service,
};

use super::{limits::RECEIPT_TTL, routing::Effect};

pub(crate) async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    let unique = |keys| {
        IndexModel::builder()
            .keys(keys)
            .options(IndexOptions::builder().unique(true).build())
            .build()
    };
    db.collection::<Receipt>(COLLECTION_NAME)
        .create_indexes([
            unique(doc! { "event_id": 1 }),
            IndexModel::builder()
                .keys(doc! {"runtime_id":1,"workspace_id":1,"ask_id":1,"sequence":1})
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(doc! {"ask_id":{"$type":"string"}})
                        .build(),
                )
                .build(),
            IndexModel::builder()
                .keys(doc! {"runtime_id":1,"workspace_id":1,"route.item":1,"sequence":1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"workspace_id":1,"route.run":1,"route.lost":1})
                .build(),
            unique(doc! { "runtime_id": 1, "workspace_id": 1, "sequence": 1 }),
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(IndexOptions::builder().expire_after(Duration::ZERO).build())
                .build(),
        ])
        .await?;
    Ok(())
}

struct Batch {
    collection: Collection<Receipt>,
    rows: Vec<Receipt>,
    db: Database,
    effects: Vec<Effect>,
}

/// Only a definite write race can restart the body. The transaction helper
/// retries an uncertain commit on the same session.
fn raced(error: &AppError) -> bool {
    let AppError::DatabaseError(error) = error else {
        return false;
    };
    error.contains_label("TransientTransactionError")
        || matches!(error.kind.as_ref(), ErrorKind::InsertMany(failure)
            if failure.write_errors.as_ref().is_some_and(|errors|
                !errors.is_empty() && errors.iter().all(|e| e.code == 11000)))
}

pub(super) async fn store(db: &Database, events: Vec<(Identity, Effect)>) -> AppResult<()> {
    let now = Utc::now();
    let (rows, effects) = events
        .into_iter()
        .map(|(identity, mut effect)| {
            (
                Receipt {
                    id: uuid::Uuid::new_v4().to_string(),
                    identity,
                    ask_id: effect.ask.as_ref().map(|ask| ask.id.to_string()),
                    route: effect.route.take(),
                    comment_item: effect.comment_item.take(),
                    received_at: now,
                    expires_at: now + RECEIPT_TTL,
                },
                effect,
            )
        })
        .unzip();
    let batch = Batch {
        collection: db.collection(COLLECTION_NAME),
        db: db.clone(),
        rows,
        effects,
    };
    transaction_service::run_journaled(
        db,
        &batch,
        |session, batch| {
            Box::pin(async move {
                let first = &batch.rows[0].identity;
                let mut pending: HashMap<_, _> = batch
                    .rows
                    .iter()
                    .map(|row| (row.identity.event_id.as_str(), row))
                    .collect();
                let positions: Vec<_> =
                    batch.rows.iter().map(|row| row.identity.sequence).collect();
                let filter = doc! { "$or": [
                    { "event_id": { "$in": pending.keys().copied().collect::<Vec<_>>() } },
                    { "runtime_id": &first.runtime_id, "workspace_id": &first.workspace_id,
                      "sequence": { "$in": positions } }
                ] };
                let mut cursor = batch.collection.find(filter).session(&mut *session).await?;
                while let Some(row) = cursor.next(&mut *session).await.transpose()? {
                    if pending
                        .remove(row.identity.event_id.as_str())
                        .is_none_or(|new| new.identity != row.identity)
                    {
                        return Err(AppError::BadRequest(
                            "Inconsistent workspace event identity".into(),
                        ));
                    }
                }
                if !pending.is_empty() {
                    let new = batch
                        .rows
                        .iter()
                        .filter(|row| pending.contains_key(row.identity.event_id.as_str()));
                    batch
                        .collection
                        .insert_many(new)
                        .session(&mut *session)
                        .await?;
                    let mut refresh = false;
                    for (row, effect) in batch.rows.iter().zip(&batch.effects) {
                        if pending.contains_key(row.identity.event_id.as_str()) {
                            refresh |= effect.refresh;
                            effect.project(&batch.db, session, row).await?;
                        }
                    }
                    if refresh {
                        super::sync::workspace_changed(
                            &batch.db,
                            session,
                            &first.runtime_id,
                            &first.workspace_id,
                        )
                        .await?;
                    }
                }
                Ok(())
            })
        },
        raced,
    )
    .await
}
