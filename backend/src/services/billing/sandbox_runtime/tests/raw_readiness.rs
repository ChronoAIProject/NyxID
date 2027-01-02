use super::{raw_finance::settlement_assertions::SettlementState, *};
use crate::{
    models::{
        sandbox_usage::policy_epoch::COLLECTION_NAME as POLICY_EPOCHS,
        security_capability_activation::COLLECTION_NAME as ROLLOUTS,
    },
    services::{
        billing::sandbox_usage::{self, Config, fleet::CAPABILITY, validation},
        security_readiness_service as readiness,
    },
};
use serde_json::json;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path, query_param},
};

#[tokio::test]
async fn raw_usage_defaults_off_without_workers_or_provider_requests() {
    let f = fixture("sandbox_raw_usage_defaults_off").await;
    let config = f.billing.config.clone();
    let server = MockServer::start().await;
    let lago = Arc::new(LagoClient::new(server.uri(), Uuid::new_v4().to_string()).unwrap());
    let billing = Arc::new(BillingService::new_with_lago(
        f.db.clone(),
        config.clone(),
        lago,
    ));

    billing.check_sandbox_usage_debit().await.unwrap();
    assert!(validation::spawn(&f.db, &config).is_none());
    assert!(!config.sandbox_usage.debit_enabled());
    assert!(server.received_requests().await.unwrap().is_empty());
    f.db.drop().await.unwrap();
}

// The fixture's first epoch is at 1,000 ms. Keep the epoch on a whole
// second and vary activation by a millisecond to test the exact cutoff.
pub(super) async fn set_activation_lead(f: &Fixture, lead_ms: i64) {
    let since = bson::DateTime::from_millis(1_000 - lead_ms);
    let result =
        f.db.collection::<Document>(ROLLOUTS)
            .update_one(
                doc! {"capability":CAPABILITY},
                doc! {"$set":{"active_since":since}},
            )
            .await
            .unwrap();
    assert_eq!(result.matched_count, 1);
}

