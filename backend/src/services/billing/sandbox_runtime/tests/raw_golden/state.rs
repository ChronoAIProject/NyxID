use super::super::raw_custody::{ISSUER, NAMESPACE};
use super::*;
use crate::{
    AppState,
    models::sandbox_usage::{
        fact_head::COLLECTION_NAME as FACT_HEADS, policy_epoch::COLLECTION_NAME as POLICY_EPOCHS,
        prepaid_policy::COLLECTION_NAME as PREPAID_POLICIES,
    },
};

mod finance;

const STREAM: &str = "00000000-0000-4000-8000-000000000001";
const CURSOR_PATH: &str =
    "/api/v1/billing/sandboxes/usage-cursors/00000000-0000-4000-8000-000000000001";
const MARKER: &str = sandbox_usage::schema::VERSION;

pub(super) struct Configurable {
    pub(super) state: AppState,
    pub(super) other_actor: String,
    seed_credential: String,
    setup: Value,
}

impl Configurable {
    pub(super) async fn new(f: &Fixture) -> Self {
        let config = AppConfig {
            jwt_issuer: ISSUER.into(),
            sandbox_usage: Config::test_ingest(NAMESPACE),
            ..crate::test_utils::test_app_config()
        };
        let state = crate::test_utils::test_app_state_with_config(f.db.clone(), config);
        let actor = f.producer.id();
        let accounts =
            f.db.collection::<Document>(crate::models::service_account::COLLECTION_NAME);
        let scopes = format!("{READ_SCOPE} {WRITE_SCOPE}");
        accounts
            .update_one(
                doc! {"_id":actor},
                doc! {"$set":{"allowed_scopes":&scopes,"credential_generation":0_i64}},
            )
            .await
            .unwrap();
        let mut account = accounts
            .find_one(doc! {"_id":actor})
            .await
            .unwrap()
            .unwrap();
        let other_actor = Uuid::new_v4().to_string();
        account.insert("_id", other_actor.clone());
        account.insert("client_id", format!("sa_{}", Uuid::new_v4().simple()));
        accounts.insert_one(account).await.unwrap();
        let mut fixture = Self {
            state,
            other_actor,
            seed_credential: String::new(),
            setup: Value::Null,
        };
        fixture.seed_credential = fixture.sign(f, actor, &scopes, 3600).await;
        fixture
    }

    pub(super) async fn sign(&self, f: &Fixture, actor: &str, scopes: &str, ttl: i64) -> String {
        let (bearer, jti) = crate::crypto::jwt::generate_service_account_token(
            &self.state.jwt_keys,
            &self.state.config,
            actor,
            scopes,
            ttl,
            0,
        )
        .unwrap();
        let now = Utc::now();
        f.db.collection::<Document>(crate::models::service_account_token::COLLECTION_NAME)
            .insert_one(doc! {
                "_id":Uuid::new_v4().to_string(),"jti":jti,"service_account_id":actor,
                "scope":scopes,"revoked":false,"credential_generation":0_i64,
                "expires_at":bson::DateTime::from_chrono(now+Duration::seconds(ttl)),
                "created_at":bson::DateTime::from_chrono(now),
            })
            .await
            .unwrap();
        bearer
    }

    pub(super) async fn configure_case(
        &mut self,
        f: &Fixture,
        case_id: &str,
        initial: &Value,
        setup: &Value,
    ) {
        if initial["ingest_enabled"] == false {
            self.state.config.sandbox_usage.ingest = false;
        }
        if initial["storage_available"] == false {
            f.db.collection::<Document>(crate::db::SCHEMA_MIGRATIONS)
                .delete_one(doc! {"_id":MARKER})
                .await
                .unwrap();
        }
        self.setup = setup.clone();
        finance::configure(f, &mut self.state.config, case_id, setup).await;
    }
}

