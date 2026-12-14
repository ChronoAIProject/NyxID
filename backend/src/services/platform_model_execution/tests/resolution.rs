use super::*;

#[tokio::test]
async fn model_resolution_pending_until_fleet_ready() {
    let (state, plan, request) = setup().await;
    let db = &state.db;
    hold(&state, &plan, &request, "1", true).await;
    db.collection::<Document>("security_replicas")
        .update_many(
            doc! {},
            doc! {"$pull":{"capabilities":model_resolution::READINESS}},
        )
        .await
        .unwrap();
    assert_eq!(model_resolution::sweep(db).await.unwrap(), 0);
    assert_eq!(
        db.collection::<Document>(ATTEMPTS)
            .count_documents(doc! {"state":"pending_review"})
            .await
            .unwrap(),
        1
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn model_resolution_races_final_usage_and_retains_late_evidence() {
    for order in ["first", "concurrent", "late"] {
        let (state, plan, request) = setup().await;
        let db = &state.db;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(Native::Responses.fixture(), "application/json"),
            )
            .mount(&server)
            .await;
        let runtime = Runtime::mocked(&server.uri());
        let ctx = context(&state, &runtime, &Allowed);
        let accepted = dispatch(&ctx, &plan, &request).await.unwrap();
        db.collection::<Document>(ATTEMPTS)
            .update_one(
                doc! {},
                doc! {"$set":{"state":"pending_review","reason":"executor_lost"}},
            )
            .await
            .unwrap();
        let finalizer = Box::pin(consume(&ctx, &plan, accepted, None));
        let sweep = Box::pin(model_resolution::sweep(db));
        let (result, count) = match order {
            "first" => (finalizer.await, sweep.await),
            "late" => {
                let n = sweep.await;
                (finalizer.await, n)
            }
            _ => tokio::join!(finalizer, sweep),
        };
        let n = count.unwrap();
        assert_eq!(result.is_ok(), n == 0);
        if order == "first" {
            assert_eq!(n, 0)
        }
        if order == "late" {
            assert_eq!(n, 1)
        }
        assert_eq!(model_resolution::sweep(db).await.unwrap(), 0);
        assert_eq!(db.collection::<Document>("usage_meter").count_documents(
            doc!{"model_tariff.evidence_digest":{"$type":"string"},"model_tariff.evidence":{"$type":"object"}}
        ).await.unwrap(),1);
        assert_eq!(
            db.collection::<Document>("billing_ledger")
                .count_documents(doc! {"movement":"model_writeoff_capped"})
                .await
                .unwrap(),
            n
        );
        db.drop().await.unwrap();
    }
}
use crate::models::credits::Credits;
use crate::services::{billing::model_resolution, security_readiness_service};

async fn setup() -> (crate::AppState, Plan, Request) {
    let (state, plan, request) = fixture(Native::Responses, false).await;
    test_utils::init_test_audit_chain_hmac_key();
    security_readiness_service::ready_test_replica(&state.db).await;
    (state, plan, request)
}

async fn hold(
    state: &crate::AppState,
    plan: &Plan,
    request: &Request,
    amount: &str,
    refusal: bool,
) -> String {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(if refusal { 503 } else { 200 })
                .set_body_string("private-error-marker"),
        )
        .mount(&server)
        .await;
    let runtime = Runtime::mocked(&server.uri());
    assert!(
        dispatch(&context(state, &runtime, &Allowed), plan, request)
            .await
            .is_err()
    );
    let db = &state.db;
    let row = db
        .collection::<Document>(ATTEMPTS)
        .find_one_and_update(doc! {"test_claim":null}, doc! {"$set":{"test_claim":true}})
        .await
        .unwrap()
        .unwrap();
    let id = row.get_str("_id").unwrap().to_owned();
    let held = amount.parse::<Credits>().unwrap();
    if held > Credits::ZERO {
        let meters = db.collection::<Document>("usage_meter");
        let owner = meters
            .find_one(doc! {"billing_request_id":&id})
            .await
            .unwrap()
            .unwrap()
            .get_str("billing_owner_id")
            .unwrap()
            .to_owned();
        db.collection::<Document>("billing_wallet")
            .update_one(
                doc! {"_id":"test-wallet"},
                doc! {"$set":{"owner_id":&owner},"$inc":{"reserved_credits":held}},
            )
            .upsert(true)
            .await
            .unwrap();
        meters
            .update_many(
                doc! {"billing_request_id":&id},
                doc! {"$set":{"wallet_id":"test-wallet"}},
            )
            .await
            .unwrap();
        meters
            .update_one(
                doc! {"billing_request_id":&id},
                doc! {"$set":{"reserved_credits":held}},
            )
            .await
            .unwrap();
    }
    id
}

