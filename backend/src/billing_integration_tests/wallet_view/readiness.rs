use super::*;
use crate::models::billing_wallet_setup::{
    BillingWalletSetup, COLLECTION_NAME as SETUPS, SetupFailure,
};

pub(super) const READINESS: &str = "/api/v1/billing/wallet/readiness";

#[tokio::test]
async fn readiness_accounting_cutover_reports_pending_before_exposing_a_stored_wallet() {
    let db = connect_test_database("readiness_accounting").await.unwrap();
    db.collection::<Document>("billing_migrations")
        .delete_one(doc! {"_id":"exact-v2"})
        .await
        .unwrap();
    let owner = insert_owner(&db).await;
    insert_wallet(&db, &owner).await;
    let lago = Arc::new(NoLago::default());
    let state = view_state(db.clone(), lago.clone());
    let before = financial_state(&db).await;
    let result = crate::services::billing::wallet_setup::readiness(&db, &state.billing, &owner)
        .await
        .unwrap();
    assert_eq!(result.status, "provisioning");
    assert_eq!(result.reason, Some("accounting_not_ready"));
    assert!(result.wallet.is_none());
    assert_eq!(financial_state(&db).await, before);
    lago.assert_unused();
}

#[tokio::test]
async fn readiness_reads_preserve_absence_and_ready_exact_zero_without_provider_or_queue_writes() {
    let db = connect_test_database("readiness_projection").await.unwrap();
    let owner = insert_owner(&db).await;
    let lago = Arc::new(NoLago::default());
    let state = view_state(db.clone(), lago.clone());
    let token = route_access_token(&state, &owner);
    let app = mounted_app(&state);
    let before = financial_state(&db).await;
    for _ in 0..3 {
        let response = app
            .clone()
            .oneshot(route_request(Method::GET, READINESS, &token, Body::empty()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "private, no-store");
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(
            body,
            json!({"status":"provisioning","reason":"setup_pending","retryable":true,"retry_after_seconds":5,"wallet":null})
        );
        assert_eq!(financial_state(&db).await, before);
    }
    let wallet = insert_wallet(&db, &owner).await;
    db.collection::<Document>(BILLING_WALLET)
        .update_one(
            doc! {"_id":wallet.id},
            doc! {"$set":{
                "balance_credits":bson::Bson::Decimal128("0".parse().unwrap()),
                "reserved_credits":bson::Bson::Decimal128("0".parse().unwrap()),
                "pending_lago_debits":bson::Bson::Decimal128("0".parse().unwrap()),
                "pending_topup_expiry_credits":bson::Bson::Decimal128("0".parse().unwrap())
            }},
        )
        .await
        .unwrap();
    let before = financial_state(&db).await;
    let (status, body) = read(&app, READINESS, Some(&token)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ready");
    assert_eq!(body["reason"], Value::Null);
    assert_eq!(body["retryable"], false);
    assert_eq!(body["retry_after_seconds"], Value::Null);
    assert_eq!(body["wallet"]["created"], false);
    assert_eq!(body["wallet"]["balance"], "0");
    assert_eq!(body["wallet"]["available"], "0");
    assert_eq!(financial_state(&db).await, before);
    lago.assert_unused();
}

#[tokio::test]
async fn readiness_failure_advice_and_owner_query_are_safe_read_only() {
    let db = connect_test_database("readiness_failure").await.unwrap();
    let owner = insert_owner(&db).await;
    let lago = Arc::new(NoLago::default());
    let state = view_state(db.clone(), lago.clone());
    let token = route_access_token(&state, &owner);
    let app = mounted_app(&state);
    let now = Utc::now();
    db.collection::<BillingWalletSetup>(SETUPS)
        .insert_one(BillingWalletSetup {
            id: Uuid::new_v4().to_string(),
            owner_id: owner.clone(),
            attempts: 10,
            failure: Some(SetupFailure::ProviderUnavailable),
            next_attempt_at: now + Duration::minutes(5),
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    let before = financial_state(&db).await;
    let (status, body) = read(&app, READINESS, Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"status":"failed","reason":"provider_unavailable","retryable":true,"retry_after_seconds":60,"wallet":null})
    );
    assert_eq!(
        read(&app, &format!("{READINESS}?owner_id={owner}"), Some(&token))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        read(&app, READINESS, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(financial_state(&db).await, before);
    lago.assert_unused();
}

#[tokio::test]
async fn readiness_configuration_rollout_and_accounting_states_do_not_dispatch() {
    let db = connect_test_database("readiness_gates").await.unwrap();
    let owner = insert_owner(&db).await;
    let lago = Arc::new(NoLago::default());
    let state = view_state(db.clone(), lago.clone());
    let result = crate::services::billing::wallet_setup::readiness(&db, &state.billing, &owner)
        .await
        .unwrap();
    assert_eq!(result.status, "provisioning");
    assert_eq!(
        crate::services::billing::wallet_setup::readiness(&db, &state.billing, "missing")
            .await
            .unwrap()
            .status,
        "not_eligible"
    );
    let mut config = state.config.clone();
    config.billing_enabled = false;
    let disabled =
        BillingService::new_with_lago(db.clone(), Arc::new(config.clone()), lago.clone());
    assert_eq!(
        crate::services::billing::wallet_setup::readiness(&db, &disabled, &owner)
            .await
            .unwrap()
            .reason,
        Some("billing_disabled")
    );
    config.billing_enabled = true;
    config.lago_api_url = None;
    config.lago_api_key = None;
    let absent = BillingService::new(db.clone(), Arc::new(config));
    assert_eq!(
        crate::services::billing::wallet_setup::readiness(&db, &absent, &owner)
            .await
            .unwrap()
            .reason,
        Some("provider_not_configured")
    );
    flags::set_platform_override(
        &db,
        flags::BILLING_FLAG_KEY,
        &flags::FlagTarget::Global,
        false,
        "test",
    )
    .await
    .unwrap();
    assert_eq!(
        crate::services::billing::wallet_setup::readiness(&db, &state.billing, &owner)
            .await
            .unwrap()
            .reason,
        Some("rollout_disabled")
    );
    lago.assert_unused();
}