pub(super) async fn set_mapping(f: &Fixture, input: Option<Owner>) {
    if let Some(owner) = &input {
        let kind = serde_json::to_value(owner.kind).unwrap();
        let user_type = if kind == "organization" {
            UserType::Org
        } else {
            UserType::Person
        };
        f.db.collection::<Document>("users")
            .update_one(
                doc! {"_id":&f.owner},
                doc! {"$set":{"user_type": bson::to_bson(&user_type).unwrap()}},
            )
            .await
            .unwrap();
    }
    OWNER_MAPPING
        .with(|mapping| *mapping.borrow_mut() = input.map(|owner| (owner, f.owner.clone())));
}

pub(super) async fn update_producer(f: &Fixture, actor: &str) {
    f.db.collection::<Document>(crate::models::sandbox_billing_settings::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&f.service.id},
            doc! {"$set":{"authorized_producer_service_account_id":actor}},
        )
        .await
        .unwrap();
}

async fn post_file(router: &Router, credential: &str, name: &str, endpoint: &str) {
    let (status, _, _) = request(router, Some(credential), "POST", endpoint, file(name)).await;
    assert_eq!(status, StatusCode::CREATED, "{name}");
}

const EVENTS_PATH: &str = "/api/v1/billing/sandboxes/usage-events";
const COMPLETENESS_PATH: &str = "/api/v1/billing/sandboxes/usage-completeness";

pub(super) async fn seed(f: &Fixture, fixture: &Configurable, initial: &Value) {
    for collection in [
        crate::models::coordination::RATE_WINDOW_COLLECTION_NAME,
        EVENTS,
        STREAMS,
        COMPLETENESS,
        APPLICATIONS,
        FACT_HEADS,
        POLICY_EPOCHS,
        PREPAID_POLICIES,
        USAGE,
        "billing_ledger",
        "billing_ledger_heads",
    ] {
        f.db.collection::<Document>(collection)
            .delete_many(doc! {})
            .await
            .unwrap();
    }
    let actor = f.producer.id();
    update_producer(f, actor).await;
    if sandbox_usage::schema::require_ready(&f.db).await.is_err() {
        sandbox_usage::schema::migrate(&f.db).await.unwrap();
    }
    f.provider.available.store(true, Ordering::SeqCst);
    f.db.collection::<Document>(WALLETS)
        .update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$set":{
                "balance_credits":Credits::from_whole(10),"pending_lago_debits":Credits::ZERO,
                "sandbox_financial_revision":0_i64,
            }},
        )
        .await
        .unwrap();
    let (_, mounted) = crate::routes::build_router();
    let router = mounted.with_state(fixture.state.clone());
    for (key, endpoint) in [("events", EVENTS_PATH), ("statements", COMPLETENESS_PATH)] {
        for name in initial[key].as_array().into_iter().flatten() {
            post_file(
                &router,
                &fixture.seed_credential,
                name.as_str().unwrap(),
                endpoint,
            )
            .await;
        }
    }
    if initial["processing"] == "validated_resolved" || initial["validated_sequence"] == "2" {
        process_validation(f).await;
    }
    if initial["standing"] == "restricted" {
        f.db.collection::<Document>(WALLETS)
            .update_one(
                doc! {"owner_id":&f.owner},
                doc! {"$set":{"balance_credits":Credits::from_whole(-6)}},
            )
            .await
            .unwrap();
    }
}

