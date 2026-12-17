use super::*;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode, header},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::Path,
};
use tower::ServiceExt;

use crate::{
    models::sandbox_usage::{
        application::COLLECTION_NAME as APPLICATIONS,
        completeness::COLLECTION_NAME as COMPLETENESS, event::COLLECTION_NAME as EVENTS,
        stream::COLLECTION_NAME as STREAMS,
    },
    services::billing::sandbox_usage::{
        self, Config, READ_SCOPE, WRITE_SCOPE,
        contract::{Owner, digest},
        golden_tests::{CLOCK, CURSOR_PAGE_SIZE, FIXTURES, OWNER_MAPPING},
    },
};

mod discovery;
mod state;
mod transport;
use state::{Configurable, StateSnapshot, seed, update_producer, verify_state};
use transport::{http, request};

#[derive(Deserialize)]
struct Inventory {
    cases: Vec<Value>,
}

#[derive(Deserialize)]
struct Case {
    id: String,
    clock_ms: String,
    auth: Auth,
    initial_state: Value,
    expected_persisted: Value,
    #[serde(default)]
    nyxid_only: Value,
    steps: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Auth {
    credential: String,
    producer: String,
    producer_namespace: String,
    scopes: Vec<String>,
    owner_mapping: Option<Mapping>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mapping {
    account: String,
    issuer: String,
    kind: String,
    subject: String,
}

impl Mapping {
    fn owner(self) -> Owner {
        assert!(matches!(
            self.account.as_str(),
            "acct-fixture" | "acct-org-fixture"
        ));
        serde_json::from_value(json!({
            "issuer":self.issuer,"kind":self.kind,"subject":self.subject,
        }))
        .unwrap()
    }
}

fn file(name: &str) -> Vec<u8> {
    assert_eq!(
        Path::new(name).file_name().and_then(|n| n.to_str()),
        Some(name)
    );
    std::fs::read(Path::new(FIXTURES).join(name))
        .unwrap_or_else(|e| panic!("read fixture {name}: {e}"))
}

fn integer(value: &Value) -> i64 {
    value
        .as_i64()
        .unwrap_or_else(|| value.as_str().unwrap().parse().unwrap())
}

#[derive(Default)]
struct Observations {
    responses: BTreeMap<String, Value>,
    request_bytes: Vec<Vec<u8>>,
    ranges: Vec<Value>,
    refresh_calls: u64,
}

async fn run_case(f: &Fixture, mounted: &Router<crate::AppState>, case: Case) {
    let clock = case.clock_ms.parse().unwrap();
    let page_size = match case.initial_state["cursor_pattern"]["page_count_under_test"].as_u64() {
        Some(8) => 64,
        Some(9) if case.initial_state["cursor_pattern"]["count"] == 512 => 57,
        Some(9) => 64,
        Some(10) => 52,
        None if case.initial_state.get("received_sequences").is_some() => 1,
        None => 64,
        other => panic!("unsupported cursor page count {other:?}"),
    };
    CLOCK
        .scope(
            Cell::new(clock),
            OWNER_MAPPING.scope(
                RefCell::new(None),
                CURSOR_PAGE_SIZE.scope(page_size, run_mounted(f, mounted, case)),
            ),
        )
        .await;
}

async fn run_mounted(f: &Fixture, mounted: &Router<crate::AppState>, case: Case) {
    let mapping = case.auth.owner_mapping.map(Mapping::owner);
    state::set_mapping(f, mapping).await;
    let mut fixture = Configurable::new(f).await;
    seed(f, &fixture, &case.initial_state).await;
    fixture
        .configure_case(f, &case.id, &case.initial_state, &case.nyxid_only)
        .await;
    let actor = match case.auth.producer.as_str() {
        "fixture-service-account" => f.producer.id().to_owned(),
        "other-service-account" => fixture.other_actor.clone(),
        other => panic!("unsupported producer {other}"),
    };
    if case.auth.producer_namespace != super::raw_custody::NAMESPACE {
        update_producer(f, &actor).await;
        fixture.state.config.sandbox_usage.namespace = Some(case.auth.producer_namespace);
    }
    let scopes = case.auth.scopes.join(" ");
    let credential = match case.auth.credential.as_str() {
        "active" | "revoked_after_auth" | "rotated_after_auth" => {
            Some(fixture.sign(f, &actor, &scopes, 3600).await)
        }
        "missing" => None,
        "invalid" => Some("invalid".into()),
        other => panic!("unsupported initial credential {other}"),
    };
    if case.initial_state["rate_limit"] == "exhausted" {
        use crate::services::coordination_service::RateWindowStore;
        RateWindowStore::admit(
            &f.db,
            "sandbox_usage_write",
            &actor,
            600,
            std::time::Duration::from_secs(60),
        )
        .await
        .unwrap();
        let result =
            f.db.collection::<Document>(crate::models::coordination::RATE_WINDOW_COLLECTION_NAME)
                .update_one(doc! {}, doc! {"$set":{"count":600_i64}})
                .await
                .unwrap();
        assert_eq!(result.modified_count, 1);
    }
    let transport = transport::Transport {
        f,
        actor: &actor,
        authority: &case.auth.credential,
    };
    let expired = fixture.sign(f, &actor, &scopes, -3600).await;
    let router = mounted.clone().with_state(fixture.state.clone());
    let mut observations = Observations::default();
    state::prepare_cursor(
        f,
        &fixture,
        &router,
        credential.as_deref(),
        &case.initial_state,
        &mut observations,
    )
    .await;

    let initial = StateSnapshot::capture(f, &case.expected_persisted).await;
    for step in case.steps {
        if let Some(time) = step["clock_ms"].as_str() {
            CLOCK.with(|clock| clock.set(time.parse().unwrap()));
        }
        match step["kind"].as_str() {
            Some("http") => {
                http(
                    &router,
                    credential.as_deref(),
                    &expired,
                    &step,
                    &mut observations,
                    &transport,
                )
                .await
            }
            Some("operation") => {
                state::operation(f, &fixture, &router, &case.id, &step, &mut observations).await
            }
            other => panic!("unsupported NyxID scenario step {other:?}"),
        }
    }
    verify_state(
        f,
        &case.expected_persisted,
        &case.nyxid_only,
        &observations,
        initial,
    )
    .await;
}

fn is_raw_server_case(case: &Value) -> bool {
    if case["contract_section"].as_str().unwrap().starts_with("C4")
        || !case["consumers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|consumer| consumer == "nyxid_server")
    {
        return false;
    }
    case["steps"].as_array().unwrap().iter().any(|step| {
        let path = step["path"].as_str().unwrap_or_default();
        path.strip_prefix("/api/v1/billing/sandboxes/")
            .is_some_and(|route| {
                matches!(
                    route.split('/').next(),
                    Some(
                        "usage-events" | "usage-receipts" | "usage-cursors" | "usage-completeness"
                    )
                )
            })
            || matches!(
                step["operation"].as_str(),
                Some("apply_validated_metric" | "retry_application")
            )
    })
}

#[tokio::test]
async fn golden_c0_c3_execute_against_mounted_router() {
    use futures::FutureExt;

    let f = fixture("sandbox_golden_http").await;
    // The route table is fixed. Bind each scenario's own configured state.
    let (_, mounted) = crate::routes::build_router();
    let inventory: Inventory = serde_json::from_slice(&file("CASES.json")).unwrap();
    let mut failure_ids = Vec::new();
    let mut scenario_count = 0;
    let mut step_count = 0;
    for case in inventory.cases {
        if !is_raw_server_case(&case) {
            continue;
        }
        let case: Case = serde_json::from_value(case).expect("NyxID scenario metadata");
        scenario_count += 1;
        step_count += case.steps.len();
        let id = case.id.clone();
        if std::panic::AssertUnwindSafe(run_case(&f, &mounted, case))
            .catch_unwind()
            .await
            .is_err()
        {
            eprintln!("Golden scenario failed: {id}");
            failure_ids.push(id);
        }
    }
    crate::services::security_readiness_service::stop_test_replica(&f.db).await;
    f.db.drop().await.unwrap();
    assert_eq!((scenario_count, step_count), (185, 292));
    assert!(
        failure_ids.is_empty(),
        "Failed golden scenarios: {failure_ids:?}"
    );
}
