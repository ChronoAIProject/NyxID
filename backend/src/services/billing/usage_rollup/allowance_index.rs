//! Install the owner allowance index independently of listener startup.
use super::METERS;
use crate::errors::{AppError, AppResult};
use crate::services::{
    coordination_service::{LeaseStore, cluster_lease_runtime},
    job_health::mongo::DbJob,
    shutdown::Runtime,
};
use mongodb::{
    Database, IndexModel,
    bson::{Bson, Document, doc},
    options::IndexOptions,
};

pub(crate) const NAME: &str = "usage_rollup_allowance_window";
const LEASE: &str = "billing:usage-rollup-allowance-index";

fn keys() -> Document {
    doc! { "billing_owner_id": 1, "created_at": -1 }
}

/// Keep the owner/time bounds in each branch. With a shared outer AND,
/// MongoDB can scan the entire partial index despite the owner predicate.
pub(crate) fn filter(mut bounds: Document) -> Document {
    let mut exact = bounds.clone();
    exact.insert("funding.allowance_funded_quantity", doc! { "$gt": 0 });
    bounds.insert("funding.allowance_consumptions.0", doc! { "$exists": true });
    doc! { "$or": [exact, bounds] }
}

#[derive(PartialEq, Eq)]
enum Status {
    Missing,
    Building,
    Ready,
}

fn status(indexes: &[Bson]) -> Status {
    for row in indexes.iter().filter_map(Bson::as_document) {
        // includeBuildUUIDs wraps unfinished specs. A name alone is not
        // sufficient to use a hint, or to trust the partial predicate.
        if row.contains_key("buildUUID") {
            if row.get_document("spec").and_then(|s| s.get_str("name")) == Ok(NAME) {
                return Status::Building;
            }
        } else if row.get_str("name") == Ok(NAME)
            && row.get_document("key") == Ok(&keys())
            && row.get_document("partialFilterExpression") == Ok(&filter(Document::new()))
            && !row.get_bool("hidden").unwrap_or(false)
        {
            return Status::Ready;
        }
    }
    Status::Missing
}

async fn inspect(db: &Database) -> AppResult<Status> {
    let result = db
        .run_command(doc! { "listIndexes": METERS, "includeBuildUUIDs": true })
        .await?;
    let indexes = result
        .get_document("cursor")
        .and_then(|cursor| cursor.get_array("firstBatch"))
        .map_err(|_| AppError::Internal("Invalid usage index list".into()))?;
    Ok(status(indexes))
}

pub(crate) async fn ready(db: &Database) -> bool {
    matches!(inspect(db).await, Ok(Status::Ready))
}

async fn attempt(db: &Database, shutdown: &Runtime) -> AppResult<bool> {
    let runtime = cluster_lease_runtime();
    let Some(token) = runtime.acquire_background(db, LEASE, shutdown).await? else {
        return Ok(false);
    };
    let result = runtime
        .run_while_renewed(db, &token, async {
            match inspect(db).await? {
                Status::Ready => return Ok(true),
                Status::Building => return Ok(false),
                Status::Missing => {}
            }
            db.collection::<Document>(METERS)
                .create_index(
                    IndexModel::builder()
                        .keys(keys())
                        .options(
                            IndexOptions::builder()
                                .name(NAME.to_owned())
                                .partial_filter_expression(filter(Document::new()))
                                .build(),
                        )
                        .build(),
                )
                .await?;
            Ok::<_, AppError>(inspect(db).await? == Status::Ready)
        })
        .await;
    LeaseStore::release(db, &token).await?;
    Ok(result.transpose()?.unwrap_or(false))
}

pub(crate) fn start(db: Database, shutdown: &Runtime) -> tokio::task::JoinHandle<()> {
    let stop = shutdown.clone();
    shutdown.spawn_recurring(DbJob::BillingUsage, async move {
        // Drop the wait and lease renewal at drain. MongoDB may finish the
        // build independently. A successor inspects its state before creating.
        tokio::select! {
            biased;
            () = stop.intake_stopped() => {},
            () = async {
                loop {
                    match attempt(&db, &stop).await {
                        Ok(true) => return,
                        Ok(false) => {},
                        Err(_) => tracing::warn!("Usage allowance index deferred for retry"),
                    }
                    tokio::time::sleep(cluster_lease_runtime().renew_interval).await;
                }
            } => {},
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn allowance_build_observes_peer_lease_and_stops_on_drain() {
        let db = crate::test_utils::connect_test_database("usage_index_peer")
            .await
            .unwrap();
        super::super::ensure_indexes(&db).await.unwrap();
        let shutdown = Runtime::default();
        let peer = cluster_lease_runtime()
            .acquire(&db, LEASE)
            .await
            .unwrap()
            .unwrap();
        assert!(!attempt(&db, &shutdown).await.unwrap());
        assert!(!ready(&db).await);
        let task = start(db.clone(), &shutdown);
        shutdown.begin_drain();
        tokio::time::timeout(std::time::Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
        assert!(LeaseStore::release(&db, &peer).await.unwrap());
        assert!(!ready(&db).await);
    }

    #[tokio::test]
    async fn allowance_build_can_retry_after_an_index_error() {
        let db = crate::test_utils::connect_test_database("usage_index_error")
            .await
            .unwrap();
        let shutdown = Runtime::default();
        let meters = db.collection::<Document>(METERS);
        meters
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"other":1})
                    .options(IndexOptions::builder().name(NAME.to_owned()).build())
                    .build(),
            )
            .await
            .unwrap();
        assert!(attempt(&db, &shutdown).await.is_err());
        assert!(!ready(&db).await);
        meters.drop_index(NAME).await.unwrap();
        assert!(attempt(&db, &shutdown).await.unwrap());
        assert!(ready(&db).await);
    }

    #[test]
    fn unfinished_or_different_partial_index_cannot_enable_owner_reads() {
        let spec = doc! { "name": NAME, "key": keys(), "partialFilterExpression": filter(Document::new()) };
        assert!(status(&[doc! {"spec":&spec, "buildUUID":"pending"}.into()]) == Status::Building);
        assert!(status(&[doc! {"name":NAME,"key":keys()}.into()]) == Status::Missing);
        assert!(status(&[spec.into()]) == Status::Ready);
    }
}
