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
    models::sandbox_usage::{APPLICATIONS, COMPLETENESS, EVENTS, STREAMS},
    services::billing::sandbox_usage::{
        self, Config, READ_SCOPE, WRITE_SCOPE,
        contract::{Owner, digest},
        golden_tests::{CLOCK, CURSOR_PAGE_SIZE, FIXTURES, OWNER_MAPPING},
    },
};

mod state;
use state::{Configurable, StateSnapshot, seed, update_producer, verify_state};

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

async fn request(
    router: &Router,
    credential: Option<&str>,
    method: &str,
    uri: &str,
    bytes: Vec<u8>,
) -> (StatusCode, HeaderMap, Value) {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(credential) = credential {
        request = request.header(header::AUTHORIZATION, format!("Bearer {credential}"));
    }
    if !bytes.is_empty() {
        request = request.header(header::CONTENT_TYPE, "application/json");
    }
    let result = router
        .clone()
        .oneshot(request.body(Body::from(bytes)).unwrap())
        .await
        .unwrap();
    let (parts, body) = result.into_parts();
    let body = to_bytes(body, sandbox_usage::contract::MAX_BODY)
        .await
        .unwrap();
    (
        parts.status,
        parts.headers,
        serde_json::from_slice(&body).expect("closed JSON response"),
    )
}

fn fields(value: &Value, keys: &[&str]) {
    assert_eq!(value.as_object().unwrap().len(), keys.len(), "{keys:?}");
    for key in keys {
        assert!(value.get(key).is_some(), "missing field {key}");
    }
}

fn assert_shape(schema: &str, value: &Value) {
    match schema {
        "Capabilities" => fields(
            value,
            &["schema_versions", "receipt_version", "completeness_version"],
        ),
        "ReceiptResponse" => {
            fields(value, &["receipt", "processing"]);
            fields(
                &value["receipt"],
                &[
                    "receipt_id",
                    "event_id",
                    "stream_id",
                    "sequence",
                    "payload_digest",
                    "custody",
                    "accepted_at_ms",
                ],
            );
            fields(
                &value["processing"],
                &[
                    "validation_status",
                    "validation_reason",
                    "owner_status",
                    "financial_status",
                ],
            );
        }
        "CompletenessResponse" => {
            fields(value, &["receipt", "validation"]);
            fields(
                &value["receipt"],
                &[
                    "receipt_id",
                    "statement_id",
                    "statement_digest",
                    "custody",
                    "accepted_at_ms",
                ],
            );
            fields(&value["validation"], &["status"]);
        }
        "Cursor" => fields(
            value,
            &[
                "stream_id",
                "contiguous_custody_sequence",
                "custody_chain_head",
                "contiguous_validated_sequence",
                "validated_chain_head",
                "highest_received_sequence",
                "missing_ranges",
                "next_page",
            ],
        ),
        other => panic!("unsupported response schema {other}"),
    }
}

fn compare_response(step: &Value, value: &Value, bytes: &[u8], observations: &mut Observations) {
    if let Some(schema) = step["response_schema"].as_str() {
        assert_shape(schema, value);
    }
    if let Some(name) = step["response_body_file"].as_str() {
        let mut expected: Value = serde_json::from_slice(&file(name)).unwrap();
        if let Some(label) = expected["receipt"]["receipt_id"].as_str()
            && !sandbox_usage::contract::uuid(label)
        {
            let observed = value["receipt"]["receipt_id"].as_str().unwrap();
            assert!(sandbox_usage::contract::uuid(observed));
            expected["receipt"]["receipt_id"] = json!(observed);
        }
        assert_eq!(*value, expected, "{name}");
    }
    if let Some(name) = step["same_immutable_receipt"].as_str() {
        assert_eq!(value["receipt"], observations.responses[name]["receipt"]);
    }
    if let Some(status) = step["validation_status"].as_str() {
        assert_eq!(value["validation"]["status"], status);
    }
    if let Some(expected) = step["processing"].as_object() {
        for (field, expected) in expected {
            assert_eq!(&value["processing"][field], expected);
        }
    }
    if let Some(compare) = step["compare"].as_object() {
        for (kind, expected) in compare {
            assert_eq!(expected, &json!(true));
            match kind.as_str() {
                "accepted_digest_from_request" => {
                    assert_eq!(value["receipt"]["payload_digest"], digest(bytes))
                }
                "validated_and_custody_are_not_finance" => {
                    assert!(
                        integer(&value["contiguous_validated_sequence"])
                            <= integer(&value["contiguous_custody_sequence"])
                    );
                    assert!(value.get("charged_watermark").is_none());
                }
                other => panic!("unsupported response comparison {other}"),
            }
        }
    }
    if let Some(name) = step["capture"].as_str() {
        assert!(
            observations
                .responses
                .insert(name.into(), value.clone())
                .is_none()
        );
    }
    if let Some(ranges) = value["missing_ranges"].as_array() {
        observations.ranges.extend(ranges.iter().cloned());
    }
}