#[tokio::test]
async fn first_debit_starts_ten_minutes_after_activation_before_the_receiver() {
    let mut f = fixture("sandbox_first_debit").await;
    Arc::make_mut(&mut f.billing.config).sandbox_usage =
        Config::test_ingest(raw_custody::NAMESPACE);
    f.billing.check_sandbox_usage_debit().await.unwrap();
    readiness::ready_test_replica(&f.db).await;
    readiness::stop_test_replica(&f.db).await;
    set_activation_lead(&f, 600_000).await;
    select_payer(&f).await;
    raw_finance::setup_epoch(&f, &Uuid::new_v4().to_string(), &"a".repeat(64)).await;

    Arc::make_mut(&mut f.billing.config).sandbox_usage.debit = true;
    f.billing.check_sandbox_usage_debit().await.unwrap();
    assert_eq!(f.provider.wallet_checks.load(Ordering::SeqCst), 1);
    let (f, router, token) = standing::configure(f).await;
    let path = format!("/standing/{}", f.owner);
    let read = || raw_custody::call_raw(&router, Some(&token), "GET", &path, vec![]);
    assert_eq!(read().await.0, axum::http::StatusCode::NOT_FOUND);
    standing::enable(&f).await;
    select_payer(&f).await;
    assert_eq!(read().await.1["reason_code"], "ok");
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn debit_start_requires_activation_and_checks_the_first_epoch_across_producers() {
    let f = fixture("sandbox_first_epoch_cutoff").await;
    let (_, billing) = raw_finance::setup_authority(&f).await;
    raw_finance::setup_epoch(&f, &Uuid::new_v4().to_string(), &"a".repeat(64)).await;
    let epochs = f.db.collection::<Document>(POLICY_EPOCHS);
    let mut later = epochs.find_one(doc! {}).await.unwrap().unwrap();
    epochs
        .update_one(
            doc! {},
            doc! {"$set":{"producer_namespace":"earlier-producer"}},
        )
        .await
        .unwrap();
    later.remove("_id");
    later.insert("policy_epoch", "later");
    later.insert("effective_at_ms", 61_000_i64);
    epochs.insert_one(later).await.unwrap();

    let before = SettlementState::capture(&f).await;
    set_activation_lead(&f, 599_999).await;
    assert_eq!(
        billing.check_sandbox_usage_debit().await,
        Err(sandbox_usage::DebitCheck::Retry(
            "fleet activation or epoch cutoff"
        ))
    );
    assert_eq!(f.provider.wallet_checks.load(Ordering::SeqCst), 0);

    // The same timeline passes at equality. Removing only the v5 record
    // must block debit before a second provider check.
    set_activation_lead(&f, 600_000).await;
    billing.check_sandbox_usage_debit().await.unwrap();
    let removed =
        f.db.collection::<Document>(ROLLOUTS)
            .delete_one(doc! {"capability":CAPABILITY})
            .await
            .unwrap();
    assert_eq!(removed.deleted_count, 1);
    assert_eq!(
        billing.check_sandbox_usage_debit().await,
        Err(sandbox_usage::DebitCheck::Retry(
            "fleet activation or epoch cutoff"
        ))
    );
    assert_eq!(f.provider.wallet_checks.load(Ordering::SeqCst), 1);
    before.assert_unchanged(&f).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_debit_readiness_requires_policy_and_exact_provider_readback() {
    let f = fixture("sandbox_debit_readiness").await;
    let server = MockServer::start().await;
    let lago = Arc::new(LagoClient::new(server.uri(), Uuid::new_v4().to_string()).unwrap());
    let mut config = (*f.billing.config).clone();
    config.sandbox_usage = Config::test_ingest(raw_custody::NAMESPACE);
    let original = SettlementState::capture(&f).await;
    let disabled =
        BillingService::new_with_lago(f.db.clone(), Arc::new(config.clone()), lago.clone());
    disabled.check_sandbox_usage_debit().await.unwrap();
    original.assert_unchanged(&f).await;

    config.sandbox_usage.debit = true;
    select_payer(&f).await;
    let enabled = BillingService::new_with_lago(f.db.clone(), Arc::new(config), lago);
    assert_eq!(
        enabled.check_sandbox_usage_debit().await,
        Err(sandbox_usage::DebitCheck::Retry(
            "effective policy or payer"
        ))
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    original.assert_unchanged(&f).await;

    readiness::ready_test_replica(&f.db).await;
    readiness::stop_test_replica(&f.db).await;
    set_activation_lead(&f, 600_000).await;
    raw_finance::setup_epoch(&f, "00000000-0000-4000-8000-000000000001", &"a".repeat(64)).await;

    // A more recent epoch for someone else cannot select a provider wallet.
    let epochs = f.db.collection::<Document>(POLICY_EPOCHS);
    let mut other = epochs.find_one(doc! {}).await.unwrap().unwrap();
    other.remove("_id");
    other.insert("account_ref", Uuid::new_v4().to_string());
    other.insert("effective_at_ms", 2000_i64);
    other.insert("policy_epoch", "another-epoch");
    epochs.insert_one(other).await.unwrap();

    let wallet_response = |currency| {
        ResponseTemplate::new(200).set_body_json(json!({"wallets":[{
            "lago_id":"test-wallet", "external_customer_id":f.owner,
            "status":"active", "currency":currency, "rate_amount":"1",
        }]}))
    };
    let wrong_currency = Mock::given(method("GET"))
        .and(path("/api/v1/wallets"))
        .and(query_param("external_customer_id", f.owner.as_str()))
        .respond_with(wallet_response("EUR"))
        .expect(1)
        .mount_as_scoped(&server)
        .await;
    assert_eq!(
        enabled.check_sandbox_usage_debit().await,
        Err(sandbox_usage::DebitCheck::Retry("provider wallet"))
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    original.assert_unchanged(&f).await;
    drop(wrong_currency);
    Mock::given(method("GET"))
        .and(path("/api/v1/wallets"))
        .and(query_param("external_customer_id", f.owner.as_str()))
        .respond_with(wallet_response("USD"))
        .expect(2)
        .mount(&server)
        .await;

    let card = super::super::super::sandbox_rates::effective(&f.db, Utc::now())
        .await
        .unwrap();
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/customers/{}", f.owner)))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"customer":{
            "external_id":f.owner, "applicable_timezone":"UTC",
        }})))
        .expect(2)
        .mount(&server)
        .await;
    for price in &card.prices {
        let code = &price.lago_metric_code;
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/billable_metrics/{code}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"billable_metric":{
                "code":code, "aggregation_type":"sum_agg", "field_name":"quantity", "recurring":false,
            }})))
            .expect(2)
            .mount(&server)
            .await;
    }
    let mut charges: Vec<_> = card
        .prices
        .iter()
        .map(|price| {
            json!({
                "billable_metric_code":price.lago_metric_code, "charge_model":"standard",
                "pay_in_advance":false, "invoiceable":true, "prorated":false, "min_amount_cents":0,
                "properties":{"amount":price.credits_per_unit.to_string()},
            })
        })
        .collect();
    let subscription_response = |charges: &[serde_json::Value]| {
        ResponseTemplate::new(200).set_body_json(json!({"subscription":{
            "external_id":"test-subscription", "external_customer_id":f.owner,
            "status":"active", "billing_time":"calendar", "plan_code":card.plan_code,
            "plan":{"code":card.plan_code,"amount_currency":"USD","interval":"monthly","charges":charges},
        }}))
    };
    let exact = Mock::given(method("GET"))
        .and(path("/api/v1/subscriptions/test-subscription"))
        .respond_with(subscription_response(&charges))
        .expect(1)
        .mount_as_scoped(&server)
        .await;
    enabled.check_sandbox_usage_debit().await.unwrap();
    original.assert_unchanged(&f).await;
    drop(exact);

    charges[0]["properties"]["amount"] = json!("1");
    Mock::given(method("GET"))
        .and(path("/api/v1/subscriptions/test-subscription"))
        .respond_with(subscription_response(&charges))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(
        enabled.check_sandbox_usage_debit().await,
        Err(sandbox_usage::DebitCheck::Retry("provider prices"))
    );
    original.assert_unchanged(&f).await;
    let changed_card = super::super::super::sandbox_rates::effective(&f.db, Utc::now())
        .await
        .unwrap();
    assert_eq!(changed_card.sync_status, PricingSyncStatus::Failed);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_schema_migration_is_explicit_and_installs_unique_indexes() {
    use crate::models::sandbox_usage::{
        application::COLLECTION_NAME as APPLICATIONS,
        completeness::COLLECTION_NAME as COMPLETENESS, event::COLLECTION_NAME as EVENTS,
        fact_head::COLLECTION_NAME as FACT_HEADS, stream::COLLECTION_NAME as STREAMS,
    };
    use futures::TryStreamExt;
    use mongodb::event::{EventHandler, command::CommandEvent};

    let seen = Arc::new(Mutex::new(Vec::new()));
    let capture = seen.clone();
    let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
        "sandbox_explicit_schema",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event {
                let target = event.command.get_str(&event.command_name).ok();
                if matches!(
                    target,
                    Some(EVENTS | STREAMS | COMPLETENESS | APPLICATIONS | FACT_HEADS)
                ) || event.command_name == "createIndexes"
                    && event
                        .command
                        .get_array("indexes")
                        .ok()
                        .is_some_and(|indexes| {
                            indexes.iter().any(|entry| {
                                entry
                                    .as_document()
                                    .and_then(|index| index.get_str("name").ok())
                                    == Some("raw_sandbox_wallet_delivery")
                            })
                        })
                {
                    capture.lock().unwrap().push(event.command_name);
                }
            }
        }),
    )
    .await;
    crate::db::ensure_indexes(&db).await.unwrap();
    assert!(seen.lock().unwrap().is_empty());
    assert!(sandbox_usage::schema::require_ready(&db).await.is_err());
    sandbox_usage::schema::migrate(&db).await.unwrap();
    sandbox_usage::schema::require_ready(&db).await.unwrap();
    for (name, keys) in [
        (
            "epoch_application",
            doc! {"producer_namespace":1,"fact_id":1,"evidence_revision":1,"metric":1,"policy_epoch":1},
        ),
        (
            "fact_revision_application",
            doc! {"producer_namespace":1,"fact_id":1,"evidence_revision":1,"metric":1},
        ),
    ] {
        let indexes = db
            .collection::<Document>(APPLICATIONS)
            .list_indexes()
            .await
            .unwrap();
        let definitions = indexes.try_collect::<Vec<_>>().await.unwrap();
        assert!(definitions.into_iter().any(|index| index.keys == keys
            && index.options.is_some_and(
                |options| options.name.as_deref() == Some(name) && options.unique == Some(true)
            )));
    }
    db.drop().await.unwrap();
}
