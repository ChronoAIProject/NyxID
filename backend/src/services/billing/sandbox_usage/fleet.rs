use mongodb::{
    ClientSession, Database,
    bson::{DateTime, Document, doc},
};

use crate::{
    db::SCHEMA_MIGRATIONS,
    errors::{AppError, AppResult},
    services::{security_readiness_service, transaction_service::durable_database},
};

pub(crate) const CAPABILITY: &str = "billing:sandbox-raw-finance-v5";
pub(in crate::services::billing) const FINANCIAL_FLOOR: &str = "sandbox_raw_financial_protocol_v3";

pub(in crate::services::billing) async fn require_raw_financial_fleet(
    db: &Database,
) -> AppResult<()> {
    let report = security_readiness_service::report(&durable_database(db), CAPABILITY).await?;
    require_open(&report)
}

pub(in crate::services::billing) async fn require_raw_financial_fleet_in_session(
    db: &Database,
    session: &mut ClientSession,
) -> AppResult<()> {
    require_open(&security_readiness_service::sandbox_finance_report_in_session(db, session).await?)
}

fn require_open(report: &security_readiness_service::Readiness) -> AppResult<()> {
    if report.raw_finance_ready() {
        Ok(())
    } else {
        Err(AppError::SecurityReadinessUnavailable)
    }
}

