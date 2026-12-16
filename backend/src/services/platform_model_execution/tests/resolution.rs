use super::*;
use crate::handlers::admin_billing::{WriteOffModelAttempt, write_off_model_attempt};
use crate::mw::auth::{AuthMethod, AuthUser};
use axum::{
    Json,
    extract::{Path, State},
};

async fn reviewer(db: &mongodb::Database, admin: bool) -> AuthUser {
    use crate::{
        models::user::{User, UserType},
        services::role_service,
    };
    role_service::seed_system_roles(db).await.unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let mut user = test_utils::test_user(&id, UserType::Person);
    if admin {
        user.role_ids
            .push(role_service::get_platform_role_ids(db).await.unwrap().admin);
    }
    db.collection::<User>("users")
        .insert_one(user)
        .await
        .unwrap();
    test_utils::test_auth_user(&id)
}

async fn reviewed(
    state: &crate::AppState,
    auth: &AuthUser,
    id: &str,
    reason: &str,
) -> AppResult<String> {
    let result = write_off_model_attempt(
        State(state.clone()),
        auth.clone(),
        Path(id.into()),
        Json(WriteOffModelAttempt {
            reason: reason.into(),
        }),
    )
    .await?;
    assert_eq!(result.attempt_id, id);
    Ok(result.held_credits.clone())
}