async fn http(
    router: &Router,
    credential: Option<&str>,
    expired: &str,
    step: &Value,
    observations: &mut Observations,
) {
    let mut uri = step["path"].as_str().unwrap().to_owned();
    let method = step["method"].as_str().unwrap();
    let bytes = step["request_body_file"]
        .as_str()
        .map_or_else(Vec::new, file);
    if let Some(previous) = step["same_request_bytes_as_step"].as_u64() {
        assert_eq!(bytes, observations.request_bytes[(previous - 1) as usize]);
    }
    match &step["encoded_query"] {
        Value::Null => {}
        Value::String(query) => {
            uri.push('?');
            uri.push_str(query);
        }
        query => {
            let name = query["page_from"].as_str().expect("supported query");
            let page = observations.responses[name]["next_page"]
                .as_str()
                .expect("captured continuation");
            uri.push_str(&format!(
                "?page={}",
                url::form_urlencoded::byte_serialize(page.as_bytes()).collect::<String>()
            ));
        }
    }
    let auth = match step["credential"].as_str() {
        Some("expired") => Some(expired),
        None => credential,
        other => panic!("unsupported step credential {other:?}"),
    };
    let (status, headers, result) = request(router, auth, method, &uri, bytes.clone()).await;
    assert_eq!(
        status.as_u16() as u64,
        step["expected_status"].as_u64().unwrap(),
        "{method} {uri}"
    );
    for (key, expected) in step["required_headers"].as_object().unwrap() {
        assert_eq!(headers[key], expected.as_str().unwrap());
    }
    for key in step["forbidden_headers"].as_array().unwrap() {
        assert!(!headers.contains_key(key.as_str().unwrap()));
    }
    compare_response(step, &result, &bytes, observations);
    observations.request_bytes.push(bytes);
}

async fn run_case(f: &Fixture, case: Case) {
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
                CURSOR_PAGE_SIZE.scope(page_size, run_mounted(f, case)),
            ),
        )
        .await;
}

async fn run_mounted(f: &Fixture, case: Case) {
    let mapping = case.auth.owner_mapping.map(Mapping::owner);
    state::set_mapping(f, mapping).await;
    let mut fixture = Configurable::new(f).await;
    seed(f, &fixture, &case.initial_state).await;
    fixture
        .configure_case(f, &case.initial_state, &case.nyxid_only)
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
        "active" => Some(fixture.sign(f, &actor, &scopes, 3600).await),
        "missing" => None,
        "invalid" => Some("invalid".into()),
        other => panic!("unsupported initial credential {other}"),
    };
    let expired = fixture.sign(f, &actor, &scopes, -3600).await;
    let (_, mounted) = crate::routes::build_router();
    let router = mounted.with_state(fixture.state.clone());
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
                )
                .await
            }
            Some("operation") => {
                state::operation(f, &fixture, &router, &step, &mut observations).await
            }
            other => panic!("unsupported NyxID scenario step {other:?}"),
        }
    }
    verify_state(f, &case.expected_persisted, &observations, initial).await;
}

#[tokio::test]
async fn golden_c0_c3_execute_against_mounted_router() {
    use futures::FutureExt;

    let f = fixture("sandbox_golden_http").await;
    let inventory: Inventory = serde_json::from_slice(&file("CASES.json")).unwrap();
    let mut failure_ids = Vec::new();
    let mut scenario_count = 0;
    let mut step_count = 0;
    for case in inventory.cases {
        let section = case["contract_section"]
            .as_str()
            .unwrap()
            .split('.')
            .next()
            .unwrap();
        if !case["consumers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|consumer| consumer == "nyxid_server")
            || !matches!(section, "C0" | "C1" | "C2" | "C3")
        {
            continue;
        }
        let case: Case = serde_json::from_value(case).expect("NyxID scenario metadata");
        scenario_count += 1;
        step_count += case.steps.len();
        let id = case.id.clone();
        if std::panic::AssertUnwindSafe(run_case(&f, case))
            .catch_unwind()
            .await
            .is_err()
        {
            eprintln!("Golden scenario failed: {id}");
            failure_ids.push(id);
        }
    }
    f.db.drop().await.unwrap();
    assert_eq!((scenario_count, step_count), (149, 256));
    assert!(
        failure_ids.is_empty(),
        "Failed golden scenarios: {failure_ids:?}"
    );
}
