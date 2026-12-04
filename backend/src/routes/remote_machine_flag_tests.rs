//! Mounted feature admission: real auth, personal flag resolution, lifecycle and
//! exact Billing transactions. Only platform readiness/retained-volume metadata
//! and Lago's external protocol are local fixtures; no cluster claim is made.
use super::build_router_with_state;
use crate::{
    AppState,
    crypto::jwt,
    errors::AppResult,
    models::{
        credits::Credits,
        machine_runtime_billing::{
            INTERVAL_COLLECTION, QUOTE_COLLECTION, RATE_COLLECTION, RUN_COLLECTION,
        },
        remote_machine::{COLLECTION_NAME as MACHINES, ManagedMachine},
        user::{COLLECTION_NAME as USERS, User, UserType},
    },
    services::{
        billing::{BillingService, lago_client::*},
        feature_flag_service::{self, FlagTarget},
        remote_machine_manager::PlatformReadiness,
        remote_machine_runtime as runtime, remote_machine_service as lifecycle, role_service,
    },
    test_utils,
};
use async_trait::async_trait;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use futures::TryStreamExt;
use mongodb::{
    Database,
    bson::{self, Document, doc},
};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;
use uuid::Uuid;

const FLAG: &str = "experimental:remote-machines";
const DENIAL: &str = "Forbidden: Remote Machines are not enabled for this account";

pub(super) async fn set_enabled(db: &Database, user: &str, enabled: bool) {
    feature_flag_service::set_platform_override(
        db,
        FLAG,
        &FlagTarget::User(user.into()),
        enabled,
        user,
    )
    .await
    .unwrap();
}

/// The same LagoApi seam used by runtime integration suites, with every
/// implemented provider operation counted so denied resync proves zero I/O.
struct LocalLago {
    calls: AtomicUsize,
    rates: Mutex<Vec<PlanRate>>,
    plan: String,
}
impl LocalLago {
    fn called(&self) {
        self.calls.fetch_add(1, Ordering::SeqCst);
    }
}
#[async_trait]
impl LagoApi for LocalLago {
    async fn tax_config(
        &self,
        _: &str,
        _: &str,
    ) -> crate::errors::AppResult<crate::services::billing::lago_client::LagoTaxConfig> {
        self.called();
        Ok(crate::services::billing::taxes::zero_config())
    }
    async fn ensure_customer(&self, owner: &OwnerProvisionInput) -> AppResult<String> {
        self.called();
        Ok(owner.external_customer_id.clone())
    }
    async fn ensure_subscription(&self, customer: &str, _: &str) -> AppResult<String> {
        self.called();
        Ok(customer.into())
    }
    async fn record_event(&self, event: &LagoEvent) -> Result<LagoAck, LagoError> {
        self.called();
        Ok(LagoAck {
            transaction_id: event.transaction_id.clone(),
        })
    }
    async fn record_events_batch(&self, events: &[LagoEvent]) -> Result<Vec<LagoAck>, LagoError> {
        self.called();
        Ok(events
            .iter()
            .map(|event| LagoAck {
                transaction_id: event.transaction_id.clone(),
            })
            .collect())
    }
    async fn current_usage(&self, customer: &str, subscription: &str) -> AppResult<LagoUsage> {
        crate::services::billing::lago_client::require_subscription_id(subscription)?;
        self.called();
        Ok(LagoUsage {
            customer_id: customer.into(),
            subscription_id: subscription.into(),
            raw: json!({}),
        })
    }
    async fn wallet_balance(&self, _: &str) -> AppResult<i64> {
        self.called();
        Ok(10)
    }
    async fn entitlements(&self, _: &str) -> AppResult<Vec<Entitlement>> {
        self.called();
        Ok(vec![Entitlement {
            code: "remote-machine-runtime".into(),
            raw: json!({}),
        }])
    }
    async fn runtime_subscription(&self, id: &str) -> AppResult<RuntimeSubscription> {
        self.called();
        Ok(RuntimeSubscription {
            external_id: id.into(),
            external_customer_id: id.into(),
            plan_code: self.plan.clone(),
            status: "active".into(),
        })
    }
    async fn plan_rates(&self, _: &str) -> AppResult<PlanRates> {
        self.called();
        Ok(PlanRates {
            rates: self.rates.lock().unwrap().clone(),
            rejected: vec![],
        })
    }
    async fn sync_standard_charge(&self, _: &str, input: &ServicePriceSync) -> AppResult<()> {
        self.called();
        let exact: Credits = input.credits_per_unit.parse()?;
        let pico = i64::try_from(exact.pico()).unwrap();
        let mut rates = self.rates.lock().unwrap();
        rates.retain(|rate| rate.lago_metric_code != input.metric_code);
        rates.push(PlanRate {
            lago_metric_code: input.metric_code.clone(),
            credits_per_unit_micros: pico / 1_000_000,
            credits_per_unit_pico: Some(pico),
        });
        Ok(())
    }
}

