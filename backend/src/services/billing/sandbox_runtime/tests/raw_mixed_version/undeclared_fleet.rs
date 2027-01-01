use super::{cursor_replica::identity, *};
use crate::{
    models::security_replica::SecurityReplica,
    services::security_readiness_service::{RolloutConfig, Runtime, TEST_REPORT_RUNTIME, observe},
};

#[tokio::test]
async fn debit_without_a_declared_roster_needs_v5_on_every_server_under_its_own_name() {
    let f = fixture("sandbox_undeclared_fleet").await;
    let (producer, billing) = raw_billing(&f).await;
    let (event, _, _) = custody_with_policy(&f, &producer).await;
    let event_id = event["event_id"].as_str().unwrap();
    activate_test_fleet(&f.db).await;
    let replicas = f.db.collection::<SecurityReplica>(REPLICAS);
    replicas.delete_many(doc! {}).await.unwrap();
    let config = RolloutConfig::default();
    let local = identity("server-a");
    let peer = identity("server-b");
    observe(&f.db, &local, &config, false).await.unwrap();
    observe(&f.db, &peer, &config, false).await.unwrap();

    TEST_REPORT_RUNTIME
        .scope(Runtime::new(local, config, false), async {
            let initial = wallet_document(&f).await;
            let key = doc! {"_id":&peer.generation_id};
            let saved = replicas.find_one(key.clone()).await.unwrap().unwrap();
            for (label, change) in [
                (
                    "a server without v5",
                    doc! {"$pull":{"capabilities":fleet::CAPABILITY}},
                ),
                (
                    "a second server with this name",
                    doc! {"$set":{"instance_name":"server-a"}},
                ),
                (
                    "a roster on the other server only",
                    doc! {"$set":{"expected_replicas":["server-a","server-b"]}},
                ),
                (
                    "a drain assertion on the other server only",
                    doc! {"$set":{"drained":true}},
                ),
            ] {
                let outcome = replicas.update_one(key.clone(), change).await.unwrap();
                assert_eq!(outcome.modified_count, 1, "{label}");
                assert_held(&f, &billing, event_id, &initial, label).await;
                replicas.replace_one(key.clone(), &saved).await.unwrap();
            }

            let open = report(&f.db, fleet::CAPABILITY).await.unwrap();
            assert!(!open.ready && open.raw_finance_ready(), "{open:?}");
            make_fact_due(&f, event_id).await;
            assert!(billing.apply_sandbox_usage().await.unwrap());
            assert_eq!(
                f.db.collection::<Document>(APPLICATIONS)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                3
            );
            assert!(application_floor(&f.db).await.is_some());
        })
        .await;
    f.db.drop().await.unwrap();
}
