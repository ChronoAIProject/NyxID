use mongodb::bson::{DateTime as BsonDateTime, Document};
use serde_json::json;

use crate::models::{
    billing_ledger::COLLECTION_NAME as LEDGER, billing_wallet::COLLECTION_NAME as WALLETS,
    sandbox_usage::FactApplicationStatus, security_replica::COLLECTION_NAME as REPLICAS,
};
use crate::services::security_readiness_service::{ready_test_replica, stop_test_replica};

use super::*;
use crate::services::billing::sandbox_usage::{
    contract::{digest, parse_event},
    durable_transaction, finish, schema,
};

fn raw_event(event_id: &str, fact_id: &str, revision: u64, cpu: u64) -> Vec<u8> {
    let coverage = |duration| {
        json!({
            "covered_binding_ms":duration, "expected_binding_ms":duration,
            "quality":"observed","missing_reason":null,
        })
    };
    serde_json::to_vec(&json!({
        "schema_version":2,"basis":"allocated","metric_definition_version":"allocated-v1",
        "algorithm_version":"lifecycle-minute-split-v2","kind":"usage",
        "producer_namespace":"fixture-producer","stream_id":"00000000-0000-4000-8000-000000000001",
        "event_id":event_id,"sequence":"2","previous_event_digest":"a".repeat(64),
        "owner_ref":{"issuer":"https://identity.example","subject":"fixture-owner","kind":"user"},
        "sandbox_id":"sandbox-fixture","source_epoch":"00000000-0000-4000-8000-000000000003",
        "source_refs":[{"kind":"lifecycle","id":"source-fixture","revision":"1","part":"0"}],
        "source_digest":"b".repeat(64),"observed_at_ms":"20000","source_cutoff_ms":"20000","produced_at_ms":"20000",
        "facts":[{
            "fact_id":fact_id,"evidence_revision":revision.to_string(),"bucket_start_ms":"0",
            "start_ms":"0","end_ms":"20000","lifecycle_state":"active",
            "resource":{"runtime_id":"runtime-fixture","runtime_generation":"1","home_id":null,"home_generation":null},
            "allocation":{"cpu_millis":cpu.to_string(),"memory_mib":"1","disk_gib":"0"},
            "quantities":{"sandbox_cpu_millis_seconds":(cpu*20).to_string(),
                "sandbox_memory_mib_seconds":"20","sandbox_disk_gib_seconds":"0"},
            "audit_time":{"compute_uptime_ms":"20000","retained_home_ms":"0","paused_ms":"0"},
            "coverage":{"cpu":coverage("20000"),"memory":coverage("20000"),"disk":coverage("0")},
        }],
    })).unwrap()
}

async fn wallet_fixture(db: &Database) -> BillingWallet {
    let now = BsonDateTime::now();
    db.collection::<Document>(WALLETS)
        .insert_one(doc! {
            "_id":"wallet-fixture","owner_id":"fixture-owner","lago_customer_id":"customer-fixture",
            "lago_wallet_id":"provider-wallet-fixture","lago_subscription_id":"subscription-fixture","plan_kind":"prepaid",
            "balance_credits":Credits::from_whole(5), "reserved_credits":Credits::ZERO,
            "pending_lago_debits":Credits::ZERO,"collection_state":"good",
            "created_at":now,"updated_at":now,"balance_synced_at":now,
        })
        .await
        .unwrap();
    db.collection::<BillingWallet>(WALLETS)
        .find_one(doc! {"_id":"wallet-fixture"})
        .await
        .unwrap()
        .unwrap()
}

