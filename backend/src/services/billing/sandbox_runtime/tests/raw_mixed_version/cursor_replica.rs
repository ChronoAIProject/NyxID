use tracing::instrument::WithSubscriber;

use super::*;
use crate::{
    models::security_replica::SecurityReplica,
    services::{
        billing::sandbox_usage::hold::with_test_warnings,
        node_owner_service::ReplicaIdentity,
        security_readiness_service::{RolloutConfig, Runtime, TEST_REPORT_RUNTIME, observe},
    },
};

const V2: &str = "billing:sandbox-raw-finance-v2";
const V3: &str = "billing:sandbox-raw-finance-v3";

pub(super) fn add_sibling(event: &mut Value) {
    let first = &mut event["facts"][0];
    first["fact_id"] = json!("00000000-0000-4000-8000-000000000001");
    let mut sibling = first.clone();
    sibling["fact_id"] = json!("00000000-0000-4000-8000-000000000002");
    sibling["bucket_start_ms"] = json!("60000");
    sibling["start_ms"] = json!("60000");
    sibling["end_ms"] = json!("62000");
    event["source_cutoff_ms"] = json!("62000");
    event["produced_at_ms"] = json!("62000");
    event["facts"].as_array_mut().unwrap().push(sibling);
}

fn identity(name: &str) -> ReplicaIdentity {
    ReplicaIdentity {
        instance_name: name.into(),
        generation_id: Uuid::new_v4().to_string(),
        internal_base_url: "http://127.0.0.1:3002".into(),
    }
}

async fn toggle_peer(f: &Fixture, peer: &ReplicaIdentity, from: &str, to: &str) {
    let replicas = f.db.collection::<SecurityReplica>(REPLICAS);
    let key = doc! {"_id":&peer.generation_id,"capabilities":from};
    let update = doc! {"$set":{"capabilities.$":to}};
    assert_eq!(
        replicas
            .update_one(key, update)
            .await
            .unwrap()
            .modified_count,
        1
    );
}

#[tokio::test]
async fn wallet_only_replica_blocks_v3() {
    let f = fixture("sandbox_mixed_cursor_replica").await;
    let (producer, billing) = raw_billing(&f).await;
    let (event, _, _) = custody_with_optional_sibling(&f, &producer, true).await;
    let event_id = event["event_id"].as_str().unwrap();
    let local = identity("settlement-v3");
    let peer = identity("settlement-peer");
    let config = RolloutConfig::parse("settlement-v3,settlement-peer", true).unwrap();
    observe(&f.db, &local, &config, false).await.unwrap();
    observe(&f.db, &peer, &config, false).await.unwrap();
    let replicas = f.db.collection::<SecurityReplica>(REPLICAS);
    for replica in [&local, &peer] {
        let row = replicas
            .find_one(doc! {"_id":&replica.generation_id})
            .await
            .unwrap()
            .unwrap();
        assert!(
            row.capabilities.iter().any(|capability| capability == V3),
            "ready replica must advertise {V3}"
        );
        assert!(
            row.capabilities.iter().all(|capability| capability != V2),
            "ready replica must omit {V2}"
        );
    }

    TEST_REPORT_RUNTIME
        .scope(Runtime::new(local, config, false), async {
            let rollout = f.db.collection::<Document>("security_rollouts");
            let activation_key = doc! {"capability":V3};
            let supported = report(&f.db, V3).await.unwrap();
            assert!(supported.ready && supported.activated, "{supported:?}");
            let initial = wallet_document(&f).await;

            toggle_peer(&f, &peer, V3, V2).await;
            let blocked = report(&f.db, V3).await.unwrap();
            assert!(blocked.activated);
            assert_eq!(blocked.blockers, ["unsupported_replica:settlement-peer"]);

            let logs = super::super::raw_finance::hold_trace::HoldTrace::default();
            with_test_warnings(assert_held(
                &f,
                &billing,
                event_id,
                &initial,
                "wallet-only replica",
            ))
            .with_subscriber(logs.subscriber())
            .await;
            logs.assert_attempts(&[(None, "fleet_unready")]);

            toggle_peer(&f, &peer, V2, V3).await;
            let activation = rollout
                .find_one_and_delete(activation_key)
                .await
                .unwrap()
                .unwrap();
            assert!(report(&f.db, V3).await.unwrap().ready);
            assert_held(&f, &billing, event_id, &initial, "v3 activation missing").await;
            rollout.insert_one(activation).await.unwrap();
            make_fact_due(&f, event_id).await;
            assert!(billing.apply_sandbox_usage().await.unwrap());
            let event_row =
                f.db.collection::<Document>(EVENTS)
                    .find_one(doc! {"event_id":event_id})
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(event_row.get_i64("next_application_fact").unwrap(), 1);
            assert_eq!(event_row.get_str("financial_status").unwrap(), "held");
            let floor = application_floor(&f.db).await.unwrap();
            assert_eq!(
                floor.get_str("_id").unwrap(),
                "sandbox_raw_financial_protocol_v2"
            );
            assert_eq!(
                f.db.collection::<Document>(APPLICATIONS)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                3
            );

            toggle_peer(&f, &peer, V3, V2).await;
            age_deliveries(&f).await;
            let reconciler = billing.reconciler();
            assert_eq!(reconciler.push_usage_for_test().await.unwrap().pushed, 0);
            assert_eq!(f.provider.attempts.load(Ordering::SeqCst), 0);
            toggle_peer(&f, &peer, V2, V3).await;
            assert_eq!(reconciler.push_usage_for_test().await.unwrap().pushed, 2);
            assert_eq!(
                f.db.collection::<Document>(USAGE)
                    .count_documents(doc! {"lago_acked":false})
                    .await
                    .unwrap(),
                0
            );

            let exposure = wallet_document(&f).await;
            let snapshot = wallet(&f).await;
            f.provider.balance_readback.store(true, Ordering::SeqCst);
            let effective = webhook::provider_effective_balance(f.provider.as_ref(), &snapshot)
                .await
                .unwrap();
            toggle_peer(&f, &peer, V3, V2).await;
            assert!(
                webhook::refresh_wallet_balance(&f.db, &snapshot, effective)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(wallet_document(&f).await, exposure);
            toggle_peer(&f, &peer, V2, V3).await;
            assert!(
                webhook::refresh_wallet_balance(&f.db, &snapshot, effective)
                    .await
                    .unwrap()
                    .is_some()
            );
            assert_eq!(wallet(&f).await.pending_lago_debits, Credits::ZERO);
            assert_eq!(application_floor(&f.db).await.unwrap(), floor);
        })
        .await;
    f.db.drop().await.unwrap();
}