pub(in crate::services::billing) async fn record_raw_financial_floor_in_session(
    db: &Database,
    session: &mut ClientSession,
) -> AppResult<()> {
    db.collection::<Document>(SCHEMA_MIGRATIONS)
        .update_one(
            doc! { "_id": FINANCIAL_FLOOR },
            doc! { "$setOnInsert": { "created_at": DateTime::now() } },
        )
        .upsert(true)
        .session(session)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        services::{
            node_owner_service::ReplicaIdentity,
            security_readiness_service::{RolloutConfig, Runtime, TEST_REPORT_RUNTIME, observe},
            transaction_service::{begin_journaled, commit},
        },
        test_utils::connect_transaction_test_database,
    };

    #[tokio::test]
    async fn fleet_checks_read_activation_and_membership_in_the_writers_session() {
        use crate::models::{security_capability_activation, security_replica};
        let db = connect_transaction_test_database("sandbox_fleet_tx").await;
        security_readiness_service::ready_test_replica(&db).await;
        security_readiness_service::stop_test_replica(&db).await;
        for (collection, filter) in [
            (
                security_capability_activation::COLLECTION_NAME,
                doc! {"capability":CAPABILITY},
            ),
            (
                security_replica::COLLECTION_NAME,
                doc! {"_id":"test-process"},
            ),
        ] {
            let mut tx = begin_journaled(&db).await.unwrap();
            let removed = db
                .collection::<Document>(collection)
                .delete_one(filter)
                .session(&mut tx)
                .await
                .unwrap();
            assert_eq!(removed.deleted_count, 1);
            assert_eq!(
                security_readiness_service::sandbox_finance_activated_in_session(&db, &mut tx)
                    .await
                    .unwrap(),
                collection == security_replica::COLLECTION_NAME
            );
            assert!(matches!(
                require_raw_financial_fleet_in_session(&db, &mut tx).await,
                Err(AppError::SecurityReadinessUnavailable)
            ));
            tx.abort_transaction().await.unwrap();
            require_raw_financial_fleet(&db).await.unwrap();
        }
        db.drop().await.unwrap();
    }

    /// Two v5 servers that declare nothing, and an old one that is not stored yet.
    async fn undeclared_fleet(db: &Database) -> (Runtime, mongodb::Collection<Document>, Document) {
        use crate::models::security_replica;
        security_readiness_service::ready_test_replica(db).await;
        security_readiness_service::stop_test_replica(db).await;
        let replicas = db.collection::<Document>(security_replica::COLLECTION_NAME);
        replicas.delete_many(doc! {}).await.unwrap();
        let config = RolloutConfig::default();
        let [local, peer] = ["server-a", "server-b"].map(|name| ReplicaIdentity {
            instance_name: name.into(),
            generation_id: name.into(),
            internal_base_url: "http://127.0.0.1:3002".into(),
        });
        observe(db, &local, &config, false).await.unwrap();
        observe(db, &peer, &config, false).await.unwrap();
        let mut old = replicas
            .find_one(doc! {"_id":"server-b"})
            .await
            .unwrap()
            .unwrap();
        old.insert("_id", "server-old");
        old.insert("generation_id", "server-old");
        old.insert("instance_name", "server-old");
        old.insert("capabilities", vec!["billing:sandbox-raw-finance-v4"]);
        (Runtime::new(local, config, false), replicas, old)
    }

    /// The check is the writer's first read and fixes its view of the fleet.
    #[tokio::test]
    async fn an_old_server_stops_every_writer_that_starts_after_it_appears() {
        let db = connect_transaction_test_database("sandbox_fleet_joins").await;
        let (local, replicas, old) = undeclared_fleet(&db).await;
        TEST_REPORT_RUNTIME
            .scope(local, async {
                require_raw_financial_fleet(&db).await.unwrap();
                let mut checked = begin_journaled(&db).await.unwrap();
                require_raw_financial_fleet_in_session(&db, &mut checked)
                    .await
                    .unwrap();
                let mut unchecked = begin_journaled(&db).await.unwrap();
                replicas.insert_one(&old).await.unwrap();

                require_raw_financial_fleet_in_session(&db, &mut checked)
                    .await
                    .unwrap();
                checked.abort_transaction().await.unwrap();
                assert!(matches!(
                    require_raw_financial_fleet_in_session(&db, &mut unchecked).await,
                    Err(AppError::SecurityReadinessUnavailable)
                ));
                unchecked.abort_transaction().await.unwrap();
                assert!(matches!(
                    require_raw_financial_fleet(&db).await,
                    Err(AppError::SecurityReadinessUnavailable)
                ));

                replicas
                    .delete_one(doc! {"_id":"server-old"})
                    .await
                    .unwrap();
                require_raw_financial_fleet(&db).await.unwrap();
            })
            .await;
        db.drop().await.unwrap();
    }

    /// Without a declaration, observation cannot tell a silent server from a
    /// stopped one. The deployment check before debit covers that case.
    #[tokio::test]
    async fn a_running_old_server_counts_only_while_it_writes_its_heartbeat() {
        let db = connect_transaction_test_database("sandbox_fleet_silent").await;
        let (local, replicas, mut old) = undeclared_fleet(&db).await;
        TEST_REPORT_RUNTIME
            .scope(local, async {
                for (age, open) in [(0, false), (46, true), (0, false)] {
                    let observed = chrono::Utc::now() - chrono::Duration::seconds(age);
                    old.insert("observed_at", DateTime::from_chrono(observed));
                    replicas
                        .replace_one(doc! {"_id":"server-old"}, &old)
                        .upsert(true)
                        .await
                        .unwrap();
                    let result = require_raw_financial_fleet(&db).await;
                    assert_eq!(result.is_ok(), open, "{age}: {result:?}");
                }
            })
            .await;
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn raw_financial_floor_is_atomic_permanent_and_idempotent() {
        let db = connect_transaction_test_database("raw_financial_floor").await;
        let floors = durable_database(&db).collection::<Document>(SCHEMA_MIGRATIONS);
        let filter = doc! { "_id": FINANCIAL_FLOOR };
        let mut transaction = begin_journaled(&db).await.unwrap();
        record_raw_financial_floor_in_session(&db, &mut transaction)
            .await
            .unwrap();
        assert!(floors.find_one(filter.clone()).await.unwrap().is_none());
        transaction.abort_transaction().await.unwrap();
        assert!(floors.find_one(filter.clone()).await.unwrap().is_none());

        let mut committed = None;
        for _ in 0..2 {
            let mut transaction = begin_journaled(&db).await.unwrap();
            record_raw_financial_floor_in_session(&db, &mut transaction)
                .await
                .unwrap();
            commit(&mut transaction).await.unwrap();
            let floor = floors.find_one(filter.clone()).await.unwrap().unwrap();
            assert!(floor.get_datetime("created_at").is_ok());
            if let Some(previous) = committed.replace(floor.clone()) {
                assert_eq!(previous, floor);
            }
        }
        assert_eq!(floors.count_documents(filter).await.unwrap(), 1);
        db.drop().await.unwrap();
    }
}
