//! Issue #3207: real transactional admission, parallel funding and task ownership.
use super::*;
use crate::models::{
    billing_wallet::BillingWallet,
    service_billing::{BillingMetric, PlatformUsage},
    usage_meter::UsageStatus,
};
use std::sync::Arc;
use tokio::sync::Barrier;

fn route(ingress: BillingIngress) -> BillingRouteContext {
    BillingRouteContext::new(
        ingress,
        uuid::Uuid::new_v4().to_string(),
        "owner".into(),
        "owner".into(),
        None,
        None,
        Some("service".into()),
        Some("service".into()),
        NodeIntent::Direct,
        "bearer".into(),
        crate::models::usage_meter::CredentialClass::UserOwned,
        BillingMetric::Tokens,
        None,
        false,
    )
    .with_platform_metering(true)
}

async fn setup(name: &str, balance: Credits, rate: Credits, benefits: bool) -> mongodb::Database {
    let db = database(name).await;
    let mut wallet = old_wallet(0);
    wallet.insert("balance_credits", balance);
    db.collection::<Document>("billing_wallet")
        .insert_one(wallet)
        .await
        .unwrap();
    db.collection::<crate::models::user::User>("users")
        .insert_one(crate::test_utils::test_user(
            "owner",
            crate::models::user::UserType::Person,
        ))
        .await
        .unwrap();
    if benefits {
        let mut grant = old_grant(0);
        grant.insert("amount", Credits::from_pico(31).unwrap());
        grant.insert("remaining", Credits::from_pico(31).unwrap());
        grant.insert("reserved", Credits::ZERO);
        db.collection::<Document>("credit_grants")
            .insert_one(grant)
            .await
            .unwrap();
        let now = bson::DateTime::now();
        db.collection::<Document>("usage_allowances").insert_one(doc! {
            "_id":"allowance", "service_id":"service", "service_slug":"service", "metric":"tokens",
            "quantity":20_i64, "recurrence":"daily", "target_kind":"all_users", "target_user_ids":[],
            "is_active":true, "created_by":"admin", "created_at":now, "updated_at":now,
        }).await.unwrap();
    }
    exact_migration::run(&db).await.unwrap();
    if benefits {
        // The canonical exact grant bypasses legacy opening migration. Seed
        // its real issuance posting before it becomes spendable in this test.
        assert!(
            ledger::record_grant_event(
                &db,
                crate::models::billing_ledger::BillingLedgerEventType::GrantIssued,
                "owner",
                "grant",
                Credits::from_pico(31).unwrap(),
                None,
                "grant-issued:grant".into(),
            )
            .await
        );
        assert_accounts(&db).await;
    }
    taxes::seed_test_profiles(&db).await;
    db.collection::<Document>("billing_rate_cache").insert_one(doc! {
        "_id":"platform_tokens:*", "lago_metric_code":"platform_tokens", "model":null,
        "credits_per_unit_micros":0_i64, "credits_per_unit_pico":i64::try_from(rate.pico()).unwrap(),
        "synced_at":bson::DateTime::now(),
    }).await.unwrap();
    db
}

async fn admit(
    db: &mongodb::Database,
    ctx: &BillingRouteContext,
) -> crate::errors::AppResult<meter::MeteredProxyContext> {
    let reservation = reservation::gate_and_reserve(db, Some(&Entitled), ctx, false, 900)
        .await?
        .unwrap();
    Ok(meter::MeteredProxyContext::from_route(ctx)
        .with_funding(true)
        .with_fresh(!reservation.layers.is_empty()))
}

async fn wallet(db: &mongodb::Database) -> BillingWallet {
    db.collection("billing_wallet")
        .find_one(doc! {})
        .await
        .unwrap()
        .unwrap()
}

async fn rows(db: &mongodb::Database) -> Vec<UsageMeterRow> {
    db.collection("usage_meter")
        .find(doc! {})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap()
}

async fn await_release(db: &mongodb::Database) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if rows(db).await.iter().all(|r| r.released) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("last owner must promptly return holds");
}

