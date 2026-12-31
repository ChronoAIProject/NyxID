use super::{raw_finance::settlement_assertions::SettlementState, *};
use crate::{
    models::sandbox_usage::{
        policy_epoch::COLLECTION_NAME as POLICY_EPOCHS,
        prepaid_policy::COLLECTION_NAME as PREPAID_POLICIES,
    },
    services::billing::sandbox_usage::{self, Config, Error, validation},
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

    billing.prepare_sandbox_usage_debit().await.unwrap();
    assert!(validation::spawn(&f.db, &config).is_none());
    assert!(!config.sandbox_usage.debit_enabled());
    assert!(server.received_requests().await.unwrap().is_empty());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_debit_readiness_requires_policy_and_exact_provider_readback() {
    let f = fixture("sandbox_debit_readiness").await;
    let server = MockServer::start().await;
    let lago = Arc::new(LagoClient::new(server.uri(), Uuid::new_v4().to_string()).unwrap());
    let mut config = (*f.billing.config).clone();
    config.sandbox_usage = Config::test_ingest("fixture-producer");
    let original = SettlementState::capture(&f).await;
    let disabled =
        BillingService::new_with_lago(f.db.clone(), Arc::new(config.clone()), lago.clone());
    disabled.prepare_sandbox_usage_debit().await.unwrap();
    original.assert_unchanged(&f).await;

    config.sandbox_usage.debit = true;
    crate::services::billing::sandbox_runtime::tests::select_payer(&f).await;
    let enabled = BillingService::new_with_lago(f.db.clone(), Arc::new(config), lago);
    assert!(matches!(
        enabled.prepare_sandbox_usage_debit().await,
        Err(Error::Unavailable)
    ));
    assert!(server.received_requests().await.unwrap().is_empty());
    original.assert_unchanged(&f).await;

    f.db.collection::<Document>(POLICY_EPOCHS)
        .insert_one(doc! {
            "account_ref":&f.owner, "service_id":&f.service.id,
            "producer_namespace":"fixture-producer", "policy_epoch":"fixture-epoch",
            "effective_at_ms":1000_i64, "stream_fences":[{
                "stream_id":"00000000-0000-4000-8000-000000000001",
                "sequence":1_i64, "digest":"a".repeat(64),
            }],
        })
        .await
        .unwrap();
    f.db.collection::<Document>(PREPAID_POLICIES)
        .insert_one(doc! {
            "schema_version":1, "policy_version":"fixture-policy", "currency":"USD",
            "service_id":&f.service.id, "buffer_credits":Credits::from_whole(5),
            "effective_at_ms":0_i64, "revision":1_i64,
        })
        .await
        .unwrap();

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
    assert!(matches!(
        enabled.prepare_sandbox_usage_debit().await,
        Err(Error::Unavailable)
    ));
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
    enabled.prepare_sandbox_usage_debit().await.unwrap();
    original.assert_unchanged(&f).await;
    drop(exact);

    charges[0]["properties"]["amount"] = json!("1");
    Mock::given(method("GET"))
        .and(path("/api/v1/subscriptions/test-subscription"))
        .respond_with(subscription_response(&charges))
        .expect(1)
        .mount(&server)
        .await;
    assert!(matches!(
        enabled.prepare_sandbox_usage_debit().await,
        Err(Error::Unavailable)
    ));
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