#[tokio::test]
async fn model_resolution_competing_requests_share_last_daily_slot() {
    let (state, plan, request) = setup().await;
    let db = &state.db;
    for _ in 0..2 {
        hold(&state, &plan, &request, "2", false).await;
        assert_eq!(model_resolution::sweep(db).await.unwrap(), 1);
    }
    for _ in 0..2 {
        hold(&state, &plan, &request, "1", false).await;
    }
    let (a, b) = tokio::join!(model_resolution::sweep(db), model_resolution::sweep(db));
    assert_eq!(a.unwrap() + b.unwrap(), 1);
    assert_eq!(
        db.collection::<Document>("billing_ledger")
            .count_documents(doc! {"movement":"model_writeoff_capped"})
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        db.collection::<Document>(ATTEMPTS)
            .count_documents(doc! {"state":"pending_review","manual_review":true})
            .await
            .unwrap(),
        1
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn model_resolution_exact_caps_and_competing_workers() {
    let (state, plan, request) = setup().await;
    let db = &state.db;
    for amount in ["1", "2", "2"] {
        hold(&state, &plan, &request, amount, false).await;
        assert_eq!(model_resolution::sweep(db).await.unwrap(), 1);
    }
    let fourth = hold(&state, &plan, &request, "0", false).await;
    assert_eq!(model_resolution::sweep(db).await.unwrap(), 0);
    let attempts = db.collection::<Document>(ATTEMPTS);
    assert!(
        attempts
            .find_one(doc! {"_id":fourth,"state":"pending_review","manual_review":true})
            .await
            .unwrap()
            .is_some()
    );
    let id = hold(&state, &plan, &request, "6", true).await;
    let (a, b) = tokio::join!(model_resolution::sweep(db), model_resolution::sweep(db));
    assert_eq!(a.unwrap() + b.unwrap(), 1);
    assert_eq!(
        db.collection::<Document>("billing_ledger")
            .count_documents(doc! {"reference_id":&id})
            .await
            .unwrap(),
        1
    );
    let logs: Vec<_> = db
        .collection::<Document>("audit_log")
        .find(doc! {"event_type":"platform_model_usage_written_off"})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(logs.len(), 4);
    for log in logs {
        assert!(log.contains_key("entry_hash"));
        for secret in [
            "test-direct-secret",
            "private-error-marker",
            &plan.routes[0].credential_service_id,
        ] {
            assert!(!log.to_string().contains(secret));
        }
    }
    let details = billing::startup_diagnostics(db)
        .await
        .unwrap()
        .into_iter()
        .find(|d| d.code == "platform_model_usage_written_off")
        .unwrap()
        .technical_details
        .unwrap();
    assert!(details.contains("category=capped count=3 credits=5"));
    assert!(details.contains("category=uncapped count=1 credits=6"));
    assert_eq!(
        db.collection::<Document>("billing_wallet")
            .count_documents(doc! {"reserved_credits":Credits::ZERO})
            .await
            .unwrap(),
        1
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn model_resolution_daily_credit_boundary_and_legacy_proof() {
    let (state, plan, request) = setup().await;
    let db = &state.db;
    let id = hold(&state, &plan, &request, "5.000000000001", true).await;
    db.collection::<Document>(ATTEMPTS)
        .update_one(doc! {"_id":id}, doc! {"$unset":{"output_possible":""}})
        .await
        .unwrap();
    assert_eq!(model_resolution::sweep(db).await.unwrap(), 0);
    hold(&state, &plan, &request, "5", false).await;
    assert_eq!(model_resolution::sweep(db).await.unwrap(), 1);
    db.drop().await.unwrap();
}

async fn record_writeoff(db: &mongodb::Database, movement: &str, at: chrono::DateTime<Utc>) {
    let mut entry = billing::ledger::exact_entry(
        "test",
        "test",
        movement,
        uuid::Uuid::new_v4().to_string(),
        vec![],
        None,
    );
    entry.created_at = at;
    billing::ledger::append_chained_entry(
        db,
        entry,
        &billing::ledger::TEST_BILLING_LEDGER_HMAC_KEY,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn model_resolution_alert_reports_hourly_pause_and_exact_count() {
    let (state, plan, request) = setup().await;
    let db = &state.db;
    let now = Utc::now();
    record_writeoff(
        db,
        "model_writeoff_uncapped",
        now - chrono::Duration::hours(2),
    )
    .await;
    record_writeoff(db, "model_writeoff_capped", now).await;
    for _ in 0..50 {
        record_writeoff(db, "model_writeoff_uncapped", now).await;
    }
    assert!(diagnostics(db).await.unwrap().is_empty());
    hold(&state, &plan, &request, "1", true).await;
    assert_eq!(model_resolution::sweep(db).await.unwrap(), 1);
    let alert = diagnostics(db).await.unwrap().remove(0);
    assert_eq!(alert.code, "platform_model_usage_pending");
    assert_eq!(alert.severity, billing::DiagnosticSeverity::Action);
    assert!(
        alert.detail.contains(
            "Automatic resolution is paused after 51 uncapped write-offs in the last hour"
        )
    );
    hold(&state, &plan, &request, "1", true).await;
    assert_eq!(model_resolution::sweep(db).await.unwrap(), 0);
    record_writeoff(db, "model_writeoff_uncapped", Utc::now()).await;
    let alert = diagnostics(db).await.unwrap().remove(0);
    assert!(
        alert
            .detail
            .contains("52 uncapped write-offs in the last hour")
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn model_resolution_alert_separates_daily_cap_from_waiting() {
    let (state, plan, request) = setup().await;
    let db = &state.db;
    hold(&state, &plan, &request, "6", false).await;
    assert_eq!(model_resolution::sweep(db).await.unwrap(), 0);
    hold(&state, &plan, &request, "1", false).await;
    hold(&state, &plan, &request, "1", true).await;
    let alert = diagnostics(db).await.unwrap().remove(0);
    assert!(alert.detail.contains("daily cap: 1. Still waiting: 2."));
    assert!(!alert.detail.contains("paused"));
    assert!(
        !alert
            .detail
            .contains("00000000-0000-4000-8000-000000000001")
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn model_resolution_verified_restart_and_brake() {
    let (state, plan, request) = setup().await;
    let db = &state.db;
    let attempts = db.collection::<Document>(ATTEMPTS);
    let id = hold(&state, &plan, &request, "7", false).await;
    attempts
        .update_one(
            doc! {"_id":&id},
            doc! {"$set":{"reason":"executor_lost","executor_generation":"stopped"}},
        )
        .await
        .unwrap();
    db.collection::<Document>("audit_log").insert_one(doc!{"_id":"shutdown","event_type":"backend_shutdown_drain","seq":1_i64,
        "entry_hash":"test","event_data":{"generation":"stopped"},"created_at":bson::DateTime::now()}).await.unwrap();
    let ledger = db.collection::<Document>("billing_ledger");
    for _ in 0..50 {
        record_writeoff(db, "model_writeoff_uncapped", Utc::now()).await;
    }
    assert_eq!(model_resolution::sweep(db).await.unwrap(), 1);
    hold(&state, &plan, &request, "1", false).await;
    hold(&state, &plan, &request, "1", true).await;
    assert_eq!(model_resolution::sweep(db).await.unwrap(), 0);
    assert_eq!(
        attempts
            .count_documents(doc! {"state":"pending_review"})
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        ledger
            .count_documents(doc! {"movement":"model_writeoff_uncapped"})
            .await
            .unwrap(),
        51
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn model_resolution_stream_disconnect_drains_to_final_usage() {
    let (state, plan, mut request) = setup().await;
    request.streaming = true;
    request.body["stream"] = json!(true);
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(events(Native::Responses), "text/event-stream"),
        )
        .mount(&server)
        .await;
    let runtime = Runtime::mocked(&server.uri());
    let ctx = context(&state, &runtime, &Allowed);
    let accepted = dispatch(&ctx, &plan, &request).await.unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    drop(rx);
    ctx.cancel.cancel();
    assert!(consume(&ctx, &plan, accepted, Some(&tx)).await.is_err());
    assert_eq!(
        state
            .db
            .collection::<Document>(ATTEMPTS)
            .count_documents(doc! {"state":"evidence_saved"})
            .await
            .unwrap(),
        1
    );
    assert_eq!(model_resolution::sweep(&state.db).await.unwrap(), 0);
    state.db.drop().await.unwrap();
}
