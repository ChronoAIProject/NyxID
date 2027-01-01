use super::{cursor_replica::identity, *};
use crate::services::{
    node_owner_service::ReplicaIdentity,
    security_readiness_service::{RolloutConfig, Runtime, TEST_REPORT_RUNTIME, observe},
};

/// One charge that waits for settlement, and two v5 servers that declare nothing.
async fn undeclared(
    name: &str,
) -> (
    Fixture,
    BillingService,
    String,
    ReplicaIdentity,
    ReplicaIdentity,
) {
    let f = fixture(name).await;
    let (producer, billing) = raw_billing(&f).await;
    let (event, _, _) = custody_with_policy(&f, &producer).await;
    activate_test_fleet(&f.db).await;
    f.db.collection::<Document>(REPLICAS)
        .delete_many(doc! {})
        .await
        .unwrap();
    let [local, peer] = ["server-a", "server-b"].map(identity);
    for server in [&local, &peer] {
        observe(&f.db, server, &RolloutConfig::default(), false)
            .await
            .unwrap();
    }
    let event_id = event["event_id"].as_str().unwrap().to_owned();
    (f, billing, event_id, local, peer)
}

#[tokio::test]
async fn debit_without_a_declared_roster_needs_v5_on_every_server_under_its_own_name() {
    let (f, billing, event_id, local, peer) = undeclared("sandbox_undeclared_fleet").await;
    let replicas = f.db.collection::<Document>(REPLICAS);
    TEST_REPORT_RUNTIME
        .scope(
            Runtime::new(local, RolloutConfig::default(), false),
            async {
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
                    assert_held(&f, &billing, &event_id, &initial, label).await;
                    replicas.replace_one(key.clone(), &saved).await.unwrap();
                }

                let open = report(&f.db, fleet::CAPABILITY).await.unwrap();
                assert!(!open.ready && open.raw_finance_ready(), "{open:?}");
                make_fact_due(&f, &event_id).await;
                assert!(billing.apply_sandbox_usage().await.unwrap());
                assert_eq!(
                    f.db.collection::<Document>(APPLICATIONS)
                        .count_documents(doc! {})
                        .await
                        .unwrap(),
                    3
                );
                assert!(application_floor(&f.db).await.is_some());
            },
        )
        .await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn a_batch_sends_nothing_more_once_the_fleet_closes_between_two_deliveries() {
    for (name, old_server) in [
        ("sandbox_batch_old_server", true),
        ("sandbox_batch_expired_sender", false),
    ] {
        let (f, billing, event_id, local, peer) = undeclared(name).await;
        let config = RolloutConfig::default();
        let replicas = f.db.collection::<Document>(REPLICAS);
        let runtime = Runtime::new(local.clone(), config.clone(), false);
        TEST_REPORT_RUNTIME
            .scope(runtime, async {
                make_fact_due(&f, &event_id).await;
                assert!(billing.apply_sandbox_usage().await.unwrap());
                age_deliveries(&f).await;
                let rows = f.db.collection::<Document>(USAGE);
                let waiting = doc! {"lago_acked":false};
                let before: Vec<Document> = rows
                    .find(waiting.clone())
                    .await
                    .unwrap()
                    .try_collect()
                    .await
                    .unwrap();
                assert_eq!(before.len(), 2);

                let (observed, accepted) = tokio::sync::oneshot::channel();
                let (resume, wait) = tokio::sync::oneshot::channel();
                *f.provider.pause.lock().unwrap() = Some(Acceptance {
                    observed,
                    resume: wait,
                });
                let close = async {
                    tokio::time::timeout(std::time::Duration::from_secs(30), accepted)
                        .await
                        .unwrap()
                        .unwrap();
                    if old_server {
                        let mut old = replicas
                            .find_one(doc! {"_id":&peer.generation_id})
                            .await
                            .unwrap()
                            .unwrap();
                        for field in ["_id", "generation_id", "instance_name"] {
                            old.insert(field, "server-old");
                        }
                        old.insert("capabilities", vec!["billing:sandbox-raw-finance-v4"]);
                        replicas.insert_one(old).await.unwrap();
                    } else {
                        let expired =
                            bson::DateTime::from_chrono(Utc::now() - Duration::seconds(46));
                        replicas
                            .update_one(
                                doc! {"_id":&local.generation_id},
                                doc! {"$set":{"observed_at":expired}},
                            )
                            .await
                            .unwrap();
                    }
                    resume.send(()).unwrap();
                };
                let reconciler = billing.reconciler();
                let (sent, ()) = tokio::join!(reconciler.push_usage_for_test(), close);
                assert_eq!(sent.unwrap().pushed, 1, "{name}");
                assert_eq!(f.provider.attempts.load(Ordering::SeqCst), 1, "{name}");
                let held = rows.find_one(waiting.clone()).await.unwrap().unwrap();
                assert!(before.contains(&held), "{name}: {held:?}");

                if old_server {
                    replicas
                        .delete_one(doc! {"_id":"server-old"})
                        .await
                        .unwrap();
                } else {
                    observe(&f.db, &local, &config, false).await.unwrap();
                }
                assert_eq!(reconciler.push_usage_for_test().await.unwrap().pushed, 1);
                assert_eq!(f.provider.attempts.load(Ordering::SeqCst), 2, "{name}");
                assert_eq!(rows.count_documents(waiting).await.unwrap(), 0, "{name}");
            })
            .await;
        f.db.drop().await.unwrap();
    }
}
