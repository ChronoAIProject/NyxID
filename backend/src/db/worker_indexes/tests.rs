use super::*;
use mongodb::bson::DateTime;

#[tokio::test]
async fn periodic_candidates_use_worker_indexes() {
    let db = crate::test_utils::connect_transaction_test_database("worker_indexes").await;
    super::ensure_indexes(&db).await.unwrap();
    crate::services::personal_erasure_service::ensure_indexes(&db)
        .await
        .unwrap();
    let now = DateTime::now();
    let lease = doc! {"lease_until":1};
    let updated = doc! {"updated_at":1,"_id":1};
    let mut seeded = std::collections::HashSet::new();
    for (collection, name, filter, sort) in [
        (
            "personal_erasure_preparations",
            "erasure_preparation_claim",
            doc! {"status":"preparing","version":7},
            updated.clone(),
        ),
        (
            "personal_erasure_orphan_sweep_jobs",
            "orphan_sweep_status_updated",
            doc! {"status":"pending"},
            updated,
        ),
        (
            "personal_erasure_jobs",
            "erasure_vendor_evidence",
            doc! {"domains":{"$elemMatch":{"domain":"vendor","status":"complete"}},"_id":{"$gt":""}},
            doc! {"_id":1},
        ),
        (
            assistant_conversation::COLLECTION_NAME,
            "queued_media_expiry",
            doc! {
                "pending_events.media_sent_at":{"$exists":true},
                "pending_events":{"$elemMatch":{"media_event_ids.0":{"$exists":true},"media_sent_at":{"$lte":now}}}
            },
            doc! {"pending_events.media_sent_at":1,"_id":1},
        ),
        (
            telegram_bot_request::COLLECTION_NAME,
            "telegram_creation_expiry",
            doc! {"active":true,"expires_at":{"$lte":now}},
            doc! {},
        ),
        (
            telegram_bot_request::COLLECTION_NAME,
            "telegram_creation_due",
            doc! {"auto_connect":true,"active":true,"next_connection_attempt_at":{"$lte":now}},
            doc! {"next_connection_attempt_at":1,"created_at":1},
        ),
        (
            assistant_voice_session::COLLECTION_NAME,
            "voice_unbilled_lease",
            doc! {"billing_finalized":false,"lease_until":{"$lte":now}},
            lease.clone(),
        ),
        (
            assistant_voice_session::COLLECTION_NAME,
            "voice_purge_lease",
            doc! {"purge_requested":true,"lease_until":{"$lte":now}},
            lease.clone(),
        ),
        (
            assistant_voice_session::COLLECTION_NAME,
            "voice_unconfirmed_lease",
            doc! {"final_usage_confirmed":false,"lease_until":{"$lte":now}},
            lease,
        ),
        (
            machine_update::COLLECTION_NAME,
            "machine_update_notice",
            doc! {"notify_pending":true},
            doc! {},
        ),
        (
            machine_update::COLLECTION_NAME,
            "machine_update_phase",
            doc! {"phase":{"$in":["manual_step","queued","verifying","downloading","restarting"]}},
            doc! {},
        ),
        (
            machine_external_execution::CONFIRMATIONS,
            "machine_confirmation_expiry",
            doc! {"state":{"$in":["pending","approved"]},"expires_at":{"$lte":now}},
            doc! {},
        ),
        (
            platform_public_contract::PROBE_CONSENTS,
            "platform_probe_expiry",
            doc! {"expires_at":{"$lte":now}},
            doc! {"expires_at":1,"_id":1},
        ),
        (
            platform_public_session::COLLECTION_NAME,
            "platform_turn_expiry",
            doc! {"active_turn.expires_at":{"$lte":now}},
            doc! {"active_turn.expires_at":1,"_id":1},
        ),
        (
            assistant_group_collaboration::SLOTS,
            "group_slot_revoked",
            doc! {"revoked":true,"conversation_id":null},
            doc! {},
        ),
        (
            assistant_group_collaboration::SLOTS,
            "group_slot_thread",
            doc! {"conversation_id":{"$type":"string"}},
            doc! {},
        ),
        (
            assistant_agent_learning::CONFIG_COLLECTION_NAME,
            "agent_learning_enabled",
            doc! {"enabled":true},
            doc! {},
        ),
    ] {
        if seeded.insert(collection) {
            db.collection::<Document>(collection).insert_many((0..256).map(|i|{
                let id=i.to_string();
                doc!{"_id":&id,"user_id":&id,"generation":&id,"domains":[{"domain":"local","status":"complete"}]}
            })).await.unwrap();
        }
        let result = db.run_command(doc!{"explain":{"find":collection,"filter":filter,"sort":sort},"verbosity":"executionStats"}).await.unwrap();
        let stats = result.get_document("executionStats").unwrap();
        assert_eq!(stats.get_i32("totalDocsExamined").unwrap(), 0, "{name}");
        let plan = stats.get_document("executionStages").unwrap().to_string();
        assert!(plan.contains(name), "{name}: {plan}");
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn idle_setup_and_orphan_workers_only_probe() {
    use mongodb::event::{EventHandler, command::CommandEvent};
    use std::sync::{Arc, Mutex};
    let ops = Arc::new(Mutex::new(Vec::new()));
    let capture = ops.clone();
    let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
        "idle_probes",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event
                && let Ok(collection) = event.command.get_str(&event.command_name)
                && (collection == telegram_bot_request::COLLECTION_NAME
                    || collection == crate::services::personal_erasure_orphan_sweep::jobs::JOBS)
            {
                capture.lock().unwrap().push(event.command_name);
            }
        }),
    )
    .await;
    let state = crate::test_utils::test_app_state(db.clone());
    let service = crate::services::telegram_new_service::TelegramNewService {
        manager_id: None,
        db: &db,
        keys: &state.encryption_keys,
        config: &state.config,
        api: crate::services::telegram_new_api::TelegramApi::new(&state.http_client),
    };
    ops.lock().unwrap().clear();
    service.complete_pending_creations().await.unwrap();
    assert!(
        !crate::services::personal_erasure_orphan_sweep::jobs::run_once(&db)
            .await
            .unwrap()
    );
    assert_eq!(*ops.lock().unwrap(), ["find", "find"]);
    db.drop().await.unwrap();
}