pub(super) async fn prepare_cursor(
    f: &Fixture,
    fixture: &Configurable,
    router: &Router,
    auth: Option<&str>,
    initial: &Value,
    observations: &mut Observations,
) {
    if let Some(pattern) = initial["cursor_pattern"].as_object() {
        let n = pattern["count"].as_i64().unwrap();
        let first = pattern["first_received"].as_i64().unwrap();
        let step = pattern["step"].as_i64().unwrap();
        add_sequences(f, first, step, n).await;
        let custody = integer(&pattern["custody_sequence"]);
        let validated = integer(&pattern["validated_sequence"]);
        f.db.collection::<Document>(STREAMS)
            .insert_one(doc! {
                "_id":STREAM,"producer_id":f.producer.id(),"producer_namespace":NAMESPACE,
                "sandbox_id":"sandbox-fixture","source_epoch":"epoch-fixture","basis":"allocated",
                "owner_fingerprint":"synthetic","highest":first+(n-1)*step,
                "custody":custody,"validated":validated,"revision":1_i64,
                "validation_due":false,"next_attempt_at":bson::DateTime::now(),
            })
            .await
            .unwrap();
    }
    if let Some(sequences) = initial["received_sequences"].as_array() {
        let highest = sequences.iter().map(integer).max().unwrap();
        for sequence in sequences
            .iter()
            .map(integer)
            .filter(|sequence| *sequence > 2)
        {
            add_sequences(f, sequence, 1, 1).await;
        }
        let streams = f.db.collection::<Document>(STREAMS);
        streams
            .update_one(doc! {"_id":STREAM}, doc! {"$set":{"highest":highest}})
            .await
            .unwrap();
        if let Some(binding) = initial["cursor_token_binding"].as_str() {
            let read_auth = auth.or(Some(fixture.seed_credential.as_str()));
            let (_, _, mut snapshot) =
                request(router, read_auth, "GET", CURSOR_PATH, Vec::new()).await;
            let revision = streams
                .find_one(doc! {"_id":STREAM})
                .await
                .unwrap()
                .unwrap()
                .get_i64("revision")
                .unwrap();
            let (actor, stream) = match binding {
                "producer" => (fixture.other_actor.as_str(), STREAM),
                "stream" => (f.producer.id(), "00000000-0000-4000-8000-000000000099"),
                other => panic!("unsupported cursor binding {other}"),
            };
            snapshot["next_page"] = json!(
                sandbox_usage::cursors::page_token(
                    fixture.state.billing_ledger_hmac_key.as_slice(),
                    (NAMESPACE, actor),
                    stream,
                    revision,
                    1,
                )
                .unwrap()
            );
            observations
                .responses
                .insert("other_snapshot".into(), snapshot);
        }
    }
}

async fn add_sequences(f: &Fixture, first: i64, step: i64, count: i64) {
    let docs = (0..count).map(|index| {
        let id = Uuid::new_v4().to_string();
        doc! {"_id":&id,"event_id":&id,"producer_namespace":NAMESPACE,"stream_id":STREAM,
        "sequence":first+step*index,"payload_digest":"a".repeat(64)}
    });
    f.db.collection::<Document>(EVENTS)
        .insert_many(docs)
        .await
        .unwrap();
}

async fn process_validation(f: &Fixture) {
    for pass in 0..2 {
        if pass == 1 {
            CLOCK.with(|clock| clock.set(clock.get() + 5_000));
        }
        for _ in 0..32 {
            if !sandbox_usage::validation::process(&f.db, ISSUER)
                .await
                .unwrap()
            {
                break;
            }
        }
    }
}

