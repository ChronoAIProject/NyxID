//! Indexes installed independently of listener startup.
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

use crate::services::billing::{recovery_indexes, usage_rollup::allowance_index};

#[derive(Clone, Copy)]
pub(crate) struct Index {
    pub name: &'static str,
    pub collection: &'static str,
    pub lease: &'static str,
    pub job: DbJob,
    pub keys: fn() -> Document,
    pub partial: fn() -> Document,
}

pub(crate) const PRE_CHAIN: Index = Index {
    name: "audit_log_pre_chain",
    collection: crate::models::audit_log::COLLECTION_NAME,
    lease: "audit:pre-chain-index",
    job: DbJob::ChainVerify,
    keys: || doc! {"seq": -1},
    partial: || doc! {"seq": null},
};

const LEDGER_ANCHOR: Index = Index {
    name: "audit_log_ledger_anchor",
    collection: crate::models::audit_log::COLLECTION_NAME,
    lease: "audit:ledger-anchor-index",
    job: DbJob::ChainVerify,
    keys: || doc! {"event_type":1,"seq":-1},
    partial: || {
        doc! {"event_type":crate::services::billing::ledger::HEAD_ANCHOR_EVENT_TYPE,
        "seq":{"$exists":true}}
    },
};

const INDEXES: &[Index] = &[
    LEDGER_ANCHOR,
    PRE_CHAIN,
    allowance_index::INDEX,
    recovery_indexes::PUSH,
    recovery_indexes::TERMINAL,
    recovery_indexes::GRANT_LOCKS,
    recovery_indexes::PERIOD_LOCKS,
    recovery_indexes::GRANT_LEDGER,
    recovery_indexes::STRIPE_VERIFICATION,
    recovery_indexes::STRIPE_PENDING,
    recovery_indexes::STRIPE_RECENT,
];

pub(crate) fn start(db: Database, shutdown: &Runtime) {
    for index in INDEXES {
        index.start(db.clone(), shutdown);
    }
}

#[derive(PartialEq, Eq)]
enum Status {
    Missing,
    Building,
    Ready,
}

impl Index {
    fn status(self, indexes: &[Bson]) -> Status {
        for row in indexes.iter().filter_map(Bson::as_document) {
            // includeBuildUUIDs wraps unfinished specs. A name alone is not
            // sufficient to use a hint, or to trust the partial predicate.
            if row.contains_key("buildUUID") {
                if row.get_document("spec").and_then(|s| s.get_str("name")) == Ok(self.name) {
                    return Status::Building;
                }
            } else if row.get_str("name") == Ok(self.name)
                && row
                    .get_document("key")
                    .is_ok_and(|key| key.iter().eq((self.keys)().iter()))
                && row.get_document("partialFilterExpression") == Ok(&(self.partial)())
                && !row.get_bool("hidden").unwrap_or(false)
            {
                return Status::Ready;
            }
        }
        Status::Missing
    }

    async fn inspect(self, db: &Database) -> AppResult<Status> {
        let result = db
            .run_command(doc! { "listIndexes": self.collection, "includeBuildUUIDs": true })
            .await?;
        let indexes = result
            .get_document("cursor")
            .and_then(|cursor| cursor.get_array("firstBatch"))
            .map_err(|_| AppError::Internal("Invalid index list".into()))?;
        Ok(self.status(indexes))
    }

    pub(crate) async fn ready(self, db: &Database) -> bool {
        matches!(self.inspect(db).await, Ok(Status::Ready))
    }

    async fn attempt(self, db: &Database, shutdown: &Runtime) -> AppResult<bool> {
        let runtime = cluster_lease_runtime();
        let Some(token) = runtime.acquire_background(db, self.lease, shutdown).await? else {
            return Ok(false);
        };
        let result = runtime
            .run_while_renewed(db, &token, async {
                match self.inspect(db).await? {
                    Status::Ready => return Ok(true),
                    Status::Building => return Ok(false),
                    Status::Missing => {}
                }
                db.collection::<Document>(self.collection)
                    .create_index(
                        IndexModel::builder()
                            .keys((self.keys)())
                            .options(
                                IndexOptions::builder()
                                    .name(self.name.to_owned())
                                    .partial_filter_expression((self.partial)())
                                    .build(),
                            )
                            .build(),
                    )
                    .await?;
                Ok::<_, AppError>(self.inspect(db).await? == Status::Ready)
            })
            .await;
        LeaseStore::release(db, &token).await?;
        Ok(result.transpose()?.unwrap_or(false))
    }

    pub(crate) fn start(self, db: Database, shutdown: &Runtime) -> tokio::task::JoinHandle<()> {
        let stop = shutdown.clone();
        shutdown.spawn_recurring(self.job, async move {
            // Drop the wait and lease renewal at drain. MongoDB may finish the
            // build independently. A successor inspects its state before creating.
            tokio::select! {
                biased;
                () = stop.intake_stopped() => {},
                () = async {
                    loop {
                        match self.attempt(&db, &stop).await {
                            Ok(true) => return,
                            Ok(false) => {},
                            Err(_) => tracing::warn!(index = self.name, "Index build deferred for retry"),
                        }
                        tokio::time::sleep(cluster_lease_runtime().renew_interval).await;
                    }
                } => {},
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::usage_meter::COLLECTION_NAME as METERS;
    use allowance_index::{INDEX, NAME};

    #[tokio::test]
    async fn background_list_installs_only_after_start() {
        let db = crate::test_utils::connect_transaction_test_database("background_indexes").await;
        Box::pin(crate::db::ensure_indexes(&db)).await.unwrap();
        for index in INDEXES {
            assert!(!index.ready(&db).await);
        }
        let shutdown = Runtime::default();
        start(db.clone(), &shutdown);
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            for index in INDEXES {
                while !index.ready(&db).await {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
        })
        .await
        .unwrap();
        shutdown.begin_drain();
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn allowance_build_observes_peer_lease_and_stops_on_drain() {
        let db = crate::test_utils::connect_test_database("usage_index_peer")
            .await
            .unwrap();
        crate::services::billing::usage_rollup::ensure_indexes(&db)
            .await
            .unwrap();
        let shutdown = Runtime::default();
        let peer = cluster_lease_runtime()
            .acquire(&db, INDEX.lease)
            .await
            .unwrap()
            .unwrap();
        assert!(!INDEX.attempt(&db, &shutdown).await.unwrap());
        assert!(!INDEX.ready(&db).await);
        let task = INDEX.start(db.clone(), &shutdown);
        shutdown.begin_drain();
        tokio::time::timeout(std::time::Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
        assert!(LeaseStore::release(&db, &peer).await.unwrap());
        assert!(!INDEX.ready(&db).await);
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
        assert!(INDEX.attempt(&db, &shutdown).await.is_err());
        assert!(!INDEX.ready(&db).await);
        meters.drop_index(NAME).await.unwrap();
        assert!(INDEX.attempt(&db, &shutdown).await.unwrap());
        assert!(INDEX.ready(&db).await);
    }

    #[test]
    fn unfinished_or_different_partial_index_cannot_enable_owner_reads() {
        let spec = doc! { "name": NAME, "key": (INDEX.keys)(), "partialFilterExpression": (INDEX.partial)() };
        assert!(
            INDEX.status(&[doc! {"spec":&spec, "buildUUID":"pending"}.into()]) == Status::Building
        );
        assert!(INDEX.status(&[doc! {"name":NAME,"key":(INDEX.keys)()}.into()]) == Status::Missing);
        assert!(INDEX.status(&[spec.into()]) == Status::Ready);
    }
}

#[cfg(test)]
mod maintenance_tests;
