use super::*;
use crate::models::service_billing::BillingMetric;
use crate::{
    models::{
        sandbox_rate_card::COLLECTION_NAME as RATES,
        sandbox_usage::{Application, FactApplicationStatus, PriceSegment, ProviderTarget},
    },
    services::{
        billing::sandbox_usage::{
            Error,
            application::{MetricApplication, apply_in_session},
            contract::parse_event,
            fleet::FINANCIAL_FLOOR,
        },
        security_readiness_service::ready_test_replica,
        transaction_service,
    },
};

const ACTIVE: &str = "c1-allocated-v2-active.json";
const ACTIVE_STREAM: &str = "00000000-0000-4000-8000-000000000001";

mod partial;

fn expects_shadow(setup: &Value) -> bool {
    setup["target_event_file"].is_string()
        && setup["expected_segments"]
            .as_array()
            .is_some_and(Vec::is_empty)
}

pub(super) async fn verify_shadow_rows(f: &Fixture, setup: &Value) {
    use futures::TryStreamExt;

    let rows: Vec<Application> =
        f.db.collection(APPLICATIONS)
            .find(doc! {"status":"shadow"})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
    let expected = if expects_shadow(setup) { 3 } else { 0 };
    assert_eq!(rows.len(), expected, "unexpected shadow application count");
    for row in rows {
        assert!(row.target.is_none());
        assert!(row.cumulative.is_empty());
        assert!(row.deliveries.is_empty());
    }
}

async fn financial_state(f: &Fixture) -> (u64, u64, Document, Option<Document>) {
    let meter_rows =
        f.db.collection::<Document>(USAGE)
            .count_documents(doc! {})
            .await
            .unwrap();
    let ledger_rows =
        f.db.collection::<Document>("billing_ledger")
            .count_documents(doc! {})
            .await
            .unwrap();
    let wallet =
        f.db.collection::<Document>(WALLETS)
            .find_one(doc! {"owner_id":&f.owner})
            .await
            .unwrap()
            .unwrap();
    let floor =
        f.db.collection::<Document>(crate::db::SCHEMA_MIGRATIONS)
            .find_one(doc! {"_id":FINANCIAL_FLOOR})
            .await
            .unwrap();
    (meter_rows, ledger_rows, wallet, floor)
}

pub(super) async fn configure(f: &Fixture, config: &mut AppConfig, case_id: &str, setup: &Value) {
    if let Some(available) = setup["provider_available"].as_bool() {
        f.provider.available.store(available, Ordering::SeqCst);
    }
    if let Some(balance) = setup["balance_pico"].as_str() {
        f.db.collection::<Document>(WALLETS).update_one(doc! {"owner_id":&f.owner},
            doc! {"$set":{"balance_credits":Credits::from_pico(balance.parse().unwrap()).unwrap()}})
            .await.unwrap();
    }
    if setup["prepared_policy"] == true {
        install_policy(f, setup).await;
        config.sandbox_usage.debit = true;
        config.billing_enabled = true;
        if setup["original_applications"] == 3 {
            drain(f, config, Some(ACTIVE)).await;
        }
    }
    if let Some(prior) = setup.get("predecessor").filter(|value| !value.is_null()) {
        assert_eq!(setup["apply_all_other_eligible_components"], false);
        if case_id == "c1-partial-components" {
            partial::seed_predecessor(f, prior).await;
        } else {
            assert_eq!(
                metric(f, prior, None).await.unwrap(),
                FactApplicationStatus::Applied
            );
        }
    }
}