pub(super) async fn operation(
    f: &Fixture,
    fixture: &Configurable,
    router: &Router,
    case_id: &str,
    step: &Value,
    observed: &mut Observations,
) {
    match step["operation"].as_str().unwrap() {
        "process_validation" => process_validation(f).await,
        "install_trusted_mapping" => {
            assert_eq!(step["account"], "acct-fixture");
            let owner = serde_json::from_value(step["owner"].clone()).unwrap();
            set_mapping(f, Some(owner)).await;
            CLOCK.with(|clock| clock.set(clock.get() + 5_000));
        }
        "refresh_oauth" => {
            observed.refresh_calls += 1;
            assert!(observed.refresh_calls <= step["maximum_calls"].as_u64().unwrap());
            // The producer obtains the separately issued live bearer used by the next HTTP step.
        }
        "change_cursor_revision" => {
            post_file(
                router,
                &fixture.seed_credential,
                step["persist_event_file"].as_str().unwrap(),
                EVENTS_PATH,
            )
            .await;
        }
        "discard_partial_cursor" => observed.ranges.clear(),
        "assemble_cursor" => {
            assert_eq!(step["range_truncation"], false);
            assert_eq!(step["expected_result"], "accept");
            assert_eq!(
                observed.ranges.len(),
                step["expected_range_count"].as_u64().unwrap() as usize
            );
            for (index, range) in observed.ranges.iter().enumerate() {
                let expected = (2 * index + 1).to_string();
                assert_eq!(*range, json!({"first":expected,"last":expected}));
            }
        }
        action @ ("enable_prospective_policy"
        | "process_applications"
        | "apply_validated_metric"
        | "retry_application") => {
            finance::operation(f, fixture, router, case_id, action, step).await;
        }
        other => panic!("unsupported NyxID operation {other}"),
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct StateSnapshot {
    financial: Option<(Credits, Credits, Credits, u64)>,
    owner_bindings: Option<BTreeMap<String, String>>,
}

impl StateSnapshot {
    pub(super) async fn capture(f: &Fixture, expected: &Value) -> Self {
        use futures::TryStreamExt;

        let financial = if expected.get("financial_state").is_some() {
            let wallet = wallet(f).await;
            let postings =
                f.db.collection::<Document>("billing_ledger")
                    .count_documents(doc! {})
                    .await
                    .unwrap();
            Some((
                wallet.balance_credits,
                wallet.pending_lago_debits,
                wallet.reserved_credits,
                postings,
            ))
        } else {
            None
        };
        let owner_bindings = if expected.get("owner_binding").is_some() {
            let events =
                f.db.collection::<Document>(APPLICATIONS)
                    .find(doc! {})
                    .projection(doc! {"owner_id":1})
                    .await
                    .unwrap()
                    .try_collect::<Vec<_>>()
                    .await
                    .unwrap();
            Some(
                events
                    .into_iter()
                    .map(|row| {
                        (
                            row.get_str("_id").unwrap().to_owned(),
                            row.get_str("owner_id").unwrap().to_owned(),
                        )
                    })
                    .collect(),
            )
        } else {
            None
        };
        Self {
            financial,
            owner_bindings,
        }
    }
}

pub(super) async fn verify_state(
    f: &Fixture,
    expected: &Value,
    setup: &Value,
    observed: &Observations,
    initial: StateSnapshot,
) {
    assert_eq!(StateSnapshot::capture(f, expected).await, initial);
    finance::verify_shadow_rows(f, setup).await;
    let events = f.db.collection::<Document>(EVENTS);
    let event_count = events.count_documents(doc! {}).await.unwrap();
    let statements =
        f.db.collection::<Document>(COMPLETENESS)
            .count_documents(doc! {})
            .await
            .unwrap();
    let streams = f.db.collection::<Document>(STREAMS);
    for (name, value) in expected.as_object().unwrap() {
        match name.as_str() {
            "receipts" => assert_eq!(Some(event_count + statements), value.as_u64()),
            "stream_sequences" => assert_eq!(Some(event_count), value.as_u64()),
            "applications" => assert_eq!(
                Some(
                    f.db.collection::<Document>(APPLICATIONS)
                        .count_documents(doc! {"status":{"$ne":"shadow"}})
                        .await
                        .unwrap()
                ),
                value.as_u64()
            ),
            "ledger_movements" => assert_eq!(
                Some(
                    f.db.collection::<Document>("billing_ledger")
                        .count_documents(doc! {})
                        .await
                        .unwrap()
                ),
                value.as_u64()
            ),
            "validated_sequence" | "custody_sequence" => {
                let field = name.strip_suffix("_sequence").unwrap();
                let stream = streams
                    .find_one(doc! {"_id":STREAM})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(stream.get_i64(field).unwrap(), integer(value));
            }
            "owner_status" => assert!(
                events
                    .find_one(doc! {"owner_status":value.as_str().unwrap()})
                    .await
                    .unwrap()
                    .is_some()
            ),
            "receipt_identity" => assert_eq!(value, "same"),
            "financial_state" | "owner_binding" => assert_eq!(value, "unchanged"),
            "debit_ready" | "range_truncation" => assert_eq!(value, false),
            "writer_version" => assert_eq!(value, 1),
            "inferred_charged_watermark" | "application_count_from_cursor" => {
                assert!(value.is_null());
                assert!(
                    observed
                        .responses
                        .values()
                        .all(|response| response.get(name).is_none())
                );
            }
            other => panic!("unsupported persisted assertion {other}"),
        }
    }
}