async fn apply(
    db: &Database,
    wallet: &BillingWallet,
    bytes: &[u8],
    epoch: &str,
    rate: Credits,
    rollback: bool,
) -> Result<FactApplicationStatus, Error> {
    let parsed = parse_event(bytes).unwrap();
    let event_digest = digest(bytes);
    let target = ProviderTarget {
        wallet_id: wallet.id.clone(),
        provider_wallet_id: "provider-wallet-fixture".into(),
        customer_id: "customer-fixture".into(),
        subscription_id: "subscription-fixture".into(),
        plan_code: "fixture-plan".into(),
    };
    let mut session = durable_transaction(db).await?;
    let result = apply_in_session(
        db,
        &mut session,
        MetricApplication {
            event: &parsed.event,
            event_digest: &event_digest,
            completeness_digest: &"c".repeat(64),
            fact: &parsed.facts[0],
            metric: BillingMetric::SandboxCpuMillisSeconds,
            service_id: "service-fixture",
            policy_epoch: epoch,
            target: &target,
            wallet,
            prices: vec![PriceSegment {
                start_ms: 0,
                end_ms: 20_000,
                rate_card_id: "rate-fixture".into(),
                rate_card_version: 1,
                lago_metric_code: "cpu-fixture".into(),
                rate,
                tax: Some(crate::services::billing::taxes::zero_snapshot()),
            }],
        },
    )
    .await;
    if rollback && result.is_ok() {
        session.abort_transaction().await?;
        return result;
    }
    finish(&mut session, result).await
}

