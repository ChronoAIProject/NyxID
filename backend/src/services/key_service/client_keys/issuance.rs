//! Count an admitted issue until its transaction replaces the marker with a
//! key or returns a refusal. A crashed request leaves a conservative count
//! until the coordination TTL removes it. A missing marker prevents commit.
use super::*;
use crate::models::coordination::{REPLAY_COLLECTION_NAME, ReplayRecord};

fn namespace(client: &str) -> String {
    format!("client-key-issue:{}", hash_token(client))
}

pub(super) async fn count(db: &Database, tx: &mut ClientSession, client: &str) -> AppResult<u64> {
    Ok(db
        .collection::<ReplayRecord>(REPLAY_COLLECTION_NAME)
        .count_documents(doc! {"namespace":namespace(client)})
        .session(tx)
        .await?)
}

pub(super) async fn run<C: Sync, R: Send + 'static>(
    db: &Database,
    client: &str,
    context: &C,
    apply: impl Send
    + Sync
    + for<'a> Fn(&'a mut ClientSession, &'a C) -> futures::future::BoxFuture<'a, AppResult<R>>,
) -> AppResult<R> {
    let at = now();
    let id = Uuid::new_v4().to_string();
    let marker = ReplayRecord {
        id: id.clone(),
        namespace: namespace(client),
        key_hash: hash_token(&id),
        claim_id: id.clone(),
        created_at: at,
        expires_at: at + Duration::minutes(5),
    };
    let durable = transaction_service::durable_database(db);
    let rows = durable.collection::<ReplayRecord>(REPLAY_COLLECTION_NAME);
    rows.insert_one(marker).await?;
    let result = transaction_service::run_db_only(
        &durable,
        &(&rows, &id, context, &apply),
        |tx, &(rows, id, ctx, apply)| {
            Box::pin(async move {
                if rows
                    .delete_one(doc! {"_id":id,"expires_at":{"$gt":bson::DateTime::now()}})
                    .session(&mut *tx)
                    .await?
                    .deleted_count
                    != 1
                {
                    return Err(inconsistent());
                }
                apply(tx, ctx).await
            })
        },
    )
    .await;
    if result.is_err() {
        // If commit was indeterminate, this write serializes with it too.
        let _ = rows.delete_one(doc! {"_id":id}).await;
    }
    result
}
