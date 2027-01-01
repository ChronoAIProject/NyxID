use mongodb::{
    ClientSession, Database,
    bson::{DateTime, Document, doc},
};

use crate::{
    db::SCHEMA_MIGRATIONS,
    errors::{AppError, AppResult},
    services::{security_readiness_service, transaction_service::durable_database},
};

pub(crate) const CAPABILITY: &str = "billing:sandbox-raw-finance-v4";
pub(in crate::services::billing) const FINANCIAL_FLOOR: &str = "sandbox_raw_financial_protocol_v3";

pub(in crate::services::billing) async fn require_raw_financial_fleet(
    db: &Database,
) -> AppResult<()> {
    let report = security_readiness_service::report(&durable_database(db), CAPABILITY).await?;
    require_activated(report)
}

pub(in crate::services::billing) async fn require_raw_financial_fleet_in_session(
    db: &Database,
    session: &mut ClientSession,
) -> AppResult<()> {
    require_activated(
        security_readiness_service::sandbox_finance_report_in_session(db, session).await?,
    )
}

fn require_activated(report: security_readiness_service::Readiness) -> AppResult<()> {
    if report.ready && report.activated {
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
        services::transaction_service::{begin_journaled, commit},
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
