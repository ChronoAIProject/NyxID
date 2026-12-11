use super::*;
use crate::test_utils::{connect_transaction_test_database, test_encryption_keys};
use axum::{body::Bytes, http::HeaderMap};
use tokio::sync::mpsc;

const MAX_BYTES: usize = 32 * 1024;
const EVENT: &str = "provider-event";

struct Fixture {
    db: Database,
    keys: Arc<EncryptionKeys>,
    trigger: Trigger,
    record: TriggerDeliveryRecord,
    body: Zeroizing<Vec<u8>>,
    received: mpsc::UnboundedReceiver<(HeaderMap, Bytes)>,
    _origin: crate::services::resource_adapter::TestOrigin,
    server: tokio::task::JoinHandle<()>,
    response_gate: Arc<tokio::sync::Semaphore>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    async fn new(name: &str, retention: u64) -> Self {
        let db = connect_transaction_test_database(name).await;
        crate::services::security_readiness_service::ready_test_replica(&db).await;
        let (tx, received) = mpsc::unbounded_channel();
        let response_gate = Arc::new(tokio::sync::Semaphore::new(1));
        let gate = response_gate.clone();
        let app = axum::Router::new().route(
            "/hook",
            axum::routing::post(move |headers: HeaderMap, body: Bytes| {
                let tx = tx.clone();
                let gate = gate.clone();
                async move {
                    tx.send((headers, body)).unwrap();
                    let _permit = gate.acquire().await.unwrap();
                    axum::http::StatusCode::NO_CONTENT
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let guard = crate::services::resource_adapter::register_test_origin(&origin);
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let keys = Arc::new(test_encryption_keys());
        let trigger = tests::webhook_trigger(&keys, format!("{origin}/hook")).await;
        db.collection::<Trigger>(TRIGGERS)
            .insert_one(&trigger)
            .await
            .unwrap();
        let WebhookAdmission::Accepted { record, body } = admit_webhook_delivery(
            &db,
            &keys,
            &trigger,
            EVENT,
            serde_json::json!({"payload_marker":"private-fixture"}),
            retention,
            MAX_BYTES,
        )
        .await
        .unwrap() else {
            panic!("first admission")
        };
        Self {
            db,
            keys,
            trigger,
            record: *record,
            body,
            received,
            _origin: guard,
            server,
            response_gate,
        }
    }

    async fn change_record(&self, update: bson::Document) {
        self.db
            .collection::<TriggerDeliveryRecord>(TRIGGER_DELIVERIES)
            .update_one(doc! {"_id": &self.record.id}, update)
            .await
            .unwrap();
    }

    async fn stale(&self) {
        let past = bson::DateTime::from_chrono(Utc::now() - chrono::Duration::seconds(121));
        self.change_record(doc! {"$set":{"updated_at":past,"created_at":past}})
            .await;
    }

    async fn current(&self) -> TriggerDeliveryRecord {
        self.db
            .collection::<TriggerDeliveryRecord>(TRIGGER_DELIVERIES)
            .find_one(doc! {"_id": &self.record.id})
            .await
            .unwrap()
            .unwrap()
    }

    async fn sweep(&self) {
        sweep_webhook_deliveries(&self.db, &self.keys, MAX_BYTES)
            .await
            .unwrap();
    }

    async fn replay(&self, attempts: u32) -> AppResult<TriggerDeliveryRecord> {
        redeliver(
            &self.db,
            &self.keys,
            &self.trigger,
            EVENT,
            MAX_BYTES,
            Some(ReplayExpectation {
                actor_id: &self.trigger.user_id,
                revision: self.trigger.updated_at.timestamp_millis(),
                attempts,
            }),
        )
        .await
    }

    async fn assert_final_failure(&mut self, reason: &str) {
        tokio::join!(self.sweep(), self.sweep());
        self.sweep().await;
        let record = self.current().await;
        assert_eq!(record.status, TriggerDeliveryRecordStatus::Failed);
        assert_eq!(record.failure_reason.as_deref(), Some(reason));
        let audits: Vec<_> = self
            .db
            .collection::<crate::models::audit_log::AuditLog>(
                crate::models::audit_log::COLLECTION_NAME,
            )
            .find(
                doc! {"event_type":"trigger_webhook_delivery_failed", "event_data.event_id":EVENT},
            )
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].event_data.as_ref().unwrap()["reason"], reason);
        assert!(
            !serde_json::to_string(&audits)
                .unwrap()
                .contains("private-fixture")
        );
        assert!(self.received.try_recv().is_err());
    }
}

#[tokio::test]
async fn interrupted_legacy_admission_resumes_once_with_current_signature() {
    let mut f = Fixture::new("trigger_outbox_legacy", 72).await;
    f.change_record(doc! {"$unset":{"dispatch_cycles":"","source":""}})
        .await;
    f.stale().await;
    let rotated = rotate_delivery_secret(&f.db, &f.keys, &f.trigger)
        .await
        .unwrap();
    f.trigger = rotated.trigger;
    tokio::join!(f.sweep(), f.sweep());
    let delivered = f.current().await;
    assert_eq!(delivered.status, TriggerDeliveryRecordStatus::Delivered);
    assert_eq!(delivered.dispatch_cycles, Some(2));
    assert_eq!(delivered.attempts, 1);
    let (headers, body) = f.received.try_recv().unwrap();
    assert_eq!(&body[..], &f.body[..]);
    assert_eq!(headers["X-NyxID-Delivery-Id"], EVENT);
    assert_eq!(headers["X-NyxID-Key-Id"], rotated.key_id);
    let ts = headers["X-NyxID-Timestamp"].to_str().unwrap();
    assert_eq!(
        headers["X-NyxID-Signature"],
        format!(
            "sha256={}",
            webhook_delivery_service::compute_timestamped_signature(
                rotated.raw_secret.as_bytes(),
                ts,
                &body
            )
        )
    );
    assert!(headers.contains_key("X-NyxID-Signature-V2"));
    assert!(f.received.try_recv().is_err());
    assert!(matches!(f.replay(0).await, Err(AppError::Conflict(_))));
    assert_eq!(f.replay(1).await.unwrap().attempts, 2);
    assert!(f.received.try_recv().is_ok());
}

#[tokio::test]
async fn fresh_reservation_blocks_sweep_and_replay_until_stale() {
    let mut f = Fixture::new("trigger_outbox_reservation", 72).await;
    f.change_record(doc!{"$set":{"created_at":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::hours(2))}}).await;
    f.sweep().await;
    assert!(matches!(f.replay(0).await, Err(AppError::Conflict(_))));
    assert_eq!(
        f.current().await.status,
        TriggerDeliveryRecordStatus::Pending
    );
    assert!(f.received.try_recv().is_err());
    f.stale().await;
    f.sweep().await;
    assert_eq!(
        f.current().await.status,
        TriggerDeliveryRecordStatus::Delivered
    );
    assert!(f.received.try_recv().is_ok());
}

#[tokio::test]
async fn exhausted_reservation_fails_and_audits_once_then_allows_replay() {
    let mut f = Fixture::new("trigger_outbox_cap", 72).await;
    f.change_record(doc! {"$set":{"dispatch_cycles":5}}).await;
    f.stale().await;
    f.assert_final_failure("abandoned").await;
    assert_eq!(
        f.replay(f.current().await.attempts).await.unwrap().status,
        TriggerDeliveryRecordStatus::Delivered
    );
}

#[tokio::test]
async fn interrupted_metadata_only_delivery_records_failure() {
    let mut f = Fixture::new("trigger_outbox_no_body", 0).await;
    f.stale().await;
    f.assert_final_failure("delivery_interrupted").await;
}

#[tokio::test]
async fn stale_delivery_requires_live_webhook_and_owner() {
    for change in ["disabled", "deleted", "notification", "erasure"] {
        let mut f = Fixture::new(&format!("trigger_outbox_{change}"), 72).await;
        let triggers = f.db.collection::<Trigger>(TRIGGERS);
        let filter = doc! {"_id":&f.trigger.id};
        match change {
            "deleted" => {
                triggers.delete_one(filter).await.unwrap();
            }
            "disabled" => {
                triggers
                    .update_one(filter, doc! {"$set":{"status":"disabled"}})
                    .await
                    .unwrap();
            }
            "notification" => {
                triggers
                    .update_one(filter, doc! {"$set":{"delivery":{"type":"notification"}}})
                    .await
                    .unwrap();
            }
            _ => {
                f.db.collection::<bson::Document>(crate::services::erasure_admission::COLLECTION)
                    .update_one(
                        doc! {"_id":&f.trigger.user_id},
                        doc! {"$set":{"erasure_accepted":true}},
                    )
                    .await
                    .unwrap();
            }
        }
        f.stale().await;
        f.assert_final_failure(if change == "erasure" {
            "owner_erasure"
        } else {
            "trigger_unavailable"
        })
        .await;
    }
}

#[tokio::test]
async fn normal_dispatch_reserves_and_delivers_once() {
    let mut f = Fixture::new("trigger_outbox_normal", 72).await;
    let raw =
        f.db.collection::<bson::Document>(TRIGGER_DELIVERIES)
            .find_one(doc! {"_id":&f.record.id})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        raw.get("dispatch_cycles").and_then(bson::Bson::as_i64),
        Some(1)
    );
    dispatch_webhook_event(
        f.db.clone(),
        f.keys.clone(),
        f.trigger.clone(),
        f.record.clone(),
        f.body.clone(),
        MAX_BYTES,
    );
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while f.current().await.status == TriggerDeliveryRecordStatus::Pending {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    f.stale().await;
    f.sweep().await;
    assert_eq!(f.current().await.attempts, 1);
    assert!(f.received.try_recv().is_ok());
    assert!(f.received.try_recv().is_err());
}

#[tokio::test]
async fn in_flight_recovery_excludes_both_manual_replay_routes() {
    let mut f = Fixture::new("trigger_outbox_replay_race", 72).await;
    f.stale().await;
    let hold = f.response_gate.clone().acquire_owned().await.unwrap();
    let sweep = sweep_webhook_deliveries(&f.db, &f.keys, MAX_BYTES);
    let check = async {
        let (_, body) = f.received.recv().await.unwrap();
        assert_eq!(&body[..], &f.body[..]);
        for expected in [
            None,
            Some(ReplayExpectation {
                actor_id: &f.trigger.user_id,
                revision: f.trigger.updated_at.timestamp_millis(),
                attempts: 0,
            }),
        ] {
            assert!(matches!(
                redeliver(&f.db, &f.keys, &f.trigger, EVENT, MAX_BYTES, expected).await,
                Err(AppError::Conflict(_))
            ));
        }
        drop(hold);
    };
    tokio::time::timeout(std::time::Duration::from_secs(4), async {
        let (result, ()) = tokio::join!(sweep, check);
        result.unwrap();
    })
    .await
    .expect("receiver saw the reclaimed POST");
    assert_eq!(
        f.current().await.status,
        TriggerDeliveryRecordStatus::Delivered
    );
    assert!(f.received.try_recv().is_err());
}

#[tokio::test]
async fn mixed_fleet_defers_legacy_work_until_old_sender_leaves() {
    use crate::services::security_readiness_service as readiness;
    let mut f = Fixture::new("trigger_outbox_rollout", 72).await;
    f.change_record(doc! {"$unset":{"source":"","dispatch_cycles":""}})
        .await;
    f.stale().await;
    let old = readiness::overlapping_test_replica(&f.db).await;
    readiness::remove_test_replica_capability(&f.db, &old, RECOVERY_CAPABILITY).await;
    f.sweep().await;
    assert_eq!(
        f.current().await.status,
        TriggerDeliveryRecordStatus::Pending
    );
    assert!(f.received.try_recv().is_err());
    f.db.collection::<bson::Document>(crate::models::security_replica::COLLECTION_NAME)
        .delete_one(doc! {"_id": old.id})
        .await
        .unwrap();
    f.sweep().await;
    assert_eq!(
        f.current().await.status,
        TriggerDeliveryRecordStatus::Delivered
    );
    assert!(f.received.try_recv().is_ok());
}