struct Fixture {
    db: Database,
    state: AppState,
    app: Router,
    lago: Arc<LocalLago>,
    rate: String,
}
async fn fixture(label: &str) -> Fixture {
    let db = test_utils::connect_transaction_test_database(label).await;
    crate::db::ensure_indexes(&db).await.unwrap();
    role_service::seed_system_roles(&db).await.unwrap();
    let config = crate::config::AppConfig {
        billing_enabled: true,
        billing_allocations_enabled: false,
        billing_stripe_purchases: None,
        billing_stripe_checkout_buyer_details: false,
        billing_country_tax: Default::default(),
        ..test_utils::test_app_config()
    };
    let lago = Arc::new(LocalLago {
        calls: AtomicUsize::new(0),
        rates: Mutex::new(vec![]),
        plan: config.lago_plan_code.clone(),
    });
    let mut state = test_utils::test_app_state_with_config(db.clone(), config);
    state.billing = Arc::new(BillingService::new_with_lago(
        db.clone(),
        Arc::new(state.config.clone()),
        lago.clone(),
    ));
    let rate = state
        .billing
        .stage_initial_machine_runtime_rate()
        .await
        .unwrap();
    state
        .billing
        .sync_machine_runtime_rate(&rate.id)
        .await
        .unwrap();
    state.local_machine_platform = Some(Arc::new(test_utils::LocalMachinePlatform {
        profile: lifecycle::fixed_profile(format!("registry.test/full@sha256:{}", "a".repeat(64))),
        readiness: PlatformReadiness {
            configuration_ready: true,
            manager_started: true,
            namespace: "nyxid-machine",
            blockers: vec![],
            physical_acceptance: "native_state_only_no_physical_guarantee",
            lifecycle_basis: "agent_sandbox_native_observation",
        },
    }));
    let (_, private) = build_router_with_state(state.clone());
    Fixture {
        db,
        app: private.with_state(state.clone()),
        state,
        lago,
        rate: rate.id,
    }
}
async fn actor(f: &Fixture, role: &str) -> (String, String) {
    let id = Uuid::new_v4();
    let roles = role_service::get_platform_role_ids(&f.db).await.unwrap();
    let mut user = test_utils::test_user(&id.to_string(), UserType::Person);
    user.role_ids = match role {
        "admin" => vec![roles.admin],
        "operator" => vec![roles.operator],
        _ => vec![],
    };
    f.db.collection::<User>(USERS)
        .insert_one(user)
        .await
        .unwrap();
    let now = bson::DateTime::now();
    f.db.collection::<Document>(crate::models::billing_wallet::COLLECTION_NAME).insert_one(doc! {
        "_id": Uuid::new_v4().to_string(), "owner_id":id.to_string(), "lago_customer_id":id.to_string(), "lago_wallet_id":format!("wallet-{id}"), "lago_subscription_id":id.to_string(),
        "plan_kind":"prepaid", "balance_credits":Credits::from_whole(10), "reserved_credits":Credits::ZERO, "pending_lago_debits":Credits::ZERO, "pending_topup_expiry_credits":Credits::ZERO,
        "overdraft_cap_credits":Credits::ZERO,"has_payment_instrument":false,"suspended":false,"collection_state":"good","created_at":now,"updated_at":now,"balance_synced_at":now
    }).await.unwrap();
    let token = jwt::generate_access_token(
        &f.state.jwt_keys,
        &f.state.config,
        &id,
        "read write",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    (id.to_string(), token)
}
async fn request(
    f: &Fixture,
    method: &str,
    path: &str,
    token: &str,
    body: Value,
    key: &str,
) -> (StatusCode, Value) {
    let response = f
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .header("idempotency-key", key)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}
fn assert_flag_denied(response: (StatusCode, Value)) {
    assert_eq!(response.0, StatusCode::FORBIDDEN, "{}", response.1);
    assert_eq!(response.1["error"], "forbidden");
    assert_eq!(response.1["error_code"], 1002);
    assert_eq!(response.1["message"], DENIAL);
}
async fn durable(f: &Fixture) -> Vec<(String, Vec<Document>)> {
    let mut rows = vec![];
    for name in [
        MACHINES,
        crate::models::node::COLLECTION_NAME,
        crate::models::machine_free_slot::COLLECTION_NAME,
        crate::models::remote_machine_operation::COLLECTION_NAME,
        crate::models::remote_machine_outbox::COLLECTION_NAME,
        QUOTE_COLLECTION,
        RUN_COLLECTION,
        INTERVAL_COLLECTION,
        RATE_COLLECTION,
        crate::models::billing_wallet::COLLECTION_NAME,
        crate::models::usage_meter::COLLECTION_NAME,
        crate::models::credit_grant::COLLECTION_NAME,
        crate::models::usage_allowance_period::COLLECTION_NAME,
    ] {
        let values =
            f.db.collection::<Document>(name)
                .find(doc! {})
                .sort(doc! {"_id":1})
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
        rows.push((name.into(), values));
    }
    rows
}
fn create_body(free: bool, quote: Option<&str>) -> Value {
    json!({"free_slot":free,"policy_version":"remote-machine-mvp","data_policy_version":"remote-machine-data","acknowledge_shared_environment":true,"quote_id":quote,"accept_account_balance":!free})
}
fn action_body(kind: &str, revision: i64, quote: Option<&str>) -> Value {
    json!({"action":kind,"expected_revision":revision,"policy_version":"remote-machine-mvp","data_policy_version":"remote-machine-data","acknowledge_shared_environment":true,"quote_id":quote,"accept_account_balance":quote.is_some()})
}
async fn current(f: &Fixture, id: &str) -> ManagedMachine {
    lifecycle::managed_machine_for_node(&f.db, id)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn flag_global_and_personal_off_block_all_mounted_admission_before_effects_for_users_and_admins()
 {
    let f = fixture("flag_mounted_denial").await;
    for role in ["user", "admin"] {
        for scope in ["global", "personal"] {
            let (owner, token) = actor(&f, role).await;
            if scope == "global" {
                feature_flag_service::set_platform_override(
                    &f.db,
                    FLAG,
                    &FlagTarget::Global,
                    false,
                    &owner,
                )
                .await
                .unwrap();
            } else {
                set_enabled(&f.db, &owner, false).await;
            }
            let before = durable(&f).await;
            let calls = f.lago.calls.load(Ordering::SeqCst);
            for free in [true, false] {
                assert_flag_denied(
                    request(
                        &f,
                        "POST",
                        "/api/v1/remote-machine-quotes",
                        &token,
                        json!({"free_slot":free}),
                        "quote-off",
                    )
                    .await,
                );
                assert_flag_denied(
                    request(
                        &f,
                        "POST",
                        "/api/v1/remote-machines",
                        &token,
                        create_body(free, Some(&Uuid::new_v4().to_string())),
                        "create-off",
                    )
                    .await,
                );
                let node = Uuid::new_v4();
                for (path, action) in [
                    (format!("/api/v1/remote-machines/{node}/actions"), "resume"),
                    (format!("/api/v1/remote-machines/{node}/actions"), "rekey"),
                    (format!("/api/v1/remote-machines/{node}/rekey"), "rekey"),
                ] {
                    assert_flag_denied(
                        request(
                            &f,
                            "POST",
                            &path,
                            &token,
                            action_body(action, 1, None),
                            "action-off",
                        )
                        .await,
                    );
                }
            }
            assert_eq!(
                durable(&f).await,
                before,
                "{role}/{scope} denial mutated admission/funding state"
            );
            assert_eq!(
                f.lago.calls.load(Ordering::SeqCst),
                calls,
                "flag denial reached provider"
            );
            if scope == "global" {
                feature_flag_service::clear_platform_override(&f.db, FLAG, &FlagTarget::Global)
                    .await
                    .unwrap();
            }
        }
    }
    f.db.drop().await.unwrap();
}

/// No runtime is claimed here: real never-submitted safety settlement closes
/// the accepted run; retained PVC identity is the explicit external fixture.
async fn paused_fixture(f: &Fixture, id: &str) -> ManagedMachine {
    let machine = current(f, id).await;
    runtime::safety_pause(
        &f.db,
        Some(f.state.billing.clone()),
        &machine,
        "runtime_funding_unavailable",
    )
    .await
    .unwrap();
    let stopped = current(f, id).await;
    assert!(
        runtime::finalize_never_submitted(&f.db, Some(f.state.billing.clone()), &stopped)
            .await
            .unwrap()
    );
    f.db.collection::<Document>(MACHINES).update_one(doc! {"_id":id}, doc! {"$set":{"pvc_name":"fixture-retained-workspace","pvc_uid":Uuid::new_v4().to_string(),"runtime_generation":1_i64,"credential_epoch":1_i64}}).await.unwrap();
    current(f, id).await
}

#[tokio::test]
async fn flag_on_personal_users_and_admins_accept_free_paid_create_resume_and_current_replay_gate()
{
    let f = fixture("flag_mounted_success").await;
    for role in ["user", "admin"] {
        for free in [true, false] {
            let (owner, token) = actor(&f, role).await;
            let (_, other_token) = actor(&f, "user").await;
            // Default rollout is enabled for personal actors without any override row.
            let (default_status, _) = request(
                &f,
                "POST",
                "/api/v1/remote-machine-quotes",
                &token,
                json!({"free_slot":true}),
                "default-on-check",
            )
            .await;
            assert_eq!(default_status, StatusCode::OK);
            // Under a global kill switch, an enabled person does not opt another account in.
            feature_flag_service::set_platform_override(
                &f.db,
                FLAG,
                &FlagTarget::Global,
                false,
                &owner,
            )
            .await
            .unwrap();
            set_enabled(&f.db, &owner, true).await;
            assert_flag_denied(
                request(
                    &f,
                    "POST",
                    "/api/v1/remote-machine-quotes",
                    &other_token,
                    json!({"free_slot":free}),
                    "other",
                )
                .await,
            );
            feature_flag_service::clear_platform_override(&f.db, FLAG, &FlagTarget::Global)
                .await
                .unwrap();
            let (status, quote) = request(
                &f,
                "POST",
                "/api/v1/remote-machine-quotes",
                &token,
                json!({"free_slot":free}),
                "quote",
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{role}/{free}: {quote}");
            assert_eq!(quote["free_slot_requested"], free);
            assert_eq!(quote["quote_id"].is_string(), !free);
            let body = create_body(free, quote["quote_id"].as_str());
            set_enabled(&f.db, &owner, false).await;
            let before = durable(&f).await;
            let calls = f.lago.calls.load(Ordering::SeqCst);
            assert_flag_denied(
                request(
                    &f,
                    "POST",
                    "/api/v1/remote-machines",
                    &token,
                    body.clone(),
                    "create-enabled",
                )
                .await,
            );
            assert_eq!(
                durable(&f).await,
                before,
                "valid quote denied before first create must remain unconsumed"
            );
            assert_eq!(f.lago.calls.load(Ordering::SeqCst), calls);
            set_enabled(&f.db, &owner, true).await;
            let (status, created) = request(
                &f,
                "POST",
                "/api/v1/remote-machines",
                &token,
                body.clone(),
                "create-enabled",
            )
            .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{role}/{free}: {created}");
            let id = created["machine"]["node_id"].as_str().unwrap();
            if !free {
                assert!(current(&f, id).await.runtime_run_id.is_some());
            }
            set_enabled(&f.db, &owner, false).await;
            let before = durable(&f).await;
            assert_flag_denied(
                request(
                    &f,
                    "POST",
                    "/api/v1/remote-machines",
                    &token,
                    body.clone(),
                    "create-enabled",
                )
                .await,
            );
            assert_eq!(durable(&f).await, before);
            set_enabled(&f.db, &owner, true).await;
            let (status, replay) = request(
                &f,
                "POST",
                "/api/v1/remote-machines",
                &token,
                body,
                "create-enabled",
            )
            .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{replay}");
            assert_eq!(replay["replayed"], true);
            assert_eq!(replay["machine"]["node_id"], id);
            let paused = paused_fixture(&f, id).await;
            let (status, quote) = request(
                &f,
                "POST",
                "/api/v1/remote-machine-quotes",
                &token,
                json!({"free_slot":free,"machine_id":id}),
                "resume-quote",
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{role}/{free}: {quote}");
            let body = action_body("resume", paused.revision, quote["quote_id"].as_str());
            let path = format!("/api/v1/remote-machines/{id}/actions");
            set_enabled(&f.db, &owner, false).await;
            let before = durable(&f).await;
            assert_flag_denied(
                request(
                    &f,
                    "POST",
                    "/api/v1/remote-machine-quotes",
                    &token,
                    json!({"free_slot":free,"machine_id":id}),
                    "resume-quote-off",
                )
                .await,
            );
            assert_flag_denied(
                request(&f, "POST", &path, &token, body.clone(), "resume-enabled").await,
            );
            for (suffix, kind) in [("actions", "rekey"), ("rekey", "rekey")] {
                assert_flag_denied(
                    request(
                        &f,
                        "POST",
                        &format!("/api/v1/remote-machines/{id}/{suffix}"),
                        &token,
                        action_body(kind, paused.revision, None),
                        "rekey-off",
                    )
                    .await,
                );
            }
            assert_eq!(durable(&f).await, before);
            set_enabled(&f.db, &owner, true).await;
            let (status, resumed) =
                request(&f, "POST", &path, &token, body.clone(), "resume-enabled").await;
            assert_eq!(status, StatusCode::ACCEPTED, "{role}/{free}: {resumed}");
            assert_eq!(resumed["operation"]["action"], "resume");
            assert_eq!(current(&f, id).await.pvc_uid, paused.pvc_uid);
            if !free {
                assert_ne!(current(&f, id).await.runtime_run_id, paused.runtime_run_id);
            }
            set_enabled(&f.db, &owner, false).await;
            let before = durable(&f).await;
            assert_flag_denied(
                request(&f, "POST", &path, &token, body.clone(), "resume-enabled").await,
            );
            assert_eq!(durable(&f).await, before);
            set_enabled(&f.db, &owner, true).await;
            let (status, replay) = request(&f, "POST", &path, &token, body, "resume-enabled").await;
            assert_eq!(status, StatusCode::ACCEPTED, "{replay}");
            assert_eq!(replay["operation"]["id"], resumed["operation"]["id"]);
        }
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn flag_on_rekey_dedicated_and_generic_paths_accept_and_replay_only_while_enabled() {
    let f = fixture("flag_mounted_rekey").await;
    for role in ["user", "admin"] {
        for free in [true, false] {
            for suffix in ["rekey", "actions"] {
                let (owner, token) = actor(&f, role).await;
                set_enabled(&f.db, &owner, true).await;
                let (status, quote) = request(
                    &f,
                    "POST",
                    "/api/v1/remote-machine-quotes",
                    &token,
                    json!({"free_slot":free}),
                    "quote",
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{quote}");
                let (status, created) = request(
                    &f,
                    "POST",
                    "/api/v1/remote-machines",
                    &token,
                    create_body(free, quote["quote_id"].as_str()),
                    "create",
                )
                .await;
                assert_eq!(status, StatusCode::ACCEPTED, "{created}");
                let id = created["machine"]["node_id"].as_str().unwrap();
                let paused = paused_fixture(&f, id).await;
                let body = action_body("rekey", paused.revision, None);
                let path = format!("/api/v1/remote-machines/{id}/{suffix}");
                let (status, accepted) =
                    request(&f, "POST", &path, &token, body.clone(), "rekey").await;
                assert_eq!(
                    status,
                    StatusCode::ACCEPTED,
                    "{role}/{free}/{suffix}: {accepted}"
                );
                assert_eq!(accepted["operation"]["action"], "rekey");
                set_enabled(&f.db, &owner, false).await;
                let before = durable(&f).await;
                assert_flag_denied(request(&f, "POST", &path, &token, body.clone(), "rekey").await);
                assert_eq!(durable(&f).await, before);
                set_enabled(&f.db, &owner, true).await;
                let (status, replay) = request(&f, "POST", &path, &token, body, "rekey").await;
                assert_eq!(status, StatusCode::ACCEPTED, "{replay}");
                assert_eq!(replay["operation"]["id"], accepted["operation"]["id"]);
            }
        }
    }
    f.db.drop().await.unwrap();
}

fn rate_body() -> Value {
    json!({"profile_version":"remote-machine","credits_per_second":"0.000040"})
}

#[tokio::test]
async fn flag_runtime_rate_writes_require_human_admin_and_personal_enable_while_reads_remain_available()
 {
    let f = fixture("flag_rate_authority").await;
    let (admin, admin_token) = actor(&f, "admin").await;
    let (operator, operator_token) = actor(&f, "operator").await;
    let (user, user_token) = actor(&f, "user").await;
    let paths = [
        "/api/v1/admin/billing/runtime/rates".into(),
        format!("/api/v1/admin/billing/runtime/rates/{}/resync", f.rate),
        format!("/api/v1/admin/billing/runtime/rates/{}/retire", f.rate),
    ];
    for scope in ["global", "personal"] {
        if scope == "global" {
            feature_flag_service::set_platform_override(
                &f.db,
                FLAG,
                &FlagTarget::Global,
                false,
                &admin,
            )
            .await
            .unwrap();
        } else {
            set_enabled(&f.db, &admin, false).await;
        }
        let before = durable(&f).await;
        let calls = f.lago.calls.load(Ordering::SeqCst);
        for path in &paths {
            assert_flag_denied(request(&f, "POST", path, &admin_token, rate_body(), "rate").await);
        }
        assert_eq!(durable(&f).await, before);
        assert_eq!(
            f.lago.calls.load(Ordering::SeqCst),
            calls,
            "denied resync contacted Lago"
        );
        for token in [&admin_token, &operator_token] {
            let (status, view) = request(
                &f,
                "GET",
                "/api/v1/admin/billing/runtime",
                token,
                Value::Null,
                "read",
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{view}");
            assert_eq!(view["rates"].as_array().unwrap().len(), 1);
        }
        if scope == "global" {
            feature_flag_service::clear_platform_override(&f.db, FLAG, &FlagTarget::Global)
                .await
                .unwrap();
        }
    }
    for person in [&admin, &operator, &user] {
        set_enabled(&f.db, person, true).await;
    }
    let id = Uuid::parse_str(&admin).unwrap();
    let external_client = "external-fixture";
    let now = chrono::Utc::now();
    f.db.collection::<crate::models::oauth_client::OauthClient>(
        crate::models::oauth_client::COLLECTION_NAME,
    )
    .insert_one(crate::models::oauth_client::OauthClient {
        id: external_client.into(),
        client_name: "Runtime rate human-only fixture".into(),
        client_secret_hash: String::new(),
        redirect_uris: vec![],
        allowed_scopes: "read write".into(),
        scope_provenance: Default::default(),
        grant_types: "authorization_code".into(),
        client_type: "public".into(),
        is_active: true,
        delegation_scopes: String::new(),
        default_service_catalog_slugs: vec![],
        broker_capability_enabled: false,
        first_party_management: false,
        revocation_webhook_url: None,
        revocation_webhook_secret_encrypted: None,
        connection_webhook_url: None,
        connection_webhook_secret_encrypted: None,
        connection_webhook_key_id: None,
        secret_context_versions: Default::default(),
        connection_webhook_enabled: false,
        created_by: None,
        created_at: now,
        updated_at: now,
    })
    .await
    .unwrap();
    let consent = crate::services::consent_service::grant_consent(
        &f.db,
        &admin,
        external_client,
        "read write",
    )
    .await
    .unwrap();
    let reference = crate::services::consent_service::protected_reference(&consent).unwrap();
    let external = jwt::generate_oauth_access_token_with_consent(
        &f.state.jwt_keys,
        &f.state.config,
        &id,
        "read write",
        None,
        None,
        None,
        None,
        None,
        external_client,
        Some(&reference),
    )
    .unwrap();
    let claims = jwt::verify_token(&f.state.jwt_keys, &f.state.config, &external).unwrap();
    crate::services::oauth_token_authority_service::validate_claims(&f.db, &claims)
        .await
        .expect(
            "external fixture must have live OAuth authority before testing the human-only gate",
        );
    let delegated = jwt::generate_delegated_access_token(
        &f.state.jwt_keys,
        &f.state.config,
        &id,
        "account:read",
        "delegated-fixture",
        60,
        None,
    )
    .unwrap();
    let key = crate::services::key_service::create_api_key(
        &f.db,
        &admin,
        "Rate fixture",
        "proxy",
        None,
        None,
        Some(&[]),
        Some(&[]),
        Some(true),
        Some(true),
        Some(false),
        None,
        None,
        Some("codex"),
        None,
    )
    .await
    .unwrap();
    let before = durable(&f).await;
    let calls = f.lago.calls.load(Ordering::SeqCst);
    for (kind, token) in [
        ("user", user_token.as_str()),
        ("operator", operator_token.as_str()),
        ("external", external.as_str()),
        ("delegated", delegated.as_str()),
        ("api-key", key.full_key.as_str()),
    ] {
        for path in &paths {
            let (status, error) =
                request(&f, "POST", path, token, rate_body(), "denied-rate").await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{kind}/{path}: {error}");
            assert_ne!(
                error["message"], DENIAL,
                "flag must not replace {kind} authority checks"
            );
            if matches!(kind, "user" | "operator") {
                assert_eq!(error["message"], "Forbidden: Admin access required");
            }
        }
    }
    assert_eq!(durable(&f).await, before);
    assert_eq!(f.lago.calls.load(Ordering::SeqCst), calls);
    let (status, denied) = request(
        &f,
        "GET",
        "/api/v1/admin/billing/runtime",
        &user_token,
        Value::Null,
        "read",
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    for token in [&admin_token, &operator_token] {
        let (status, view) = request(
            &f,
            "GET",
            "/api/v1/admin/billing/runtime",
            token,
            Value::Null,
            "read",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{view}");
    }
    let (status, staged) = request(&f, "POST", &paths[0], &admin_token, rate_body(), "stage").await;
    assert_eq!(status, StatusCode::OK, "{staged}");
    let rate = staged["rate_version"].as_str().unwrap();
    let calls = f.lago.calls.load(Ordering::SeqCst);
    let (status, synced) = request(
        &f,
        "POST",
        &format!("/api/v1/admin/billing/runtime/rates/{rate}/resync"),
        &admin_token,
        json!({}),
        "sync",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{synced}");
    assert_eq!(synced["synced"], true);
    assert!(f.lago.calls.load(Ordering::SeqCst) > calls);
    let (status, retired) = request(
        &f,
        "POST",
        &format!("/api/v1/admin/billing/runtime/rates/{rate}/retire"),
        &admin_token,
        json!({}),
        "retire",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{retired}");
    assert_eq!(retired["retired"], true);
    let row =
        f.db.collection::<Document>(RATE_COLLECTION)
            .find_one(doc! {"_id":rate})
            .await
            .unwrap()
            .unwrap();
    assert!(row.get_bool("retired").unwrap());
    assert_eq!(row.get_str("sync_status").unwrap(), "synced");
    f.db.drop().await.unwrap();
}

/// Exercise production readiness consumers with explicit native observation
/// and live Node lease fixtures (no running container or Kubernetes is implied).
async fn ready_fixture(f: &Fixture, id: &str) -> ManagedMachine {
    let created = current(f, id).await;
    let advanced =
        lifecycle::advance_runtime_generation(&f.db, id, created.revision, 0, None, None)
            .await
            .unwrap();
    let bound = lifecycle::apply_runtime_observation(
        &f.db,
        lifecycle::RuntimeObservationInput {
            machine_id: advanced.node_id.clone(),
            sandbox_uid: Uuid::new_v4().to_string(),
            pod_uid: Some(Uuid::new_v4().to_string()),
            pvc_name: Some("fixture-workspace".into()),
            pvc_uid: Some(Uuid::new_v4().to_string()),
            ready: true,
            physically_stopped: false,
            source: "local-native-api-fixture".into(),
            now: None,
        },
    )
    .await
    .unwrap();
    let deadline = bound
        .funded_until
        .unwrap_or(chrono::Utc::now() + chrono::Duration::minutes(5));
    let bound = runtime::install_test_coverage(&f.db, &bound, deadline)
        .await
        .unwrap();
    crate::services::remote_machine_native::activate(&f.db, &bound)
        .await
        .unwrap();
    let delivery = Uuid::new_v4().to_string();
    lifecycle::accept_bootstrap_delivery(
        &f.db,
        id,
        bound.runtime_generation,
        bound.credential_epoch,
        &delivery,
        "sealed-local-fixture",
    )
    .await
    .unwrap();
    let binding = nyxid_machine::managed::Binding {
        node_id: id.into(),
        sandbox_uid: bound.sandbox_uid.clone().unwrap(),
        pod_uid: bound.pod_uid.clone().unwrap(),
        runtime_generation: bound.runtime_generation as u64,
        credential_epoch: bound.credential_epoch as u64,
        writer_fence: bound.writer_fence.clone(),
        operation_id: bound.active_operation_id.clone().unwrap(),
        delivery_id: delivery,
    };
    let connection = Uuid::new_v4().to_string();
    let now = chrono::Utc::now();
    let profile = nyxid_machine::MachineProfile {
        version: nyxid_machine::PROTOCOL_VERSION,
        runtime_id: Uuid::new_v4().to_string(),
        shell: true,
        files: true,
        browser: Some(false),
        roots: vec!["/workspace".into()],
        authority_versions: vec![nyxid_machine::authority::VERSION],
        commands_isolated: Some(true),
        os: "linux".into(),
        arch: "aarch64".into(),
        ..Default::default()
    };
    let lease = doc! {"instance_name":"local-flag-test","generation_id":Uuid::new_v4().to_string(),"connection_id":&connection,"internal_base_url":"http://127.0.0.1","claimed_at":bson::DateTime::from_chrono(now),"renewed_at":bson::DateTime::from_chrono(now),"expires_at":bson::DateTime::from_chrono(now+chrono::Duration::minutes(5)),"capabilities_resolved":true};
    f.db.collection::<Document>(crate::models::node::COLLECTION_NAME).update_one(doc! {"_id":id}, doc! {"$set":{"is_active":true,"status":"online","connection_owner":lease,"machine":bson::to_bson(&profile).unwrap()}}).await.unwrap();
    crate::services::remote_machine_manager::mark_runtime_online_with_billing(
        &f.db,
        id,
        &binding,
        &connection,
        f.state.billing.clone(),
    )
    .await
    .unwrap();
    let ready = current(f, id).await;
    assert_eq!(
        ready.resource_state,
        crate::models::remote_machine::ResourceState::Ready
    );
    ready
}

#[tokio::test]
async fn flag_off_after_running_preserves_mounted_owner_reads_pause_delete_and_owner_authority() {
    let f = fixture("flag_off_management").await;
    for free in [true, false] {
        let (owner, token) = actor(&f, "user").await;
        let (_, foreign_token) = actor(&f, "user").await;
        set_enabled(&f.db, &owner, true).await;
        let (status, quote) = request(
            &f,
            "POST",
            "/api/v1/remote-machine-quotes",
            &token,
            json!({"free_slot":free}),
            "quote",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{quote}");
        let (status, created) = request(
            &f,
            "POST",
            "/api/v1/remote-machines",
            &token,
            create_body(free, quote["quote_id"].as_str()),
            "create",
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");
        let id = created["machine"]["node_id"].as_str().unwrap();
        let ready = ready_fixture(&f, id).await;
        set_enabled(&f.db, &owner, false).await;
        let off_machine = current(&f, id).await;
        assert_eq!(
            off_machine.resource_state,
            crate::models::remote_machine::ResourceState::Ready,
            "flag change must not auto-pause"
        );
        for path in [
            "/api/v1/remote-machines".into(),
            "/api/v1/remote-machine-entitlement".into(),
            format!("/api/v1/remote-machines/{id}"),
            format!("/api/v1/remote-machines/{id}/operations"),
            format!("/api/v1/remote-machines/{id}/events"),
            format!("/api/v1/remote-machines/{id}/billing"),
            format!("/api/v1/remote-machines/{id}/billing/runs"),
            format!("/api/v1/remote-machines/{id}/usage"),
        ] {
            let (status, value) = request(&f, "GET", &path, &token, Value::Null, "read").await;
            let expected = if free && path == format!("/api/v1/remote-machines/{id}/billing") {
                StatusCode::NOT_FOUND // Free Machines have no runtime billing contract.
            } else {
                StatusCode::OK
            };
            assert_eq!(status, expected, "{free}/{path}: {value}");
            if expected == StatusCode::NOT_FOUND {
                assert_eq!(
                    value["message"],
                    "Not found: runtime billing contract not found"
                );
            }
        }
        let path = format!("/api/v1/remote-machines/{id}");
        let (status, denied) =
            request(&f, "GET", &path, &foreign_token, Value::Null, "foreign").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{denied}");
        let before = durable(&f).await;
        for (method, endpoint, body) in [
            (
                "POST",
                format!("{path}/actions"),
                action_body("pause", ready.revision, None),
            ),
            (
                "DELETE",
                path.clone(),
                json!({"expected_revision":ready.revision,"data_policy_version":"remote-machine-data","acknowledge_data_loss":true}),
            ),
        ] {
            let (status, denied) =
                request(&f, method, &endpoint, &foreign_token, body, "foreign").await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{denied}");
        }
        assert_eq!(durable(&f).await, before);
        let (status, pause) = request(
            &f,
            "POST",
            &format!("{path}/actions"),
            &token,
            action_body("pause", ready.revision, None),
            "pause-off",
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{pause}");
        assert_eq!(pause["operation"]["action"], "pause");
        let stopping = current(&f, id).await;
        assert_eq!(
            stopping.resource_state,
            crate::models::remote_machine::ResourceState::Stopping
        );
        // Trusted external stop observation passes through production evidence,
        // exact settlement and native finality, while the flag remains OFF.
        let observation = crate::models::remote_machine::NativeRuntimeObservation {
            sandbox_uid: stopping.sandbox_uid.clone().unwrap(),
            pod_uid: stopping.pod_uid.clone(),
            runtime_generation: stopping.runtime_generation,
            credential_epoch: stopping.credential_epoch,
            writer_fence: stopping.writer_fence.clone(),
            operation_id: stopping.active_operation_id.clone().unwrap(),
            sandbox_generation: stopping
                .native_observation
                .as_ref()
                .map_or(1, |o| o.sandbox_generation + 1),
            sandbox_resource_version: Uuid::new_v4().to_string(),
            observed_at: chrono::DateTime::from_timestamp_millis(
                chrono::Utc::now().timestamp_millis(),
            )
            .unwrap(),
            running: false,
            suspended: true,
            stop_confirmed: true,
            run_not_after: stopping.funded_until.or(stopping.native_run_not_after),
            evidence_ref: format!("local-native-stop-fixture:{}", Uuid::new_v4()),
        };
        let stopped = crate::services::remote_machine_native::record(
            &f.db,
            &stopping,
            &observation,
            Document::new(),
        )
        .await
        .unwrap();
        runtime::native_observe_and_settle(&f.db, f.state.billing.clone(), &stopped, &observation)
            .await
            .unwrap();
        let paused = crate::services::remote_machine_native::finalize_stop(&f.db, &stopped, None)
            .await
            .unwrap();
        let (status, deleted) = request(&f, "DELETE", &path, &token, json!({"expected_revision":paused.revision,"data_policy_version":"remote-machine-data","acknowledge_data_loss":true}), "delete-off").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{deleted}");
        assert_eq!(deleted["operation"]["action"], "delete");
        assert_eq!(
            current(&f, id).await.resource_state,
            crate::models::remote_machine::ResourceState::Deleting
        );
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn create_recovery_retry_and_cancel_share_original_paid_identity() {
    use crate::models::remote_machine_operation::COLLECTION_NAME as OPERATIONS;
    let f = fixture("create_recovery_owner_routes").await;
    let (owner, token) = actor(&f, "user").await;
    let (other, foreign) = actor(&f, "user").await;
    for id in [&owner, &other] {
        set_enabled(&f.db, id, true).await;
    }
    let (_, quote) = request(
        &f,
        "POST",
        "/api/v1/remote-machine-quotes",
        &token,
        json!({"free_slot":false}),
        "quote",
    )
    .await;
    let (status, created) = request(
        &f,
        "POST",
        "/api/v1/remote-machines",
        &token,
        create_body(false, quote["quote_id"].as_str()),
        "original",
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let id = created["operation"]["id"].as_str().unwrap();
    let path = format!("/api/v1/remote-machine-operations/{id}");
    let retry = format!("{path}/retry-create");
    let cancel = format!("{path}/cancel-create");
    let body = json!({"expected_retry_count":2});
    let ops = f.db.collection::<Document>(OPERATIONS);
    ops.update_one(doc!{"_id":id}, doc!{"$set":{"retry_count":2_i64,
        "next_attempt_at":bson::DateTime::from_chrono(chrono::Utc::now()+chrono::Duration::minutes(1))}}).await.unwrap();
    let before = durable(&f).await;
    for endpoint in [&retry, &cancel] {
        assert_eq!(
            request(&f, "POST", endpoint, &foreign, body.clone(), "other")
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }
    for _ in 0..2 {
        let (status, result) = request(&f, "POST", &retry, &token, body.clone(), "repeat").await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["operation"]["id"], id);
        assert_eq!(result["operation"]["retry_count"], 2);
        assert_eq!(result["operation"]["create_retry_limit"], 10);
        assert_eq!(
            result["operation"]["machine_id"],
            created["machine"]["node_id"]
        );
    }
    let after = durable(&f).await;
    for ((name, original), (_, actual)) in before.iter().zip(&after) {
        if name == OPERATIONS {
            assert_eq!(actual.len(), 1);
            assert!(
                actual[0].get_datetime("next_attempt_at").unwrap()
                    < original[0].get_datetime("next_attempt_at").unwrap()
            );
        } else {
            assert_eq!(original, actual, "{name}");
        }
    }
    set_enabled(&f.db, &owner, false).await;
    assert_flag_denied(request(&f, "POST", &retry, &token, body, "off").await);
    let mut first = None;
    for _ in 0..2 {
        let (status, result) = request(&f, "POST", &cancel, &token, Value::Null, "cancel").await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["operation"]["id"], id);
        assert_eq!(result["operation"]["state"], "failed");
        assert_eq!(result["operation"]["error_code"], "create_cancelled");
        let state = durable(&f).await;
        if let Some(original) = &first {
            assert_eq!(original, &state);
        }
        first = Some(state);
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn create_recovery_owner_read_settles_overdue_create_without_manager_io() {
    use crate::models::remote_machine_operation::COLLECTION_NAME as OPERATIONS;
    let f = fixture("create_recovery_overdue_read").await;
    let (owner, token) = actor(&f, "user").await;
    set_enabled(&f.db, &owner, true).await;
    let (status, created) = request(
        &f,
        "POST",
        "/api/v1/remote-machines",
        &token,
        create_body(true, None),
        "create",
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let id = created["operation"]["id"].as_str().unwrap();
    f.db.collection::<Document>(OPERATIONS).update_one(doc!{"_id":id},doc!{"$set":{"created_at":bson::DateTime::from_chrono(chrono::Utc::now()-chrono::Duration::minutes(16))}}).await.unwrap();
    let (status, result) = request(
        &f,
        "GET",
        &format!("/api/v1/remote-machine-operations/{id}"),
        &token,
        Value::Null,
        "read",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["operation"]["state"], "failed");
    assert_eq!(
        result["operation"]["error_code"],
        "expansion_deadline_exceeded"
    );
    assert!(result["operation"]["terminal_at"].is_string());
    assert!(result["operation"]["next_attempt_at"].is_null());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn pause_recovery_review_refused_create_deletes_from_stopping_after_live_absence() {
    use crate::models::remote_machine_outbox::{COLLECTION_NAME as OUTBOX, MachineEffectOutbox};
    use crate::services::remote_machine_manager::Manager;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    let f = fixture("review_refused_direct_delete").await;
    for free in [true, false] {
        let (_, token) = actor(&f, "user").await;
        let (_, quote) = request(
            &f,
            "POST",
            "/api/v1/remote-machine-quotes",
            &token,
            json!({"free_slot":free}),
            "quote",
        )
        .await;
        let (status, created) = request(
            &f,
            "POST",
            "/api/v1/remote-machines",
            &token,
            create_body(free, quote["quote_id"].as_str()),
            "create",
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{created}");
        let id = created["machine"]["node_id"].as_str().unwrap();
        let machine = current(&f, id).await;
        let effect =
            f.db.collection::<MachineEffectOutbox>(OUTBOX)
                .find_one(doc! {"operation_id":&machine.active_operation_id})
                .await
                .unwrap()
                .unwrap();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("GET")).and(path("/apis/storage.k8s.io/v1/storageclasses/fixture"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"kind":"StorageClass","apiVersion":"storage.k8s.io/v1","metadata":{"name":"fixture","uid":"class"},"provisioner":"fixture.csi"})))
            .with_priority(1).mount(&server).await;
        Mock::given(method("PATCH")).respond_with(ResponseTemplate::new(403).set_body_json(json!({"kind":"Status","apiVersion":"v1","status":"Failure","code":403,"reason":"QuotaExceeded",
            "details":{"group":"agents.x-k8s.io","kind":"sandboxes","name":machine.sandbox_name},"message":"exceeded quota: fixture"}))).expect(1).mount(&server).await;
        let manager = Manager {
            db: f.db.clone(),
            billing: Some(f.state.billing.clone()),
            api: nyxid_machine_updater::sandbox::SandboxApi::new(
                server.uri().parse().unwrap(),
                None,
            )
            .unwrap(),
            storage_class: Some("fixture".into()),
            namespace: "nyxid-machine".into(),
            bootstrap_base_url: "https://nyxid.test".into(),
        };
        assert!(manager.apply_effect(&effect).await.is_err());
        let stopping = current(&f, id).await;
        assert_eq!(stopping.resource_state.as_str(), "stopping");
        assert!(stopping.runtime_submission_started_at.is_some());
        let mut body = action_body("delete", stopping.revision, None);
        body["acknowledge_data_loss"] = json!(true);
        let (status, accepted) = request(
            &f,
            "POST",
            &format!("/api/v1/remote-machines/{id}/actions"),
            &token,
            body,
            "delete",
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
        server.reset().await;
        assert!(
            lifecycle::finalize_unallocated_delete(&f.db, id)
                .await
                .unwrap()
                .is_none(),
            "local deletion cannot infer submitted-request absence"
        );
        // A later row proves the local safety pass continues past this refusal.
        let (_, other_token) = actor(&f, "user").await;
        let (status, other) = request(
            &f,
            "POST",
            "/api/v1/remote-machines",
            &other_token,
            create_body(true, None),
            "other-create",
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{other}");
        let other_id = other["machine"]["node_id"].as_str().unwrap();
        f.db.collection::<Document>(MACHINES)
            .update_one(
                doc! {"_id":id},
                doc! {"$set":{"local_safety_checked_at":bson::DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
        f.db.collection::<Document>(MACHINES)
            .update_one(
                doc! {"_id":other_id},
                doc! {"$set":{"local_safety_checked_at":bson::DateTime::now()}},
            )
            .await
            .unwrap();
        f.db.collection::<Document>(crate::models::remote_machine_operation::COLLECTION_NAME).update_one(doc! {"_id":other["operation"]["id"].as_str().unwrap()},doc! {"$set":{"deadline_at":bson::DateTime::from_chrono(chrono::Utc::now()-chrono::Duration::seconds(1))}}).await.unwrap();
        runtime::maintain_local_safety(&f.db, f.state.billing.clone())
            .await
            .unwrap();
        assert_eq!(
            current(&f, other_id).await.resource_state.as_str(),
            "paused"
        );
        assert_eq!(current(&f, id).await.resource_state.as_str(), "deleting");
        assert!(
            server.received_requests().await.unwrap().is_empty(),
            "local safety performs no Kubernetes reads"
        );
        let endpoint = format!(
            "/apis/agents.x-k8s.io/v1beta1/namespaces/{}/sandboxes/{}",
            machine.sandbox_namespace, machine.sandbox_name
        );
        if free {
            Mock::given(method("GET"))
                .and(path(&endpoint))
                .respond_with(ResponseTemplate::new(404))
                .mount(&server)
                .await;
            let snapshot = current(&f, id).await;
            assert!(
                manager
                    .api
                    .get(&snapshot.sandbox_namespace, &snapshot.sandbox_name)
                    .await
                    .unwrap()
                    .is_none()
            );
            f.db.collection::<Document>(MACHINES)
                .update_one(doc! {"_id":id}, doc! {"$inc":{"revision":1_i64}})
                .await
                .unwrap();
            assert!(
                lifecycle::finalize_unallocated_delete_after_absence(&f.db, &snapshot)
                    .await
                    .unwrap()
                    .is_none(),
                "an absence read cannot authorize a newer revision"
            );
            server.reset().await;
        }
        Mock::given(method("GET"))
            .and(path(endpoint))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        crate::services::remote_machine_delete_recovery::advance(&manager, &current(&f, id).await)
            .await
            .unwrap();
        let deleted = current(&f, id).await;
        assert_eq!(deleted.resource_state.as_str(), "deleted");
        if free {
            let slot =
                f.db.collection::<Document>(crate::models::machine_free_slot::COLLECTION_NAME)
                    .find_one(doc! {"machine_id":id})
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(slot.get_str("state").unwrap(), "released");
        } else {
            let run =
                f.db.collection::<Document>(RUN_COLLECTION)
                    .find_one(doc! {"_id":&deleted.runtime_run_id})
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(run.get_str("state").unwrap(), "closed");
            assert_eq!(run.get_i64("cumulative_seconds").unwrap(), 0);
            assert!(run.get_i64("stop_ns").is_ok());
        }
        assert!(
            server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .all(|r| r.method.as_str() == "GET")
        );
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn pause_recovery_refused_free_and_paid_create_quote_resume_and_delete() {
    use crate::models::remote_machine_outbox::{COLLECTION_NAME as OUTBOX, MachineEffectOutbox};
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    let f = fixture("pause_refused_routes").await;
    for free in [true, false] {
        for resume in [true, false] {
            let (_, token) = actor(&f, "user").await;
            let (status, quote) = request(
                &f,
                "POST",
                "/api/v1/remote-machine-quotes",
                &token,
                json!({"free_slot":free}),
                "initial-quote",
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{quote}");
            let (status, created) = request(
                &f,
                "POST",
                "/api/v1/remote-machines",
                &token,
                create_body(free, quote["quote_id"].as_str()),
                "create",
            )
            .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{created}");
            let id = created["machine"]["node_id"].as_str().unwrap();
            let machine = current(&f, id).await;
            let effect =
                f.db.collection::<MachineEffectOutbox>(OUTBOX)
                    .find_one(doc! {"operation_id":&machine.active_operation_id})
                    .await
                    .unwrap()
                    .unwrap();
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(404))
                .mount(&server)
                .await;
            Mock::given(method("GET")).and(path("/apis/storage.k8s.io/v1/storageclasses/fixture"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"kind":"StorageClass","apiVersion":"storage.k8s.io/v1","metadata":{"name":"fixture","uid":"class"},"provisioner":"fixture.csi"})))
                .with_priority(1).mount(&server).await;
            let (status, reason, code) = if resume {
                (403, "QuotaExceeded", "create_quota_exceeded")
            } else {
                (503, "CapacityUnavailable", "create_capacity_unavailable")
            };
            Mock::given(method("PATCH")).respond_with(ResponseTemplate::new(status).set_body_json(json!({"kind":"Status","apiVersion":"v1","status":"Failure","code":status,"reason":reason,
                "details":{"group":"agents.x-k8s.io","kind":"sandboxes","name":machine.sandbox_name},"message":"exceeded quota: private-refusal-detail"}))).expect(1).mount(&server).await;
            let manager = crate::services::remote_machine_manager::Manager {
                db: f.db.clone(),
                billing: Some(f.state.billing.clone()),
                api: nyxid_machine_updater::sandbox::SandboxApi::new(
                    server.uri().parse().unwrap(),
                    None,
                )
                .unwrap(),
                storage_class: Some("fixture".into()),
                namespace: "nyxid-machine".into(),
                bootstrap_base_url: "https://nyxid.test".into(),
            };
            assert!(manager.apply_effect(&effect).await.is_err());
            let dispatched =
                f.db.collection::<MachineEffectOutbox>(OUTBOX)
                    .find_one(doc! {"_id":&effect.id})
                    .await
                    .unwrap()
                    .unwrap();
            let dispatches = dispatched.submission.unwrap().dispatches;
            assert_eq!(dispatches.len(), 1);
            assert!(!dispatches[0].cancelled_before_dispatch);
            assert!(dispatches[0].completed_at.is_some());
            assert_eq!(dispatches[0].refused_code.as_deref(), Some(code));
            let stopping = current(&f, id).await;
            let stop =
                f.db.collection::<MachineEffectOutbox>(OUTBOX)
                    .find_one(doc! {"operation_id":&stopping.active_operation_id})
                    .await
                    .unwrap()
                    .unwrap();
            manager.apply_effect(&stop).await.unwrap();
            let paused = current(&f, id).await;
            assert_eq!(paused.resource_state.as_str(), "paused");
            assert_eq!(
                paused.last_runtime_evidence.as_ref().unwrap().source,
                "kubernetes-create-refused"
            );
            manager.observe(&paused).await.unwrap();
            if !free {
                let run =
                    f.db.collection::<Document>(RUN_COLLECTION)
                        .find_one(doc! {"_id":&paused.runtime_run_id})
                        .await
                        .unwrap()
                        .unwrap();
                assert_eq!(run.get_str("state").unwrap(), "closed");
                assert_eq!(
                    run.get_i64("cumulative_seconds").unwrap(),
                    0,
                    "unused runtime must settle zero seconds"
                );
                assert!(run.get("ready_ns").is_none_or(|v| v == &bson::Bson::Null));
            }
            let (status, quote) = request(
                &f,
                "POST",
                "/api/v1/remote-machine-quotes",
                &token,
                json!({"free_slot":free,"machine_id":id}),
                "resume-quote",
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{free}: {quote}");
            assert_eq!(quote["quota"]["operation"], "create");
            if resume {
                let (status, accepted) = request(
                    &f,
                    "POST",
                    &format!("/api/v1/remote-machines/{id}/actions"),
                    &token,
                    action_body("resume", paused.revision, quote["quote_id"].as_str()),
                    "resume",
                )
                .await;
                assert_eq!(status, StatusCode::ACCEPTED, "{free}: {accepted}");
            } else {
                let mut body = action_body("delete", paused.revision, None);
                body["acknowledge_data_loss"] = json!(true);
                let (status, accepted) = request(
                    &f,
                    "POST",
                    &format!("/api/v1/remote-machines/{id}/actions"),
                    &token,
                    body,
                    "delete",
                )
                .await;
                assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
                let deleted = lifecycle::finalize_unallocated_delete(&f.db, id)
                    .await
                    .unwrap()
                    .expect("refused runtime can be deleted");
                assert_eq!(deleted.resource_state.as_str(), "deleted");
                if free {
                    let slot = f
                        .db
                        .collection::<Document>(crate::models::machine_free_slot::COLLECTION_NAME)
                        .find_one(doc! {"machine_id":id})
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(slot.get_str("state").unwrap(), "released");
                }
            }
            assert_eq!(
                server
                    .received_requests()
                    .await
                    .unwrap()
                    .iter()
                    .filter(|r| r.method.as_str() == "PATCH")
                    .count(),
                1,
                "Pause must never create a Suspended Sandbox"
            );
        }
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn pause_recovery_paid_pending_pod_stops_at_zero_and_resumes_on_its_initial_workspace() {
    use crate::models::remote_machine_outbox::{COLLECTION_NAME as OUTBOX, MachineEffectOutbox};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let f = fixture("pause_paid_pending_route").await;
    let (_, token) = actor(&f, "user").await;
    let (_, quote) = request(
        &f,
        "POST",
        "/api/v1/remote-machine-quotes",
        &token,
        json!({"free_slot":false}),
        "quote",
    )
    .await;
    let (status, created) = request(
        &f,
        "POST",
        "/api/v1/remote-machines",
        &token,
        create_body(false, quote["quote_id"].as_str()),
        "create",
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let id = created["machine"]["node_id"].as_str().unwrap();
    let server = MockServer::start().await;
    let saved = Arc::new(Mutex::new(None::<Value>));
    let state = saved.clone();
    Mock::given(wiremock::matchers::any()).respond_with(move |req:&wiremock::Request| {
        let mut state=state.lock().unwrap();let path=req.url.path();
        if req.method.as_str()=="PATCH" {
            let mut body:Value=serde_json::from_slice(&req.body).unwrap();
            let generation=state.as_ref().map_or(1,|s|s["metadata"]["generation"].as_i64().unwrap()+1);
            body["metadata"]["uid"]=json!("sandbox-uid");body["metadata"]["resourceVersion"]=json!(generation.to_string());body["metadata"]["generation"]=json!(generation);
            let suspended=body["spec"]["operatingMode"]=="Suspended";
            body["status"]=json!({"conditions":[{"type":"Ready","status":"False","reason":"DependenciesNotReady","message":"fixture","lastTransitionTime":chrono::Utc::now().to_rfc3339(),"observedGeneration":generation},
                {"type":"Suspended","status":if suspended {"True"} else {"False"},"reason":if suspended {"PodTerminated"} else {"NotSuspended"},"message":"fixture","lastTransitionTime":chrono::Utc::now().to_rfc3339(),"observedGeneration":generation}]});
            *state=Some(body.clone());return ResponseTemplate::new(200).set_body_json(body);
        }
        if path.ends_with("/storageclasses/fixture") {return ResponseTemplate::new(200).set_body_json(json!({"kind":"StorageClass","apiVersion":"storage.k8s.io/v1","metadata":{"name":"fixture","uid":"class"},"provisioner":"fixture.csi"}));}
        let Some(sandbox)=state.as_ref() else {return ResponseTemplate::new(404);};
        if path.contains("/sandboxes/") {return ResponseTemplate::new(200).set_body_json(sandbox);}
        let generation=sandbox["metadata"]["labels"]["nyxid.dev/runtime-generation"].as_str().unwrap();
        let scheduled=generation=="2";
        let owner=json!([{"apiVersion":"agents.x-k8s.io/v1beta1","kind":"Sandbox","name":sandbox["metadata"]["name"],"uid":"sandbox-uid","controller":true}]);
        let mut pvc=sandbox["spec"]["volumeClaimTemplates"][0].clone();pvc["kind"]=json!("PersistentVolumeClaim");pvc["apiVersion"]=json!("v1");
        pvc["metadata"]["namespace"]=json!("nyxid-machine");pvc["metadata"]["uid"]=json!("pvc-uid");pvc["metadata"]["resourceVersion"]=json!("1");pvc["metadata"]["ownerReferences"]=owner.clone();
        pvc["status"]=json!({"phase":if scheduled {"Bound"} else {"Pending"}});
        if scheduled {pvc["spec"]["volumeName"]=json!("workspace-pv");}
        let mut pod=json!({"kind":"Pod","apiVersion":"v1","metadata":sandbox["spec"]["podTemplate"]["metadata"],"spec":sandbox["spec"]["podTemplate"]["spec"],"status":{"phase":if scheduled {"Running"} else {"Pending"}}});
        pod["metadata"]["name"]=json!(format!("pod-{generation}"));pod["metadata"]["namespace"]=json!("nyxid-machine");pod["metadata"]["uid"]=json!(format!("pod-uid-{generation}"));pod["metadata"]["resourceVersion"]=json!("1");pod["metadata"]["ownerReferences"]=owner;
        pod["spec"]["nodeName"]=json!(if scheduled {Some("new-node")} else {None});
        pod["spec"]["volumes"].as_array_mut().unwrap().push(json!({"name":"workspace","persistentVolumeClaim":{"claimName":pvc["metadata"]["name"]}}));
        if path.ends_with("/pods") {return ResponseTemplate::new(200).set_body_json(json!({"kind":"PodList","apiVersion":"v1","metadata":{"resourceVersion":"1"},"items":if sandbox["spec"]["operatingMode"]=="Suspended" {vec![]} else {vec![pod]}}));}
        if path.contains("/pods/") {return ResponseTemplate::new(404);}
        if path.ends_with("/persistentvolumeclaims") {return ResponseTemplate::new(200).set_body_json(json!({"kind":"PersistentVolumeClaimList","apiVersion":"v1","metadata":{"resourceVersion":"1"},"items":[pvc]}));}
        if path.contains("/persistentvolumeclaims/") {return ResponseTemplate::new(200).set_body_json(pvc);}
        if path=="/api/v1/nodes/new-node" {return ResponseTemplate::new(200).set_body_json(json!({"kind":"Node","apiVersion":"v1","metadata":{"name":"new-node","uid":"node-uid","resourceVersion":"1"},"status":{"conditions":[{"type":"Ready","status":"True"}]}}));}
        if path.contains("/leases/") {return ResponseTemplate::new(200).set_body_json(json!({"kind":"Lease","apiVersion":"coordination.k8s.io/v1","metadata":{"name":"new-node","namespace":"kube-node-lease","uid":"lease-uid","resourceVersion":"1","ownerReferences":[{"apiVersion":"v1","kind":"Node","name":"new-node","uid":"node-uid"}]},"spec":{"holderIdentity":"new-node","renewTime":chrono::Utc::now().to_rfc3339(),"leaseDurationSeconds":40}}));}
        if path.contains("/persistentvolumes/") {return ResponseTemplate::new(200).set_body_json(json!({"metadata":{"name":"workspace-pv","uid":"pv-uid","resourceVersion":"1"},"spec":{"claimRef":{"uid":"pvc-uid","name":pvc["metadata"]["name"],"namespace":"nyxid-machine"},"persistentVolumeReclaimPolicy":"Delete"},"status":{"phase":"Bound"}}));}
        ResponseTemplate::new(404)
    }).mount(&server).await;
    let manager = crate::services::remote_machine_manager::Manager {
        db: f.db.clone(),
        billing: Some(f.state.billing.clone()),
        api: nyxid_machine_updater::sandbox::SandboxApi::new(server.uri().parse().unwrap(), None)
            .unwrap(),
        storage_class: Some("fixture".into()),
        namespace: "nyxid-machine".into(),
        bootstrap_base_url: "https://nyxid.test".into(),
    };
    let effect =
        f.db.collection::<MachineEffectOutbox>(OUTBOX)
            .find_one(doc! {"operation_id":&current(&f,id).await.active_operation_id})
            .await
            .unwrap()
            .unwrap();
    manager.apply_effect(&effect).await.unwrap();
    let pending = current(&f, id).await;
    assert!(pending.pod_uid.is_some());
    assert!(pending.native_node_name.is_none());
    assert!(!pending.writer_admitted);
    runtime::safety_pause(
        &f.db,
        Some(f.state.billing.clone()),
        &pending,
        "expansion_deadline_exceeded",
    )
    .await
    .unwrap();
    let stop =
        f.db.collection::<MachineEffectOutbox>(OUTBOX)
            .find_one(doc! {"operation_id":&current(&f,id).await.active_operation_id})
            .await
            .unwrap()
            .unwrap();
    manager.apply_effect(&stop).await.unwrap();
    manager.observe(&current(&f, id).await).await.unwrap();
    let paused = current(&f, id).await;
    assert_eq!(paused.resource_state.as_str(), "paused");
    assert_eq!(paused.native_stop_unscheduled_generation, Some(1));
    let run =
        f.db.collection::<Document>(RUN_COLLECTION)
            .find_one(doc! {"_id":&paused.runtime_run_id})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(run.get_str("state").unwrap(), "closed");
    assert_eq!(
        run.get_i64("cumulative_seconds").unwrap(),
        0,
        "unused runtime must settle zero seconds"
    );
    assert!(run.get("ready_ns").is_none_or(|v| v == &bson::Bson::Null));
    let (status, quote) = request(
        &f,
        "POST",
        "/api/v1/remote-machine-quotes",
        &token,
        json!({"free_slot":false,"machine_id":id}),
        "resume-quote",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{quote}");
    let (status, resumed) = request(
        &f,
        "POST",
        &format!("/api/v1/remote-machines/{id}/actions"),
        &token,
        action_body("resume", paused.revision, quote["quote_id"].as_str()),
        "resume",
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{resumed}");
    let effect =
        f.db.collection::<MachineEffectOutbox>(OUTBOX)
            .find_one(doc! {"operation_id":&current(&f,id).await.active_operation_id})
            .await
            .unwrap()
            .unwrap();
    manager.apply_effect(&effect).await.unwrap();
    manager.observe(&current(&f, id).await).await.unwrap();
    let running = current(&f, id).await;
    assert!(running.writer_admitted);
    assert_eq!(running.runtime_generation, 2);
    assert_eq!(running.pvc_uid, paused.pvc_uid);
    assert!(running.native_uncertainty.is_none());
    f.db.drop().await.unwrap();
}