#[tokio::test]
async fn applies_exact_exposure_once_across_epochs_and_corrections() {
    let db = crate::test_utils::connect_test_database("sandbox_raw_application")
        .await
        .unwrap();
    schema::migrate(&db).await.unwrap();
    let wallet = wallet_fixture(&db).await;
    let fact_id = Uuid::new_v4().to_string();
    let original = raw_event(&Uuid::new_v4().to_string(), &fact_id, 1, 1000);
    let correction = raw_event(&Uuid::new_v4().to_string(), &fact_id, 2, 800);
    let alternate = raw_event(
        &Uuid::new_v4().to_string(),
        &Uuid::new_v4().to_string(),
        1,
        1000,
    );
    let rate = Credits::from_pico(1_000).unwrap();
    assert!(matches!(
        apply(&db, &wallet, &correction, "epoch-fixture-1", rate, false).await,
        Err(Error::Unavailable)
    ));
    assert_eq!(
        apply(&db, &wallet, &original, "epoch-fixture-1", rate, true)
            .await
            .unwrap(),
        FactApplicationStatus::Applied
    );
    db.create_collection(LEDGER)
        .validator(doc! {"reject_test_writes": true})
        .await
        .unwrap();
    let outcome = apply(&db, &wallet, &original, "epoch-fixture-1", rate, false).await;
    let Err(Error::Database(error)) = outcome else {
        panic!("expected the ledger validator to reject the write");
    };
    let mongodb::error::ErrorKind::InsertMany(rejected) = error.kind.as_ref() else {
        panic!("expected MongoDB to reject the ledger batch");
    };
    assert!(
        rejected
            .write_errors
            .as_ref()
            .is_some_and(|errors| errors.len() == 1 && errors[0].code == 121),
        "expected one document validation error"
    );
    for collection in [APPLICATIONS, FACT_HEADS, METER, LEDGER] {
        assert_eq!(
            db.collection::<Document>(collection)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0,
            "{collection}"
        );
    }
    let after_failure = db
        .collection::<BillingWallet>(WALLETS)
        .find_one(doc! {"_id":&wallet.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_failure, wallet);
    db.run_command(doc! {"collMod":LEDGER,"validator":{}})
        .await
        .unwrap();

    assert_eq!(
        apply(&db, &wallet, &original, "epoch-fixture-1", rate, false)
            .await
            .unwrap(),
        FactApplicationStatus::Applied
    );
    assert_eq!(
        apply(&db, &wallet, &original, "epoch-fixture-2", rate, false)
            .await
            .unwrap(),
        FactApplicationStatus::Applied
    );
    assert!(matches!(
        apply(&db, &wallet, &alternate, "epoch-fixture-2", rate, false).await,
        Err(Error::PayloadConflict)
    ));
    let new_rate = Credits::from_pico(4_000).unwrap();
    assert_eq!(
        apply(
            &db,
            &wallet,
            &correction,
            "epoch-fixture-2",
            new_rate,
            false
        )
        .await
        .unwrap(),
        FactApplicationStatus::Applied
    );
    assert_eq!(
        apply(
            &db,
            &wallet,
            &correction,
            "epoch-fixture-2",
            new_rate,
            false
        )
        .await
        .unwrap(),
        FactApplicationStatus::Applied
    );

    let persisted = db
        .collection::<BillingWallet>(WALLETS)
        .find_one(doc! {"_id":&wallet.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(persisted.pending_lago_debits.pico(), 16_000_000);
    assert_eq!(persisted.balance_credits, wallet.balance_credits);
    assert_eq!(
        persisted.available_credits().unwrap(),
        wallet
            .balance_credits
            .checked_sub(persisted.pending_lago_debits)
            .unwrap()
    );
    let revision = db
        .collection::<Document>(WALLETS)
        .find_one(doc! {"_id":&wallet.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(revision.get_i64("sandbox_financial_revision").unwrap(), 2);
    assert_eq!(
        db.collection::<Document>(APPLICATIONS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        db.collection::<Document>(LEDGER)
            .count_documents(doc! {})
            .await
            .unwrap(),
        2
    );

    let refund = db
        .collection::<UsageMeterRow>(METER)
        .find_one(doc! {"quantity":-4_000_i64})
        .await
        .unwrap()
        .unwrap();
    let provider_event =
        crate::services::billing::lago_client::LagoEvent::from_usage_row(&refund, None).unwrap();
    assert_eq!(provider_event.properties.quantity.as_i64(), Some(-4_000));
    assert!(refund.released);

    let original_delivery = db
        .collection::<UsageMeterRow>(METER)
        .find_one(doc! {"quantity":20_000_i64})
        .await
        .unwrap()
        .unwrap();
    super::super::super::reconcile::mark_lago_acked(&db, &original_delivery.id)
        .await
        .unwrap();
    let read_wallet = || async {
        db.collection::<BillingWallet>(WALLETS)
            .find_one(doc! {"_id":&wallet.id})
            .await
            .unwrap()
            .unwrap()
    };
    ready_test_replica(&db).await;
    let snapshot = read_wallet().await;
    let partial_provider_balance = wallet
        .balance_credits
        .checked_sub(Credits::from_pico(20_000_000).unwrap())
        .unwrap();
    assert!(
        super::super::super::webhook::apply_balance(&db, &snapshot, partial_provider_balance, None)
            .await
            .unwrap()
            .is_some()
    );
    let held = read_wallet().await;
    assert_eq!(held.pending_lago_debits.pico(), -4_000_000);
    assert_eq!(
        held.available_credits().unwrap(),
        persisted.available_credits().unwrap()
    );

    super::super::super::reconcile::mark_lago_acked(&db, &refund.id)
        .await
        .unwrap();
    let snapshot = read_wallet().await;
    let settled_provider_balance = persisted.available_credits().unwrap();
    stop_test_replica(&db).await;
    let removed = db
        .collection::<Document>(REPLICAS)
        .delete_one(doc! {"_id": "test-process"})
        .await
        .unwrap();
    assert_eq!(removed.deleted_count, 1);
    let wallets = db.collection::<Document>(WALLETS);
    let wallet_filter = doc! {"_id": &wallet.id};
    let before_deferred = wallets
        .find_one(wallet_filter.clone())
        .await
        .unwrap()
        .unwrap();
    assert!(
        super::super::super::webhook::apply_balance(&db, &snapshot, settled_provider_balance, None)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        wallets.find_one(wallet_filter).await.unwrap().unwrap(),
        before_deferred
    );

    ready_test_replica(&db).await;
    assert!(
        super::super::super::webhook::apply_balance(&db, &snapshot, settled_provider_balance, None)
            .await
            .unwrap()
            .unwrap()
            .pending_debits_cleared
    );
    let settled = read_wallet().await;
    assert_eq!(settled.pending_lago_debits, Credits::ZERO);
    assert_eq!(
        settled.available_credits().unwrap(),
        settled_provider_balance
    );
    assert_eq!(
        db.collection::<Document>(LEDGER)
            .count_documents(doc! {})
            .await
            .unwrap(),
        2
    );

    stop_test_replica(&db).await;
    db.drop().await.unwrap();
}

#[tokio::test]
async fn concurrent_epochs_leave_one_application_and_wallet_revision() {
    let db = crate::test_utils::connect_transaction_test_database("sandbox_raw_epoch_race").await;
    schema::migrate(&db).await.unwrap();
    let wallet = wallet_fixture(&db).await;
    let original = raw_event(
        &Uuid::new_v4().to_string(),
        &Uuid::new_v4().to_string(),
        1,
        1000,
    );
    let rate = Credits::from_pico(1_000).unwrap();

    let (first, second) = tokio::join!(
        apply(&db, &wallet, &original, "epoch-fixture-1", rate, false),
        apply(&db, &wallet, &original, "epoch-fixture-2", rate, false),
    );
    assert!(
        matches!(first, Ok(FactApplicationStatus::Applied))
            || matches!(second, Ok(FactApplicationStatus::Applied)),
        "no contender committed: {first:?}, {second:?}"
    );
    for outcome in [first, second] {
        match outcome {
            Ok(FactApplicationStatus::Applied) | Err(Error::Unavailable) => {}
            Err(Error::Database(error)) => assert!(
                error.contains_label("TransientTransactionError")
                    || ledger::is_duplicate_key_error(&error),
                "{error:?}"
            ),
            unexpected => panic!("unexpected concurrent application outcome: {unexpected:?}"),
        }
    }

    // A worker without a confirmed result retries the same durable identity.
    for epoch in ["epoch-fixture-1", "epoch-fixture-2"] {
        assert_eq!(
            apply(&db, &wallet, &original, epoch, rate, false)
                .await
                .unwrap(),
            FactApplicationStatus::Applied
        );
    }
    assert_one_debit(&db, &wallet).await;
    db.drop().await.unwrap();
}

#[tokio::test]
async fn unknown_commit_replay_preserves_one_sandbox_debit() {
    let db =
        crate::test_utils::connect_transaction_test_database("sandbox_raw_unknown_commit").await;
    schema::migrate(&db).await.unwrap();
    let wallet = wallet_fixture(&db).await;
    let original = raw_event(
        &Uuid::new_v4().to_string(),
        &Uuid::new_v4().to_string(),
        1,
        1000,
    );
    let rate = Credits::from_pico(1_000).unwrap();
    let epoch = "epoch-fixture";
    let app_name = Uuid::new_v4().to_string();
    let mut options =
        mongodb::options::ClientOptions::parse(crate::test_utils::selected_test_database_uri())
            .await
            .unwrap();
    options.app_name = Some(app_name.clone());
    let faulting_db = mongodb::Client::with_options(options)
        .unwrap()
        .database(db.name());
    let admin = db.client().database("admin");

    // The server commits, but the caller cannot establish the commit outcome.
    admin
        .run_command(doc! {
            "configureFailPoint":"failCommand","mode":"alwaysOn",
            "data":{
                "appName":app_name,"failCommands":["commitTransaction"],
                "writeConcernError":{"code":64,"errmsg":"fixture lost commit acknowledgement"},
                "errorLabels":["UnknownTransactionCommitResult"],
            }
        })
        .await
        .unwrap();
    let result = apply(&faulting_db, &wallet, &original, epoch, rate, false).await;
    admin
        .run_command(doc! {"configureFailPoint":"failCommand","mode":"off"})
        .await
        .unwrap();
    assert!(matches!(result, Err(Error::Unavailable)), "{result:?}");
    assert_one_debit(&db, &wallet).await;

    assert_eq!(
        apply(&db, &wallet, &original, epoch, rate, false)
            .await
            .unwrap(),
        FactApplicationStatus::Applied
    );
    assert_one_debit(&db, &wallet).await;
    db.drop().await.unwrap();
}

async fn assert_one_debit(db: &Database, wallet: &BillingWallet) {
    for collection in [APPLICATIONS, FACT_HEADS, METER, LEDGER] {
        assert_eq!(
            db.collection::<Document>(collection)
                .count_documents(doc! {})
                .await
                .unwrap(),
            1,
            "{collection}"
        );
    }
    let wallet_document = db
        .collection::<Document>(WALLETS)
        .find_one(doc! {"_id":&wallet.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        wallet_document
            .get_i64("sandbox_financial_revision")
            .unwrap(),
        1
    );
    let persisted: BillingWallet = mongodb::bson::from_document(wallet_document).unwrap();
    assert_eq!(persisted.pending_lago_debits.pico(), 20_000_000);
    assert_eq!(persisted.balance_credits, wallet.balance_credits);
}