#[tokio::test]
async fn model_resolution_reviewed_releases_once_during_brake() {
    let (state, plan, request) = setup().await;
    let db = &state.db;
    let admin = reviewer(db, true).await;
    let id = hold(&state, &plan, &request, "4.817999999999", false).await;
    let grant = "1.000000000001".parse::<Credits>().unwrap();
    let meters = db.collection::<Document>("usage_meter");
    let meter = meters
        .find_one_and_update(
            doc! {"billing_request_id":&id},
            doc! {"$set":{"funding.grant_reservations":[{"grant_id":"grant","amount":grant}]}},
        )
        .await
        .unwrap()
        .unwrap();
    let grants = db.collection::<Document>("credit_grants");
    let now = bson::DateTime::now();
    grants.insert_one(doc! {
        "_id":"grant","batch_id":"batch","recipient_user_id":meter.get_str("billing_owner_id").unwrap(),
        "target_kind":"selected_users","amount_credits":1_i64,"amount":grant,"remaining":grant,"reserved":grant,
        "scope":{"all_services":true,"service_ids":[],"service_slugs":[]},
        "granted_by":"admin","status":"active","created_at":now,"updated_at":now,"issued_ledgered_at":now,
    }).await.unwrap();
    assert_eq!(model_resolution::sweep(db).await.unwrap(), 0);
    let page = list_pending(db, 20, None).await.unwrap();
    assert_eq!(page.items[0].status, "over_cap");
    assert_eq!(page.items[0].held_credits.as_deref(), Some("5.818"));
    for _ in 0..51 {
        record_writeoff(db, "model_writeoff_uncapped", Utc::now()).await;
    }
    for reason in ["Reviewed hold", "Retry"] {
        assert_eq!(
            reviewed(&state, &admin, &id, reason).await.unwrap(),
            "5.818"
        );
    }
    let ledger = db.collection::<Document>("billing_ledger");
    let entries: Vec<_> = ledger
        .find(doc! {"reference_id":&id})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].get_str("movement").unwrap(),
        "model_writeoff_reviewed"
    );
    let postings = entries[0].get_array("postings").unwrap();
    assert_eq!(postings.len(), 2);
    for leg in postings {
        assert_eq!(
            Credits::from_bson(leg.as_document().unwrap()["amount"].clone(), 1).unwrap(),
            "5.818".parse::<Credits>().unwrap()
        );
    }
    let logs: Vec<_> = db
        .collection::<Document>("audit_log")
        .find(doc! {"event_type":"platform_model_usage_written_off"})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(logs.len(), 1);
    let audit = &logs[0];
    assert!(audit.contains_key("entry_hash"));
    assert_eq!(audit.get_str("user_id").unwrap(), admin.user_id.to_string());
    let metadata = audit.get_document("event_data").unwrap();
    assert_eq!(metadata.get_str("category").unwrap(), "reviewed");
    assert_eq!(metadata.get_str("reason").unwrap(), "Reviewed hold");
    assert_eq!(metadata.get_str("attempt_id").unwrap(), id);
    assert!(!audit.to_string().contains("private-error-marker"));
    assert_eq!(
        db.collection::<Document>("billing_wallet")
            .count_documents(doc! {"reserved_credits":Credits::ZERO})
            .await
            .unwrap(),
        1
    );
    assert!(list_pending(db, 20, None).await.unwrap().items.is_empty());
    billing::funding::recover_terminal_releases(db)
        .await
        .unwrap();
    assert_eq!(
        grants
            .count_documents(doc! {"reserved":Credits::ZERO,"remaining":grant})
            .await
            .unwrap(),
        1
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn model_resolution_reviewed_memo_requires_readers_and_preserves_daily_budget() {
    let (state, plan, request) = setup().await;
    let db = &state.db;
    let admin = reviewer(db, true).await;
    let zero = hold(&state, &plan, &request, "0", false).await;
    let replica = security_readiness_service::overlapping_test_replica(db).await;
    security_readiness_service::remove_test_replica_capability(
        db,
        &replica,
        model_resolution::REVIEW_READINESS,
    )
    .await;
    assert!(matches!(
        reviewed(&state, &admin, &zero, "Verified").await,
        Err(AppError::SecurityReadinessUnavailable)
    ));
    db.collection::<Document>("security_replicas")
        .delete_one(doc! {"_id":replica.id})
        .await
        .unwrap();
    assert_eq!(
        reviewed(&state, &admin, &zero, "Verified").await.unwrap(),
        "0"
    );
    let extra = hold(&state, &plan, &request, "6", false).await;
    assert_eq!(
        reviewed(&state, &admin, &extra, "Verified").await.unwrap(),
        "6"
    );
    for amount in ["1", "2", "2"] {
        hold(&state, &plan, &request, amount, false).await;
    }
    assert_eq!(model_resolution::sweep(db).await.unwrap(), 3);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn model_resolution_reviewed_requires_admin_human_and_reason() {
    let (state, plan, request) = setup().await;
    let db = &state.db;
    let id = hold(&state, &plan, &request, "1", false).await;
    let plain = reviewer(db, false).await;
    assert!(matches!(
        reviewed(&state, &plain, &id, "Reviewed").await,
        Err(AppError::Forbidden(_))
    ));
    let admin = reviewer(db, true).await;
    for method in [
        AuthMethod::ApiKey,
        AuthMethod::ServiceAccount,
        AuthMethod::Delegated,
        AuthMethod::AccessToken,
    ] {
        let mut denied = admin.clone();
        denied.auth_method = method;
        if denied.auth_method == AuthMethod::AccessToken {
            denied.oauth_client_id = Some("third-party".into());
        }
        assert_eq!(
            reviewed(&state, &denied, &id, "Reviewed")
                .await
                .unwrap_err()
                .status_code(),
            axum::http::StatusCode::FORBIDDEN
        );
    }
    for reason in ["  ", "invalid\nreason", &"x".repeat(257)] {
        assert!(matches!(
            reviewed(&state, &admin, &id, reason).await,
            Err(AppError::ValidationError(_))
        ));
    }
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
async fn model_resolution_reviewed_pages_and_respects_final_evidence() {
    let (state, plan, request) = setup().await;
    let db = &state.db;
    let admin = reviewer(db, true).await;
    for _ in 0..2 {
        hold(&state, &plan, &request, "1", false).await;
    }
    let first = list_pending(db, 1, None).await.unwrap();
    assert_eq!(first.items.len(), 1);
    assert_eq!(first.items[0].status, "waiting");
    let id = &first.items[0].attempt_id;
    assert!(!serde_json::to_string(&first).unwrap().contains("owner"));
    db.collection::<Document>("usage_meter")
        .update_one(
            doc! {"billing_request_id":id},
            doc! {"$set":{"model_tariff.evidence_digest":"final"}},
        )
        .await
        .unwrap();
    assert!(matches!(
        reviewed(&state, &admin, id, "Reviewed").await,
        Err(AppError::Conflict(_))
    ));
    assert_eq!(
        db.collection::<Document>(ATTEMPTS)
            .count_documents(doc! {"_id":id,"state":"evidence_saved"})
            .await
            .unwrap(),
        1
    );
    let second = list_pending(db, 1, first.next_cursor.as_deref())
        .await
        .unwrap();
    assert_eq!(second.items.len(), 1);
    assert_ne!(second.items[0].attempt_id, *id);
    assert!(second.next_cursor.is_none());
    assert!(list_pending(db, 21, None).await.is_err());
    assert!(list_pending(db, 1, Some("bad")).await.is_err());
    assert_eq!(
        db.collection::<Document>("billing_ledger")
            .count_documents(doc! {"movement":"model_writeoff_reviewed"})
            .await
            .unwrap(),
        0
    );
    db.drop().await.unwrap();
}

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
async fn model_resolution_new_utc_day_rechecks_daily_and_legacy_holds() {
    let (state, plan, request) = setup().await;
    let db = &state.db;
    let attempts = db.collection::<Document>(ATTEMPTS);
    let daily = hold(&state, &plan, &request, "2", false).await;
    let legacy = hold(&state, &plan, &request, "3", false).await;
    let yesterday = bson::DateTime::from_chrono(Utc::now() - chrono::Duration::days(1));
    attempts
        .update_many(doc! {}, doc! {"$set":{"manual_review":true}})
        .await
        .unwrap();
    attempts
        .update_one(
            doc! {"_id":&daily},
            doc! {"$set":{"manual_review_day":yesterday,"manual_review_at":yesterday}},
        )
        .await
        .unwrap();
    assert_eq!(model_resolution::sweep(db).await.unwrap(), 2);
    for id in [daily, legacy] {
        assert_eq!(
            attempts
                .count_documents(doc! {"_id":id,"writeoff_category":"capped"})
                .await
                .unwrap(),
            1
        );
    }
    let deferred = hold(&state, &plan, &request, "1", false).await;
    assert_eq!(model_resolution::sweep(db).await.unwrap(), 0);
    let row = attempts
        .find_one(doc! {"_id":&deferred})
        .await
        .unwrap()
        .unwrap();
    let at = row.get_datetime("manual_review_at").unwrap().to_chrono();
    let day = row.get_datetime("manual_review_day").unwrap().to_chrono();
    assert_eq!(day, at.date_naive().and_hms_opt(0, 0, 0).unwrap().and_utc());
    assert_eq!(model_resolution::sweep(db).await.unwrap(), 0);
    assert_eq!(
        attempts
            .find_one(doc! {"_id":deferred})
            .await
            .unwrap()
            .unwrap(),
        row
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn model_resolution_alert_separates_daily_cap_from_waiting() {
    let (state, plan, request) = setup().await;
    let db = &state.db;
    let id = hold(&state, &plan, &request, "5.818", false).await;
    assert_eq!(model_resolution::sweep(db).await.unwrap(), 0);
    let attempts = db.collection::<Document>(ATTEMPTS);
    let yesterday = bson::DateTime::from_chrono(Utc::now() - chrono::Duration::days(1));
    attempts
        .update_one(
            doc! {"_id":&id},
            doc! {"$set":{"manual_review_day":yesterday}},
        )
        .await
        .unwrap();
    assert_eq!(model_resolution::sweep(db).await.unwrap(), 0);
    assert_eq!(
        attempts
            .count_documents(doc! {"_id":id,"manual_review_day":yesterday,"manual_review":true})
            .await
            .unwrap(),
        1
    );
    hold(&state, &plan, &request, "1", false).await;
    hold(&state, &plan, &request, "1", true).await;
    let alert = diagnostics(db).await.unwrap().remove(0);
    assert!(
        alert
            .detail
            .contains("Above five credits: 1. Awaiting daily budget: 0. Still waiting: 2.")
    );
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
