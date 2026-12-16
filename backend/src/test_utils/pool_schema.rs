//! Isolated service-pool schema selection and opt-in benchmark observations.
use std::time::Instant;

use futures::TryStreamExt;
use mongodb::{
    Database,
    bson::{Document, doc},
};

pub(crate) async fn connect_service_pool_test_database(label: &str) -> Database {
    let started = Instant::now();
    let db = super::connect_transaction_test_database(label).await;
    let connected = Instant::now();
    let mode = match std::env::var("NYXID_TEST_POOL_SCHEMA").as_deref() {
        Ok("full") => "full",
        Ok("scoped") | Err(_) => "scoped",
        Ok(_) => panic!("NYXID_TEST_POOL_SCHEMA must be full or scoped"),
    };
    if mode == "full" {
        Box::pin(crate::db::ensure_indexes(&db)).await.unwrap();
    } else {
        Box::pin(crate::db::ensure_service_pool_test_indexes(&db))
            .await
            .unwrap();
    }
    let initialized = Instant::now();
    if std::env::var("NYXID_TEST_FIXTURE_METRICS").as_deref() == Ok("1") {
        // Counting indexes is intentionally outside the timed setup window and
        // is only done for explicitly requested benchmark evidence.
        let collections = db
            .list_collection_names()
            .filter(doc! {"type": "collection"})
            .await
            .unwrap();
        let mut indexes = 0;
        for name in &collections {
            indexes += db
                .collection::<Document>(name)
                .list_indexes()
                .await
                .unwrap()
                .try_collect::<Vec<_>>()
                .await
                .unwrap()
                .len();
        }
        eprintln!(
            "NYXID_FIXTURE_METRIC {}",
            serde_json::json!({
                "label": label,
                "database": db.name(),
                "mode": mode,
                "connection_ms": connected.duration_since(started).as_secs_f64() * 1000.0,
                "schema_ms": initialized.duration_since(connected).as_secs_f64() * 1000.0,
                "setup_ms": initialized.duration_since(started).as_secs_f64() * 1000.0,
                "collections": collections.len(),
                "indexes": indexes,
                "inventory_ms": initialized.elapsed().as_secs_f64() * 1000.0,
            })
        );
    }
    db
}