async fn install_policy(f: &Fixture, setup: &Value) {
    crate::services::billing::sandbox_runtime::tests::select_payer(f).await;
    ready_test_replica(&f.db).await;
    let at = setup["effective_at_ms"]
        .as_str()
        .unwrap_or("1796880000000")
        .parse::<i64>()
        .unwrap();
    let sequence = setup["stream_fence_sequence"]
        .as_str()
        .unwrap_or("2")
        .parse::<i64>()
        .unwrap();
    let fence =
        f.db.collection::<Document>(EVENTS)
            .find_one(doc! {"stream_id":ACTIVE_STREAM, "sequence":sequence})
            .await
            .unwrap()
            .unwrap();
    let fence_digest = fence.get_str("payload_digest").unwrap();
    if let Some(expected) = setup["stream_fence_digest"].as_str() {
        assert_eq!(fence_digest, expected);
    }
    f.db.collection::<Document>(RATES)
        .update_one(
            doc! {"version":1},
            doc! {"$set":{"effective_from":bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    f.db.collection::<Document>(POLICY_EPOCHS)
        .insert_one(doc! {
            "account_ref":&f.owner,"service_id":&f.service.id,"producer_namespace":NAMESPACE,
            "policy_epoch":"fixture-epoch-1","effective_at_ms":at,
            "stream_fences":[{"stream_id":ACTIVE_STREAM,"sequence":sequence,"digest":fence_digest}],
        })
        .await
        .unwrap();
    f.db.collection::<Document>(PREPAID_POLICIES)
        .insert_one(doc! {
            "schema_version":1,"policy_version":"fixture-policy","currency":"USD",
            "buffer_credits":Credits::from_whole(5),"service_id":&f.service.id,
            "effective_at_ms":0_i64,"revision":1_i64,
        })
        .await
        .unwrap();
}

// Targeted fence cases observe one event. Other validated rows remain durable
// and due for a different pass, which these cases intentionally do not run.
async fn drain(f: &Fixture, config: &AppConfig, target: Option<&str>) {
    let collection = f.db.collection::<Document>(EVENTS);
    if let Some(name) = target {
        let event = parse_event(&file(name)).unwrap().event;
        collection
            .update_many(
                doc! {"event_id":{"$ne":event.event_id}},
                doc! {"$set":{"next_attempt_at":bson::DateTime::from_millis(i64::MAX)}},
            )
            .await
            .unwrap();
    }
    let billing =
        BillingService::new_with_lago(f.db.clone(), Arc::new(config.clone()), f.provider.clone());
    for _ in 0..32 {
        match billing.apply_sandbox_usage().await {
            Ok(true) => {}
            Ok(false) => return,
            Err(Error::Unavailable) => continue,
            Err(error) => panic!("application fixture failed: {error}"),
        }
    }
    panic!("golden application pass exceeded its bound");
}

pub(super) async fn operation(
    f: &Fixture,
    fixture: &Configurable,
    router: &Router,
    case_id: &str,
    action: &str,
    step: &Value,
) {
    match action {
        "enable_prospective_policy" => install_policy(f, &Value::Null).await,
        "process_applications" => {
            if fixture.setup["original_applications"] == 3 {
                super::process_validation(f).await;
            }
            let target = fixture.setup["target_event_file"].as_str();
            let before = if expects_shadow(&fixture.setup) {
                Some(financial_state(f).await)
            } else {
                None
            };
            drain(f, &fixture.state.config, target).await;
            if let Some(target) = target {
                verify_segments(f, target, &fixture.setup).await;
            }
            if let Some(before) = before {
                assert_eq!(
                    financial_state(f).await,
                    before,
                    "shadow changed financial state"
                );
            }
        }
        "apply_validated_metric" | "retry_application" => {
            if case_id == "c1-partial-components" {
                partial::run(f, fixture, router, action == "retry_application", step).await;
                return;
            }
            let candidate = &step["candidate"];
            let before = wallet(f).await.pending_lago_debits;
            let ledger = f.db.collection::<Document>("billing_ledger");
            let ledger_before = ledger.count_documents(doc! {}).await.unwrap();
            let result = metric(f, candidate, None).await;
            match step["expected_result"].as_str() {
                Some("same_application" | "apply_delta_once") => {
                    assert_eq!(result.unwrap(), FactApplicationStatus::Applied);
                }
                Some("held") => {
                    assert!(matches!(result, Err(Error::Unavailable)))
                }
                None => {}
                other => panic!("unsupported application expectation {other:?}"),
            }
            if let Some(delta) = step["expected_ledger_delta_pico"].as_str() {
                let pending = wallet(f)
                    .await
                    .pending_lago_debits
                    .checked_sub(before)
                    .unwrap();
                assert_eq!(pending.pico(), delta.parse::<i128>().unwrap());
            }
            if let Some(movements) = step["expected_additional_ledger_movements"].as_u64() {
                assert_eq!(
                    ledger.count_documents(doc! {}).await.unwrap() - ledger_before,
                    movements
                );
                assert_eq!(wallet(f).await.pending_lago_debits, before);
            }
        }
        other => panic!("unsupported finance operation {other}"),
    }
}

async fn verify_segments(f: &Fixture, target: &str, setup: &Value) {
    let bytes = file(target);
    let event: Value = serde_json::from_slice(&bytes).unwrap();
    let applications = f.db.collection::<Application>(APPLICATIONS);
    let segments = setup["expected_segments"].as_array().unwrap();
    for (metric, key) in [
        (BillingMetric::SandboxCpuMillisSeconds, "cpu_millis_seconds"),
        (BillingMetric::SandboxMemoryMibSeconds, "memory_mib_seconds"),
        (BillingMetric::SandboxDiskGibSeconds, "disk_gib_seconds"),
    ] {
        let original = integer(&event["facts"][0]["quantities"][metric.as_str()]);
        let applied = applications
            .find_one(doc! {
                "event_digest":digest(&bytes), "metric":metric.as_str(),
            })
            .await
            .unwrap();
        if segments.is_empty() {
            let applied = applied.unwrap();
            assert_eq!(applied.status, FactApplicationStatus::Shadow);
            assert_eq!(original, integer(&setup["expected_shadow_quantities"][key]));
            continue;
        }
        let applied = applied.unwrap();
        assert_eq!(applied.cumulative.len(), segments.len());
        let mut charged = 0;
        for (priced, expected) in applied.cumulative.iter().zip(segments) {
            assert_eq!(priced.price.start_ms, integer(&expected["start_ms"]));
            assert_eq!(priced.price.end_ms, integer(&expected["end_ms"]));
            assert_eq!(priced.quantity, integer(&expected[key]));
            charged += priced.quantity;
        }
        assert_eq!(
            original - charged,
            integer(&setup["expected_shadow_quantities"][key])
        );
    }
}

async fn metric(
    f: &Fixture,
    candidate: &Value,
    pin: Option<PriceSegment>,
) -> Result<FactApplicationStatus, Error> {
    let (event, start, end, rate) = candidate_event(candidate);
    let bytes = serde_json::to_vec(&event).unwrap();
    let parsed = parse_event(&bytes).unwrap();
    let wallet = wallet(f).await;
    let target = ProviderTarget {
        wallet_id: wallet.id.clone(),
        provider_wallet_id: "test-wallet".into(),
        customer_id: f.owner.clone(),
        subscription_id: "test-subscription".into(),
        plan_code: f.billing.config.lago_plan_code.clone(),
    };
    let mut session = transaction_service::begin_journaled(&f.db).await.unwrap();
    let result = apply_in_session(
        &f.db,
        &mut session,
        MetricApplication {
            event: &parsed.event,
            event_digest: &digest(&bytes),
            completeness_digest: &"a".repeat(64),
            fact: &parsed.facts[0],
            metric: BillingMetric::SandboxCpuMillisSeconds,
            service_id: &f.service.id,
            policy_epoch: candidate["policy_epoch"].as_str().unwrap(),
            target: &target,
            wallet: &wallet,
            prices: vec![pin.unwrap_or_else(|| PriceSegment {
                start_ms: start,
                end_ms: end,
                rate_card_id: "fixture-card".into(),
                rate_card_version: 1,
                lago_metric_code: "fixture-cpu".into(),
                rate,
                tax: Some(crate::services::billing::taxes::zero_snapshot()),
            })],
        },
    )
    .await;
    transaction_service::finish(&mut session, result).await
}

fn candidate_event(candidate: &Value) -> (Value, i64, i64, Credits) {
    let mut event: Value = serde_json::from_slice(&file(ACTIVE)).unwrap();
    let revision = integer(&candidate["evidence_revision"]);
    let quantity = integer(&candidate["quantity"]);
    let rate = Credits::from_pico(integer(&candidate["pinned_rate_pico_per_unit"]).into()).unwrap();
    let fact = &mut event["facts"][0];
    assert_eq!(fact["fact_id"], candidate["fact_id"]);
    assert_eq!(candidate["metric"], "sandbox_cpu_millis_seconds");
    assert_eq!(
        i128::from(quantity) * rate.pico(),
        integer(&candidate["cumulative_pico"]).into()
    );
    let start = integer(&fact["start_ms"]);
    let end = integer(&fact["end_ms"]);
    let component_width = (end - start) / 1000;
    assert_eq!(quantity % component_width, 0);
    fact["evidence_revision"] = json!(revision.to_string());
    fact["allocation"]["cpu_millis"] = json!((quantity / component_width).to_string());
    fact["quantities"]["sandbox_cpu_millis_seconds"] = json!(quantity.to_string());
    assert_eq!(event["producer_namespace"], candidate["producer_namespace"]);
    (event, start, end, rate)
}
