use std::collections::BTreeMap;

use futures::{TryStreamExt, future::join_all};
use mongodb::{
    Database, IndexModel,
    bson::{Document, doc},
};

use super::ensure_service_pool_test_indexes;
use crate::test_utils::connect_transaction_test_database;

async fn inventory(db: &Database) -> BTreeMap<String, BTreeMap<String, IndexModel>> {
    let mut result = BTreeMap::new();
    for collection in db
        .list_collection_names()
        .filter(doc! {"type": "collection"})
        .await
        .unwrap()
    {
        let indexes = db
            .collection::<Document>(&collection)
            .list_indexes()
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        result.insert(
            collection,
            indexes
                .into_iter()
                .map(|index| (index.options.as_ref().unwrap().name.clone().unwrap(), index))
                .collect(),
        );
    }
    result
}

#[tokio::test]
async fn pending_platform_index_tracks_snapshots_across_upgrade_and_restart() {
    let db = connect_transaction_test_database("pending_platform_index").await;
    let meter = db.collection::<Document>("usage_meter");
    meter
        .insert_many([
            doc! {"transaction_id": "missing"},
            doc! {"transaction_id": "null", "pending_platform_usage": null},
            doc! {"transaction_id": "pending", "pending_platform_usage": {"requests": 1, "bytes": 0}},
        ])
        .await
        .unwrap();

    for _ in 0..2 {
        Box::pin(super::ensure_billing_indexes(&db)).await.unwrap();
    }
    let indexes = inventory(&db).await;
    let name = "pending_platform_usage_recovery";
    let index = &indexes["usage_meter"][name];
    assert_eq!(index.keys, doc! {"pending_platform_usage": 1});
    assert_eq!(
        index.options.as_ref().unwrap().partial_filter_expression,
        Some(doc! {"pending_platform_usage": {"$type": "object"}})
    );

    // Check physical membership independently of the planner's choice on three rows.
    async fn index_entries(db: &Database, name: &str) -> i64 {
        let result = db
            .run_command(doc! {"validate": "usage_meter", "full": true})
            .await
            .unwrap();
        assert!(result.get_bool("valid").unwrap());
        let count = result
            .get_document("keysPerIndex")
            .unwrap()
            .get(name)
            .unwrap();
        count
            .as_i64()
            .or_else(|| count.as_i32().map(i64::from))
            .unwrap()
    }
    assert_eq!(index_entries(&db, name).await, 1);
    meter
        .update_one(
            doc! {"transaction_id": "pending"},
            doc! {"$unset": {"pending_platform_usage": ""}},
        )
        .await
        .unwrap();
    assert_eq!(index_entries(&db, name).await, 0);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn service_pool_schema_matches_production_indexes_and_excludes_unrelated_domains() {
    let full = connect_transaction_test_database("pool_schema_full").await;
    Box::pin(crate::db::ensure_indexes(&full)).await.unwrap();
    let production = inventory(&full).await;
    let views = full
        .list_collection_names()
        .filter(doc! {"type": "view"})
        .await
        .unwrap();
    assert!(views.iter().any(|name| name == "usage_api_key_lineage"));
    full.collection::<Document>("usage_api_key_lineage")
        .find_one(doc! {})
        .await
        .expect("production lineage view remains readable");
    let scoped = connect_transaction_test_database("pool_schema_scoped").await;
    Box::pin(ensure_service_pool_test_indexes(&scoped))
        .await
        .unwrap();
    let before = inventory(&scoped).await;
    Box::pin(ensure_service_pool_test_indexes(&scoped))
        .await
        .unwrap();
    let after = inventory(&scoped).await;
    let full_count: usize = production.values().map(BTreeMap::len).sum();
    let scoped_count: usize = before.values().map(BTreeMap::len).sum();
    assert!(
        scoped_count * 100 <= full_count * 30,
        "scoped indexes {scoped_count}, production indexes {full_count}: require >=70% reduction"
    );
    // One-directional dependency check: every installed scoped index must match
    // production. Other domains can add indexes to the same collections; their
    // presence in production does not opt those execution paths into this fixture.
    for (collection, indexes) in &before {
        let actual = &after[collection];
        assert_eq!(indexes.len(), actual.len(), "idempotence: {collection}");
        for (name, index) in indexes {
            let full_index = &production[collection][name];
            // Index key order is semantic. BSON Document equality alone ignores it.
            assert!(
                index.keys.iter().eq(full_index.keys.iter()),
                "keys: {collection}/{name}"
            );
            assert_eq!(
                bson::to_document(index).unwrap(),
                bson::to_document(full_index).unwrap(),
                "production options (unique/partial/TTL/etc): {collection}/{name}"
            );
            assert_eq!(
                bson::to_document(index).unwrap(),
                bson::to_document(&actual[name]).unwrap(),
                "idempotence: {collection}/{name}"
            );
        }
    }
    for required in [
        "users",
        "api_keys",
        "downstream_services",
        "user_services",
        "user_api_keys",
        "user_endpoints",
        "service_endpoints",
        "service_pools",
        "service_pool_member_health",
        "invocation_diagnostics",
        "approval_requests",
        "approval_grants",
        "audit_log",
        "usage_meter",
        "billing_wallet",
        "billing_ledger",
        "credit_grants",
        "usage_allowances",
        "org_memberships",
        "assistant_agent_credentials",
        "assistant_acknowledgements",
    ] {
        assert!(
            before.contains_key(required),
            "missing dependency {required}"
        );
    }
    // The action-card sidebar and history each page by timestamp and UUID.
    let cards = &before["assistant_acknowledgements"];
    for keys in [
        doc! {"user_id": 1, "kind": 1, "status": 1, "expires_at": 1, "_id": 1},
        doc! {"user_id": 1, "kind": 1, "decided_by": 1, "created_at": -1, "_id": -1},
    ] {
        assert!(
            cards
                .values()
                .any(|index| index.keys.iter().eq(keys.iter())),
            "missing owner-scoped action card index {keys}"
        );
    }
    for unrelated in [
        "channel_messages",
        "channel_bots",
        "oracle_tasks",
        "assistant_attachments",
        "assistant_upload_limits",
        "remote_machines",
    ] {
        assert!(
            !before.contains_key(unrelated),
            "unrelated schema {unrelated}"
        );
    }
    full.drop().await.unwrap();
    scoped.drop().await.unwrap();
}

#[tokio::test]
async fn service_pool_schema_retains_unique_partial_ttl_and_transaction_semantics() {
    let db = connect_transaction_test_database("pool_schema_constraints").await;
    Box::pin(ensure_service_pool_test_indexes(&db))
        .await
        .unwrap();
    let users = db.collection::<Document>("users");
    users
        .insert_one(doc! {"_id":"person1", "email":"same@example.invalid", "user_type":"person"})
        .await
        .unwrap();
    assert!(crate::db::is_duplicate_key_error(
        &users
            .insert_one(
                doc! {"_id":"person2", "email":"same@example.invalid", "user_type":"person"}
            )
            .await
            .unwrap_err()
    ));
    users
        .insert_one(
            doc! {"_id":"org1", "email":"same@example.invalid", "user_type":"org", "slug":"org1"},
        )
        .await
        .unwrap();
    users
        .insert_one(
            doc! {"_id":"org2", "email":"same@example.invalid", "user_type":"org", "slug":"org2"},
        )
        .await
        .unwrap();

    let services = db.collection::<Document>("user_services");
    services
        .insert_one(doc! {"_id":"active1", "user_id":"owner", "slug":"same", "is_active":true})
        .await
        .unwrap();
    assert!(crate::db::is_duplicate_key_error(
        &services
            .insert_one(doc! {"_id":"active2", "user_id":"owner", "slug":"same", "is_active":true})
            .await
            .unwrap_err()
    ));
    services
        .insert_one(doc! {"_id":"inactive1", "user_id":"owner", "slug":"same", "is_active":false})
        .await
        .unwrap();
    services
        .insert_one(doc! {"_id":"inactive2", "user_id":"owner", "slug":"same", "is_active":false})
        .await
        .unwrap();

    let approvals = db.collection::<Document>("approval_requests");
    approvals
        .insert_one(doc! {"_id":"pending1", "idempotency_key":"claim", "status":"pending"})
        .await
        .unwrap();
    assert!(crate::db::is_duplicate_key_error(
        &approvals
            .insert_one(doc! {"_id":"pending2", "idempotency_key":"claim", "status":"pending"})
            .await
            .unwrap_err()
    ));
    approvals
        .insert_one(doc! {"_id":"settled", "idempotency_key":"claim", "status":"approved"})
        .await
        .unwrap();

    let pools = db.collection::<Document>("service_pools");
    let attempts = join_all((0..8).map(|index| {
        let pools = pools.clone();
        async move {
            pools
                .insert_one(
                    doc! {"_id":format!("pool-{index}"), "user_id":"owner", "slug":"concurrent"},
                )
                .await
        }
    }))
    .await;
    assert_eq!(attempts.iter().filter(|result| result.is_ok()).count(), 1);
    for error in attempts.into_iter().filter_map(Result::err) {
        assert!(
            crate::db::is_duplicate_key_error(&error),
            "expected uniqueness race, got {error}"
        );
    }
    assert_eq!(pools.count_documents(doc! {}).await.unwrap(), 1);

    let mut session = db.client().start_session().await.unwrap();
    session.start_transaction().await.unwrap();
    pools
        .insert_one(doc! {"_id":"abort", "user_id":"owner", "slug":"abort"})
        .session(&mut session)
        .await
        .unwrap();
    session.abort_transaction().await.unwrap();
    assert!(
        pools
            .find_one(doc! {"_id":"abort"})
            .await
            .unwrap()
            .is_none()
    );

    let diagnostics = db.collection::<Document>("invocation_diagnostics");
    diagnostics
        .insert_one(doc! {"_id":"first", "handle_hash":"same-handle"})
        .await
        .unwrap();
    let error = diagnostics
        .insert_one(doc! {"_id":"second", "handle_hash":"same-handle"})
        .await
        .unwrap_err();
    assert!(crate::db::is_duplicate_key_error(&error));

    let indexes = inventory(&db).await;
    for collection in [
        "service_pool_member_health",
        "approval_grants",
        "invocation_diagnostics",
    ] {
        let ttl = indexes[collection]
            .values()
            .find(|index| index.keys == doc! {"expires_at":1})
            .unwrap();
        assert_eq!(
            ttl.options.as_ref().unwrap().expire_after,
            Some(std::time::Duration::ZERO)
        );
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn service_pool_schema_keeps_concurrent_fixtures_isolated() {
    let (first, second) = tokio::join!(
        connect_transaction_test_database("pool_schema_isolation"),
        connect_transaction_test_database("pool_schema_isolation"),
    );
    assert_ne!(first.name(), second.name());
    Box::pin(ensure_service_pool_test_indexes(&first))
        .await
        .unwrap();
    Box::pin(ensure_service_pool_test_indexes(&second))
        .await
        .unwrap();
    let data = doc! {"_id":"same-id", "user_id":"same-owner", "slug":"same-slug"};
    first
        .collection::<Document>("service_pools")
        .insert_one(data.clone())
        .await
        .unwrap();
    second
        .collection::<Document>("service_pools")
        .insert_one(data)
        .await
        .unwrap();
    first
        .collection::<Document>("service_pools")
        .delete_many(doc! {})
        .await
        .unwrap();
    assert_eq!(
        second
            .collection::<Document>("service_pools")
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
    first.drop().await.unwrap();
    second.drop().await.unwrap();
}