#[tokio::test]
async fn credit_holds_low_balance_legacy_and_resale_use_input_plus_output() {
    let db = setup(
        "credit_holds_bound",
        Credits::from_whole(100),
        Credits::from_whole(1),
        false,
    )
    .await;
    let large = route(BillingIngress::LlmGateway).with_llm_request_bound(
        "POST",
        "v1/chat/completions",
        Some(br#"{"max_tokens":4096}"#),
        None,
        10 * 1024 * 1024,
    );
    assert!(matches!(
        admit(&db, &large).await,
        Err(crate::errors::AppError::InsufficientCredits)
    ));
    assert!(rows(&db).await.is_empty());
    let small = route(BillingIngress::LlmGateway).with_llm_request_bound(
        "POST",
        "v1/messages",
        Some(br#"{"max_tokens":50}"#),
        None,
        10 * 1024 * 1024,
    );
    let metered = admit(&db, &small).await.unwrap();
    assert_eq!(
        rows(&db).await[0]
            .funding
            .as_ref()
            .unwrap()
            .reserved_quantity,
        Some(small.estimated_quantity(BillingMetric::Tokens))
    );
    meter::mark_forwarded(&db, &metered).await.unwrap();
    meter::settle(
        &db,
        &metered,
        PlatformUsage::llm_completion(0, 7),
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(wallet(&db).await.reserved_credits, Credits::ZERO);
    assert_eq!(
        wallet(&db).await.pending_lago_debits,
        Credits::from_whole(7)
    );
    let mut resale = small;
    resale.resale = Some(crate::models::service_billing::ResaleSpec {
        metric: BillingMetric::Tokens,
        lago_metric_code: "platform_tokens".into(),
    });
    let estimates = reservation::estimate_layer_reservations(&db, &resale, 900)
        .await
        .unwrap();
    assert!(
        estimates
            .iter()
            .all(|r| r.estimated_quantity == resale.estimated_quantity(BillingMetric::Tokens))
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn credit_holds_32_low_balance_admissions_conserve_exact_holds() {
    for round in 0..3 {
        let db = setup(
            &format!("credit_holds_32_{round}"),
            Credits::from_whole(9),
            Credits::from_whole(1),
            false,
        )
        .await;
        let barrier = Arc::new(Barrier::new(32));
        let mut tasks = Vec::new();
        for _ in 0..32 {
            let (db, barrier) = (db.clone(), barrier.clone());
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                admit(&db, &route(BillingIngress::Proxy)).await
            }));
        }
        let mut admitted = Vec::new();
        for task in tasks {
            match task.await.unwrap() {
                Ok(metered) => admitted.push(metered),
                Err(crate::errors::AppError::InsufficientCredits) => {}
                Err(e) => panic!("normal burst must not return busy: {e}"),
            }
        }
        assert_eq!(admitted.len(), 9);
        assert_eq!(wallet(&db).await.reserved_credits, Credits::from_whole(9));
        for metered in admitted {
            meter::fail(&db, &metered, "test_complete").await.unwrap();
        }
        assert_eq!(wallet(&db).await.reserved_credits, Credits::ZERO);
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn credit_holds_interleaved_16_admissions_16_settlements_conserve_benefits_and_carry() {
    let db = setup(
        "credit_holds_interleaved",
        Credits::from_pico(1_000).unwrap(),
        Credits::from_pico(3).unwrap(),
        true,
    )
    .await;
    let mut initial = Vec::new();
    for _ in 0..16 {
        let ctx = route(BillingIngress::Proxy).with_native_text_bound(5, 5, 1);
        let metered = admit(&db, &ctx).await.unwrap();
        meter::mark_forwarded(&db, &metered).await.unwrap();
        initial.push(metered);
    }
    let barrier = Arc::new(Barrier::new(32));
    let mut tasks = Vec::new();
    for metered in initial {
        let (db, barrier) = (db.clone(), barrier.clone());
        tasks.push(tokio::spawn(async move {
            barrier.wait().await;
            meter::settle(
                &db,
                &metered,
                PlatformUsage::llm_completion(0, 7),
                None,
                None,
            )
            .await
            .unwrap_or_else(|error| panic!("interleaved settlement: {error}"));
        }));
    }
    for _ in 0..16 {
        let (db, barrier) = (db.clone(), barrier.clone());
        tasks.push(tokio::spawn(async move {
            barrier.wait().await;
            let metered = admit(
                &db,
                &route(BillingIngress::Proxy).with_native_text_bound(5, 5, 1),
            )
            .await
            .unwrap_or_else(|error| panic!("interleaved admission: {error}"));
            meter::mark_forwarded(&db, &metered).await.unwrap();
            meter::settle(
                &db,
                &metered,
                PlatformUsage::llm_completion(0, 7),
                None,
                None,
            )
            .await
            .unwrap_or_else(|error| panic!("interleaved settlement: {error}"));
            meter::settle(
                &db,
                &metered,
                PlatformUsage::llm_completion(0, 7),
                None,
                None,
            )
            .await
            .unwrap_or_else(|error| panic!("interleaved settlement: {error}"));
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    let saved = rows(&db).await;
    assert_eq!(saved.len(), 32);
    let mut wallet_total = Credits::ZERO;
    let mut lago_quantity = 0_i64;
    for row in &saved {
        assert!(row.released);
        assert_eq!(row.status, UsageStatus::Finalized);
        assert_eq!(row.settlement_attempts, 0);
        let f = row.funding.as_ref().unwrap();
        assert_eq!(
            Credits::checked_sum([
                f.allowance_funded.unwrap(),
                f.grant_funded.unwrap(),
                f.wallet_funded.unwrap()
            ])
            .unwrap(),
            Credits::from_pico(21).unwrap()
        );
        wallet_total = wallet_total.checked_add(f.wallet_funded.unwrap()).unwrap();
        lago_quantity += f.lago_billable_quantity_micros.unwrap();
    }
    assert_eq!(wallet(&db).await.reserved_credits, Credits::ZERO);
    assert_eq!(wallet(&db).await.pending_lago_debits, wallet_total);
    let grant: CreditGrant = db
        .collection("credit_grants")
        .find_one(doc! {})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(grant.reserved, Credits::ZERO);
    let periods: Vec<crate::models::usage_allowance_period::UsageAllowancePeriod> = db
        .collection("usage_allowance_periods")
        .find(doc! {})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert!(periods.iter().all(|p| p.reserved_quantity == 0));
    assert_eq!(lago_quantity as i128, wallet_total.pico() * 1_000_000 / 3);
    assert!(
        ledger::verify_chain(&db, &ledger::TEST_BILLING_LEDGER_HMAC_KEY, None, None, None)
            .await
            .unwrap()
            .break_info
            .is_none()
    );
    usage_delivery::ensure_indexes(&db).await.unwrap();
    db.collection::<Document>("usage_meter").update_many(doc! {}, doc! {"$set":{"updated_at":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::minutes(5))}}).await.unwrap();
    let provider = Arc::new(crate::billing_integration_tests::FakeLago::default());
    let worker = reconcile::BillingReconciler::new(
        db.clone(),
        Some(provider.clone()),
        Arc::new(crate::test_utils::test_app_config()),
    );
    let expected_events = saved
        .iter()
        .filter(|r| {
            r.funding
                .as_ref()
                .unwrap()
                .lago_billable_quantity_micros
                .unwrap()
                > 0
        })
        .count();
    assert_eq!(
        worker.push_usage_for_test().await.unwrap().pushed,
        expected_events as u64
    );
    assert_eq!(worker.push_usage_for_test().await.unwrap().pushed, 0);
    assert_eq!(
        provider
            .recorded_events
            .load(std::sync::atomic::Ordering::SeqCst),
        expected_events
    );
    assert!(rows(&db).await.iter().all(|r| r.lago_acked));
    let receipts: Vec<crate::models::billing_usage_delivery::BillingUsageDelivery> = db
        .collection("billing_usage_deliveries")
        .find(doc! {})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(receipts.len(), expected_events);
    for receipt in receipts {
        let row = saved
            .iter()
            .find(|r| r.transaction_id == receipt.transaction_id)
            .unwrap();
        let event = LagoEvent::from_usage_row(row, Some("subscription".into())).unwrap();
        assert_eq!(receipt.properties.quantity, event.properties.quantity);
    }
    assert_accounts(&db).await;
    db.drop().await.unwrap();
}

#[tokio::test]
async fn credit_holds_last_clone_releases_unforwarded_and_settled_drop_is_quiet() {
    let db = setup(
        "credit_holds_drop",
        Credits::from_whole(10),
        Credits::from_whole(1),
        false,
    )
    .await;
    let metered = admit(&db, &route(BillingIngress::Proxy))
        .await
        .unwrap()
        .with_hold_lease(&db);
    let clone = metered.clone();
    drop(metered);
    tokio::task::yield_now().await;
    assert_eq!(wallet(&db).await.reserved_credits, Credits::from_whole(1));
    let task = tokio::spawn(async move {
        let _owner = clone;
        std::future::pending::<()>().await;
    });
    task.abort();
    let _ = task.await;
    await_release(&db).await;
    assert_eq!(rows(&db).await[0].status, UsageStatus::Failed);
    assert_eq!(wallet(&db).await.reserved_credits, Credits::ZERO);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn credit_holds_task_exit_on_live_generation_ends_each_ordinary_ingress_once() {
    for ingress in [
        BillingIngress::Proxy,
        BillingIngress::LlmGateway,
        BillingIngress::LlmProvider,
        BillingIngress::Mcp,
        BillingIngress::SshExec,
    ] {
        let db = setup(
            "credit_holds_task_exit",
            Credits::from_whole(10),
            Credits::from_whole(1),
            false,
        )
        .await;
        crate::services::security_readiness_service::ready_test_replica(&db).await;
        db.collection::<Document>("usage_meter")
            .create_index(
                mongodb::IndexModel::builder()
                    .keys(doc! {"billing_request_id":1})
                    .build(),
            )
            .await
            .unwrap();
        let ctx = route(ingress);
        let metered = admit(&db, &ctx).await.unwrap().with_hold_lease(&db);
        meter::mark_forwarded(&db, &metered).await.unwrap();
        meter::fail(&db, &metered, "transport_error_after_dispatch")
            .await
            .unwrap();
        drop(metered);
        await_release(&db).await;
        assert_eq!(wallet(&db).await.reserved_credits, Credits::ZERO);
        assert_eq!(rows(&db).await[0].quantity, Some(0));
        let audit = db
            .collection::<Document>("audit_log")
            .find_one(doc! {"event_type":"billing_unknown_request_ended"})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            audit
                .get_document("event_data")
                .unwrap()
                .get_str("exit_cause")
                .unwrap(),
            "owner_task_exited"
        );
        meter::settle(
            &db,
            &meter::MeteredProxyContext::from_route(&ctx),
            PlatformUsage::llm_completion(0, 5),
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(rows(&db).await[0].quantity, Some(0));
        assert_eq!(
            db.collection::<Document>("audit_log")
                .count_documents(doc! {"event_type":"billing_unknown_request_ended"})
                .await
                .unwrap(),
            1
        );
        crate::services::security_readiness_service::stop_test_replica(&db).await;
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn credit_holds_task_exit_promotes_recorded_final_checkpoint_before_waive() {
    let db = setup(
        "credit_holds_checkpoint",
        Credits::from_whole(10),
        Credits::from_whole(1),
        false,
    )
    .await;
    crate::services::security_readiness_service::ready_test_replica(&db).await;
    let metered = admit(&db, &route(BillingIngress::LlmGateway))
        .await
        .unwrap()
        .with_hold_lease(&db);
    meter::mark_forwarded(&db, &metered).await.unwrap();
    let mut checkpoint = usage_checkpoint::StreamCheckpoints::new(&db, &metered, true, 600);
    checkpoint.observe_value(None, &serde_json::json!({"choices":[], "usage":{"prompt_tokens":2,"completion_tokens":3,"total_tokens":5}})).await;
    assert!(
        rows(&db).await[0]
            .usage_checkpoint
            .as_ref()
            .unwrap()
            .final_report
    );
    drop(metered);
    await_release(&db).await;
    assert_eq!(rows(&db).await[0].quantity, Some(5));
    assert_eq!(
        wallet(&db).await.pending_lago_debits,
        Credits::from_whole(5)
    );
    assert_eq!(wallet(&db).await.reserved_credits, Credits::ZERO);
    assert_eq!(
        db.collection::<Document>("audit_log")
            .count_documents(doc! {"event_type":"billing_unknown_request_ended"})
            .await
            .unwrap(),
        0
    );
    crate::services::security_readiness_service::stop_test_replica(&db).await;
    db.drop().await.unwrap();
}

#[tokio::test]
async fn credit_holds_idempotent_open_does_not_own_another_tasks_hold() {
    let f = crate::billing_integration_tests::usage_checkpoints::Fixture::new().await;
    let original = f.open(true).await;
    let replay = f
        .service
        .open(original.route.as_ref().unwrap())
        .await
        .unwrap()
        .with_hold_lease(&f.db);
    f.count();
    drop(replay);
    tokio::task::yield_now().await;
    assert_eq!(
        f.count(),
        0,
        "reused request identity must not spawn cleanup"
    );
    assert!(!f.row().await.released);
    f.service
        .settle(&original, PlatformUsage::llm_completion(0, 3), None, None)
        .await
        .unwrap();
    drop(original);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn credit_holds_successful_settlement_disarms_without_database_commands_on_drop() {
    let f = crate::billing_integration_tests::usage_checkpoints::Fixture::new().await;
    let initial = f.open(true).await;
    // The fresh context is armed at admission in production, before forwarding.
    // This test arms before its explicit second forwarding call to measure drop only.
    let metered = initial.with_hold_lease(&f.db);
    f.service.mark_forwarded(&metered).await.unwrap();
    f.service
        .settle(&metered, PlatformUsage::llm_completion(0, 3), None, None)
        .await
        .unwrap();
    f.count();
    drop(metered);
    tokio::task::yield_now().await;
    assert_eq!(f.count(), 0);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn credit_holds_last_hard_failure_dead_letters_and_retains_the_known_hold() {
    let db = setup(
        "credit_holds_hard_failure",
        Credits::from_whole(10),
        Credits::from_whole(1),
        false,
    )
    .await;
    let ctx = route(BillingIngress::Proxy);
    let metered = admit(&db, &ctx).await.unwrap();
    meter::mark_forwarded(&db, &metered).await.unwrap();
    // A corrupt stored rate plus recorded usage overflows exact arithmetic.
    // This is a hard data failure, independent of pricing or resource waits.
    db.collection::<Document>("usage_meter")
        .update_one(
            doc! {"billing_request_id": &ctx.billing_request_id},
            doc! {"$set": {
                "settlement_attempts": reservation::MAX_SETTLEMENT_ATTEMPTS - 1,
                "funding.settlement_rate": Credits::from_whole(1_000_000_000_000),
            }},
        )
        .await
        .unwrap();
    let finalized = meter::persist_settlement_intent(
        &db,
        &metered,
        PlatformUsage::llm_completion(0, i64::MAX),
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        finalized[0].settlement_attempts,
        reservation::MAX_SETTLEMENT_ATTEMPTS - 1
    );
    let error = meter::settle_persisted(&db, finalized).await.unwrap_err();
    assert!(!recovery_batch::is_wait(&error), "{error}");
    let saved = rows(&db).await;
    assert_eq!(saved[0].status, UsageStatus::DeadLetter);
    assert_eq!(
        saved[0].settlement_attempts,
        reservation::MAX_SETTLEMENT_ATTEMPTS
    );
    assert_eq!(saved[0].quantity, Some(i64::MAX));
    assert!(saved[0].settlement_next_retry_at.is_none());
    assert!(!saved[0].released);
    assert_eq!(wallet(&db).await.reserved_credits, Credits::from_whole(1));
    assert_eq!(wallet(&db).await.pending_lago_debits, Credits::ZERO);
    db.drop().await.unwrap();
}

async fn unfinished_helper_lock(db: &mongodb::Database) {
    let mut holder = usage("helper-holder");
    holder.insert("status", "forwarded");
    holder.insert("quantity", 0_i64);
    holder.remove("funding");
    db.collection::<Document>("usage_meter")
        .insert_one(holder)
        .await
        .unwrap();
    db.collection::<Document>("billing_wallet").update_one(doc! {}, doc! {"$set": {
        "active_settlement": {"row_id":"helper-holder", "reserved_credits":Credits::ZERO,
            "actual_credits":Credits::ZERO, "applied":true, "updated_at":bson::DateTime::now()}
    }}).await.unwrap();
}

#[tokio::test]
async fn credit_holds_helper_race_retries_and_lock_waits_never_dead_letter() {
    let db = setup(
        "credit_holds_helper_wait",
        Credits::from_whole(10),
        Credits::from_whole(1),
        false,
    )
    .await;
    let metered = admit(&db, &route(BillingIngress::Proxy)).await.unwrap();
    meter::mark_forwarded(&db, &metered).await.unwrap();
    unfinished_helper_lock(&db).await;
    let finalized = meter::persist_settlement_intent(
        &db,
        &metered,
        PlatformUsage::llm_completion(0, 1),
        None,
        None,
    )
    .await
    .unwrap();
    // More waits than the normal failure budget must never exhaust it.
    for _ in 0..=reservation::MAX_SETTLEMENT_ATTEMPTS {
        let error = meter::settle_persisted(&db, finalized.clone())
            .await
            .unwrap_err();
        assert!(recovery_batch::is_wait(&error), "{error}");
        let row: UsageMeterRow = db
            .collection("usage_meter")
            .find_one(doc! {"_id":&finalized[0].id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.settlement_attempts, 0);
        assert_eq!(row.status, UsageStatus::Finalized);
    }
    let next = route(BillingIngress::Proxy);
    let admission = tokio::spawn({
        let db = db.clone();
        async move { admit(&db, &next).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert!(
        !admission.is_finished(),
        "helper must wait for its unfinished row"
    );
    db.collection::<Document>("usage_meter")
        .update_one(
            doc! {"_id":"helper-holder"},
            doc! {"$set":{"released":true,"status":"finalized"}},
        )
        .await
        .unwrap();
    let next = admission.await.unwrap().unwrap();
    meter::settle_persisted(&db, finalized).await.unwrap();
    meter::fail(&db, &next, "test_complete").await.unwrap();
    assert_eq!(wallet(&db).await.reserved_credits, Credits::ZERO);
    assert_eq!(
        wallet(&db).await.pending_lago_debits,
        Credits::from_whole(1)
    );
    db.drop().await.unwrap();
}
