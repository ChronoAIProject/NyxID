//! Durability, rollback, race, parity, and command-budget tests for catalog and
//! platform-key authority audit intents (ChronoAIProject/NyxID#2473, PR 2a).

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{Request, StatusCode},
};
use bson::{Document, doc};
use chrono::Utc;
use futures::{FutureExt, TryStreamExt};
use mongodb::event::{EventHandler, command::CommandEvent};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use crate::{
    AppState,
    crypto::jwt,
    errors::{AppError, AppResult},
    handlers::{
        keys::{UpdateKeyRequest, update_key},
        platform_models::credentials::{
            CreateCredential, CreateOffering, UpdateCredential, create as create_model_credential,
            create_offering as create_model_offering, update as update_model_credential,
        },
        services::{
            CreateServiceRequest, UpdateServiceRequest, create_service, delete_service,
            regenerate_oidc_secret, update_service,
        },
        user_services_handler::update_user_service,
    },
    models::{
        audit_log::COLLECTION_NAME as AUDIT_LOGS,
        catalog_skill_revision::{
            COLLECTION_NAME as SKILL_HISTORY, OPERATIONS as SKILL_OPERATIONS,
        },
        default_request_header::DefaultRequestHeader,
        downstream_service::{
            COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService, PlatformKeyAudience,
            PlatformKeyConfig, test_helpers::dummy_service,
        },
        oauth_client::COLLECTION_NAME as OAUTH_CLIENTS,
        org_membership::{COLLECTION_NAME as MEMBERSHIPS, OrgRole},
        org_role_scope::COLLECTION_NAME as ORG_ROLE_SCOPES,
        security_effect_intent::{
            COLLECTION_NAME as INTENTS, SecurityEffect, SecurityEffectIntent,
        },
        service_account::COLLECTION_NAME as SERVICE_ACCOUNTS,
        user::{COLLECTION_NAME as USERS, User, UserType},
        user_endpoint::COLLECTION_NAME as USER_ENDPOINTS,
        user_service::COLLECTION_NAME as USER_SERVICES,
        user_service_connection::{
            COLLECTION_NAME as USER_SERVICE_CONNECTIONS, UserServiceConnection,
        },
    },
    services::{
        audit_chain_service, audit_service,
        billing::{
            BillingService,
            lago_client::{
                Entitlement, LagoAck, LagoApi, LagoError, LagoEvent, LagoUsage, OwnerProvisionInput,
            },
        },
        catalog_deactivation_service, catalog_service, catalog_skill_service,
        connection_record_service,
        curation_grant_service::{self as grants, IssueCurationGrant},
        inference_service, node_service, org_role_scope_service, platform_key_service,
        role_service, security_effect_service, security_readiness_service, service_account_service,
        shutdown,
        unified_key_service::{
            OauthClientCredentialsInput, create_platform_key,
            set_platform_connection_active_for_actor, switch_credential_binding_for_actor,
            update_platform_connection_cosmetics_for_actor,
        },
    },
    telemetry::TelemetryContext,
    test_utils::*,
};

tokio::task_local! { static REQUEST: (); }

#[derive(Debug)]
struct ProcessStopped;

struct InjectAfterRead {
    command: &'static str,
    collection: &'static str,
    skip: usize,
    trigger_tx: std::sync::mpsc::SyncSender<()>,
    done_rx: std::sync::mpsc::Receiver<()>,
}

#[derive(Default)]
struct Monitor {
    commands: Vec<(String, String)>,
    commit_write_concerns: Vec<Option<Document>>,
    stop_after_commit: bool,
    saw_source_in_tx: bool,
    source_predicate: Option<fn(&str, &str, &Document) -> bool>,
    pending_source_req: Option<(i32, bool)>,
    inject_after_read: Option<InjectAfterRead>,
    pending_inject_req: Option<i32>,
}

impl Monitor {
    fn reset(&mut self) {
        self.commands.clear();
        self.commit_write_concerns.clear();
        self.stop_after_commit = false;
        self.saw_source_in_tx = false;
        self.source_predicate = None;
        self.pending_source_req = None;
        self.inject_after_read = None;
        self.pending_inject_req = None;
    }

    fn arm_stop(&mut self, predicate: fn(&str, &str, &Document) -> bool) {
        self.reset();
        self.stop_after_commit = true;
        self.source_predicate = Some(predicate);
    }

    fn arm_inject_after_read(
        &mut self,
        command: &'static str,
        collection: &'static str,
        skip: usize,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.reset();
        let (trigger_tx, trigger_rx) = std::sync::mpsc::sync_channel(1);
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
        self.inject_after_read = Some(InjectAfterRead {
            command,
            collection,
            skip,
            trigger_tx,
            done_rx,
        });
        (trigger_rx, done_tx)
    }
}

async fn connect_monitored(label: &str) -> (mongodb::Database, Arc<Mutex<Monitor>>) {
    let monitor = Arc::new(Mutex::new(Monitor::default()));
    let seen = monitor.clone();
    let db = connect_transaction_test_database_with_command_handler(
        label,
        EventHandler::callback(move |event| {
            if REQUEST.try_with(|_| ()).is_err() {
                return;
            }
            let mut m = seen.lock().unwrap();
            match event {
                CommandEvent::Started(started) => {
                    let collection = started
                        .command
                        .get_str(&started.command_name)
                        .unwrap_or("")
                        .to_owned();
                    if started.command_name == "commitTransaction" {
                        m.commit_write_concerns
                            .push(started.command.get_document("writeConcern").ok().cloned());
                    }
                    if m.stop_after_commit
                        && let Some(predicate) = m.source_predicate
                        && predicate(&started.command_name, &collection, &started.command)
                    {
                        m.pending_source_req = Some((
                            started.request_id,
                            started.command.get_bool("autocommit") == Ok(false),
                        ));
                    }
                    if let Some(inject) = m.inject_after_read.as_mut()
                        && started.command_name == inject.command
                        && collection == inject.collection
                    {
                        if inject.skip > 0 {
                            inject.skip -= 1;
                        } else if m.pending_inject_req.is_none() {
                            m.pending_inject_req = Some(started.request_id);
                        }
                    }
                    m.commands.push((started.command_name, collection));
                }
                CommandEvent::Succeeded(succeeded) => {
                    if m.pending_inject_req == Some(succeeded.request_id) {
                        m.pending_inject_req = None;
                        if let Some(inject) = m.inject_after_read.take() {
                            drop(m);
                            inject.trigger_tx.send(()).unwrap();
                            inject.done_rx.recv().unwrap();
                            return;
                        }
                    }
                    if !m.stop_after_commit {
                        return;
                    }
                    let matched = m
                        .pending_source_req
                        .filter(|(id, _)| *id == succeeded.request_id);
                    if matched.is_some_and(|(_, in_tx)| in_tx) {
                        m.saw_source_in_tx = true;
                    }
                    if matched.is_some_and(|(_, in_tx)| !in_tx)
                        || (m.saw_source_in_tx && succeeded.command_name == "commitTransaction")
                    {
                        m.stop_after_commit = false;
                        drop(m);
                        std::panic::resume_unwind(Box::new(ProcessStopped));
                    }
                }
                _ => {}
            }
        }),
    )
    .await;
    (db, monitor)
}

async fn setup_db(label: &str) -> (AppState, Arc<Mutex<Monitor>>, String) {
    init_test_audit_chain_hmac_key();
    let (db, monitor) = connect_monitored(label).await;
    catalog_skill_service::ensure_indexes(&db).await.unwrap();
    catalog_deactivation_service::ensure_indexes(&db)
        .await
        .unwrap();
    security_effect_service::ensure_indexes(&db).await.unwrap();
    role_service::seed_system_roles(&db).await.unwrap();
    security_readiness_service::ready_test_replica(&db).await;
    let admin = seed_user(&db, true).await;
    let state = test_app_state(db);
    (state, monitor, admin)
}

async fn cleanup(db: &mongodb::Database) {
    security_readiness_service::stop_test_replica(db).await;
    db.drop().await.unwrap();
}

async fn seed_user(db: &mongodb::Database, is_admin: bool) -> String {
    let id = Uuid::new_v4().to_string();
    let mut user = test_user(&id, UserType::Person);
    user.is_admin = is_admin;
    if is_admin {
        let roles = role_service::get_platform_role_ids(db).await.unwrap();
        user.role_ids.push(roles.admin);
    }
    db.collection::<User>(USERS).insert_one(user).await.unwrap();
    id
}

async fn rows(db: &mongodb::Database, collection: &str) -> Vec<Document> {
    db.collection::<Document>(collection)
        .find(doc! {})
        .sort(doc! { "_id": 1 })
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap()
}

fn intent_event_types(intents: &[Document]) -> Vec<String> {
    let mut types: Vec<String> = intents
        .iter()
        .map(|row| {
            row.get_document("event")
                .unwrap()
                .get_str("event_type")
                .unwrap()
                .to_owned()
        })
        .collect();
    types.sort();
    types
}

fn assert_all_commits_majority(monitor: &Arc<Mutex<Monitor>>, expected_min_commits: usize) {
    let m = monitor.lock().unwrap();
    assert!(
        m.commit_write_concerns.len() >= expected_min_commits,
        "expected >= {expected_min_commits} commitTransaction(s), got {}: commands={:?}",
        m.commit_write_concerns.len(),
        m.commands
    );
    for (idx, wc) in m.commit_write_concerns.iter().enumerate() {
        let w = wc.as_ref().and_then(|doc| doc.get_str("w").ok());
        assert_eq!(
            w,
            Some("majority"),
            "commitTransaction #{idx} missing w: majority: {wc:?}"
        );
    }
}

fn assert_no_secrets(docs: &[Document], forbidden: &[&str]) {
    for row in docs {
        let encoded = serde_json::to_string(row).unwrap();
        for secret in forbidden {
            assert!(
                !encoded.contains(secret),
                "leaked forbidden secret substring `{secret}` in {encoded}"
            );
        }
    }
}

async fn reject_intents(db: &mongodb::Database) {
    let _ = db.create_collection(INTENTS).await;
    db.run_command(doc! {
        "collMod": INTENTS,
        "validator": { "reject_fixture": { "$exists": true } }
    })
    .await
    .unwrap();
}

async fn allow_intents(db: &mongodb::Database) {
    db.run_command(doc! {
        "collMod": INTENTS,
        "validator": {}
    })
    .await
    .unwrap();
}

async fn sweep_twice_and_verify_chain(state: &AppState) -> Vec<Document> {
    let db = &state.db;
    let intents = rows(db, INTENTS).await;
    assert!(!intents.is_empty(), "expected pending intents before sweep");
    security_effect_service::sweep(db, &state.encryption_keys)
        .await
        .unwrap();
    assert!(
        rows(db, INTENTS).await.is_empty(),
        "intents must drain after sweep"
    );
    // Re-insert the exact captured intents to verify idempotent replay.
    db.collection::<Document>(INTENTS)
        .insert_many(&intents)
        .await
        .unwrap();
    security_effect_service::sweep(db, &state.encryption_keys)
        .await
        .unwrap();
    assert!(rows(db, INTENTS).await.is_empty());
    let report = audit_chain_service::verify_chain(
        db,
        state.audit_chain_hmac_key.as_slice(),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(report.status, audit_chain_service::AuditChainStatus::Ok);
    rows(db, AUDIT_LOGS).await
}

fn router(state: &AppState) -> axum::Router {
    let (public, private) = crate::routes::build_router_with_state(state.clone());
    public.merge(private).with_state(state.clone())
}

async fn http_request(
    state: &AppState,
    method: &str,
    path: &str,
    bearer: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {bearer}"))
        .header("content-type", "application/json")
        .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
        .unwrap();
    let response = crate::services::oauth_token_authority_service::with_fixture_read_budget(
        router(state).oneshot(req),
    )
    .await
    .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) })),
    )
}

fn human_token(state: &AppState, user_id: &str) -> String {
    jwt::generate_access_token(
        &state.jwt_keys,
        &state.config,
        &Uuid::parse_str(user_id).unwrap(),
        "openid profile",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap()
}

struct FailingPriceSyncLago;

#[async_trait]
impl LagoApi for FailingPriceSyncLago {
    async fn ensure_customer(&self, owner: &OwnerProvisionInput) -> AppResult<String> {
        Ok(owner.external_customer_id.clone())
    }
    async fn ensure_subscription(&self, customer_id: &str, plan_code: &str) -> AppResult<String> {
        Ok(format!("{customer_id}:{plan_code}"))
    }
    async fn record_event(&self, event: &LagoEvent) -> Result<LagoAck, LagoError> {
        Ok(LagoAck {
            transaction_id: event.transaction_id.clone(),
        })
    }
    async fn record_events_batch(&self, events: &[LagoEvent]) -> Result<Vec<LagoAck>, LagoError> {
        Ok(events
            .iter()
            .map(|e| LagoAck {
                transaction_id: e.transaction_id.clone(),
            })
            .collect())
    }
    async fn current_usage(
        &self,
        customer_id: &str,
        subscription_id: &str,
    ) -> AppResult<LagoUsage> {
        Ok(LagoUsage {
            customer_id: customer_id.to_owned(),
            subscription_id: subscription_id.to_owned(),
            raw: json!({}),
        })
    }
    async fn wallet_balance(&self, _customer_id: &str) -> AppResult<i64> {
        Ok(0)
    }
    async fn entitlements(&self, _subscription_id: &str) -> AppResult<Vec<Entitlement>> {
        Ok(Vec::new())
    }
    // `sync_standard_charge` intentionally uses the trait default, which returns
    // `AppError::BillingProviderUnavailable`, simulating a post-commit Lago outage.
}

fn state_with_failing_price_sync(state: &AppState) -> AppState {
    let mut config = state.config.clone();
    config.billing_enabled = true;
    let mut updated = test_app_state_with_config(state.db.clone(), config.clone());
    updated.billing = Arc::new(BillingService::new_with_lago(
        state.db.clone(),
        Arc::new(config),
        Arc::new(FailingPriceSyncLago),
    ));
    updated
}

async fn spawn_empty_docs_server() -> (String, tokio::task::JoinHandle<()>) {
    let app = axum::Router::new().fallback(|| async { StatusCode::NOT_FOUND });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (url, handle)
}

fn full_create_request(slug: &str, base_url: &str, request_id: &str) -> CreateServiceRequest {
    let mut body: CreateServiceRequest = serde_json::from_value(json!({
        "name": format!("Service {slug}"),
        "slug": slug,
        "base_url": base_url,
        "service_type": "http",
        "service_category": "internal",
        "visibility": "public",
        "auth_method": "bearer",
        "auth_key_name": "Authorization",
        "credential": "create-secret-material-999",
        "platform_key": {
            "enabled": true,
            "audience": "public",
            "allowed_owner_ids": []
        },
        "recommended_skills": ["publisher/skill-one"],
        "skills_request_id": request_id,
        "billing": {
            "byok_pricing": {
                "metric": "requests",
                "credits_per_unit": "0.5"
            },
            "platform_pricing": {
                "metric": "requests",
                "credits_per_unit": "1"
            }
        }
    }))
    .unwrap();
    body.inference = inference_service::default_inference("chrono-llm");
    body
}

async fn insert_active_legacy_connection(
    state: &AppState,
    service_id: &str,
    user_id: &str,
    secret: &[u8],
) -> String {
    let now = Utc::now();
    let mut conn = UserServiceConnection {
        id: Uuid::new_v4().to_string(),
        user_id: user_id.to_owned(),
        service_id: service_id.to_owned(),
        credential_encrypted: None,
        secret_context_versions: Default::default(),
        credential_type: Some("bearer".to_owned()),
        credential_label: Some("Legacy key".to_owned()),
        metadata: None,
        is_active: true,
        state_version: 1,
        created_at: now,
        updated_at: now,
    };
    connection_record_service::encrypt(&state.encryption_keys, &mut conn, secret)
        .await
        .unwrap();
    state
        .db
        .collection::<UserServiceConnection>(USER_SERVICE_CONNECTIONS)
        .insert_one(&conn)
        .await
        .unwrap();
    conn.id
}

async fn seed_platform_catalog_service(
    state: &AppState,
    admin_id: &str,
    slug: &str,
) -> DownstreamService {
    let mut service = dummy_service();
    service.id = Uuid::new_v4().to_string();
    service.slug = slug.to_owned();
    service.name = format!("Catalog {slug}");
    service.created_by = admin_id.to_owned();
    service.is_active = true;
    service.service_type = "http".to_owned();
    service.service_category = "connection".to_owned();
    service.visibility = "public".to_owned();
    service.auth_method = "bearer".to_owned();
    service.auth_key_name = "Authorization".to_owned();
    service.requires_user_credential = true;
    service.platform_key = Some(PlatformKeyConfig {
        purpose: Default::default(),
        enabled: true,
        audience: PlatformKeyAudience::Public,
        allowed_owner_ids: vec![],
    });
    service.credential_encrypted = crate::services::catalog_credential_record_service::encrypt(
        &state.encryption_keys,
        &service.id,
        crate::services::catalog_credential_record_service::owner(&service).unwrap(),
        b"platform-master-secret-xyz",
    )
    .await
    .unwrap();
    service.secret_context_versions =
        crate::services::catalog_credential_record_service::initial_versions(
            &state.encryption_keys,
            true,
        );
    state
        .db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .insert_one(&service)
        .await
        .unwrap();
    service
}

// ============================================================================
// 1. Catalog Service Create (POST /api/v1/services, §3.10, §3.11)
// ============================================================================

#[tokio::test]
async fn create_service_commits_durable_intents_survives_death_and_replays_cleanly() {
    let (state, monitor, admin) = setup_db("audit_create_durable").await;
    let (base_url, server) = spawn_empty_docs_server().await;
    let req_id = Uuid::new_v4().to_string();

    // 1a. Death right at commitTransaction ACK leaves all 6 intents durable.
    monitor
        .lock()
        .unwrap()
        .arm_stop(|cmd, coll, _| cmd == "insert" && coll == DOWNSTREAM_SERVICES);
    let died = std::panic::AssertUnwindSafe(REQUEST.scope(
        (),
        Box::pin(create_service(
            State(state.clone()),
            test_auth_user(&admin),
            TelemetryContext::default(),
            Json(full_create_request("durable-create-1", &base_url, &req_id)),
        )),
    ))
    .catch_unwind()
    .await;
    assert!(
        died.err()
            .and_then(|p| p.downcast::<ProcessStopped>().ok())
            .is_some(),
        "expected death at commitTransaction ACK"
    );
    assert_all_commits_majority(&monitor, 1);

    assert_eq!(rows(&state.db, DOWNSTREAM_SERVICES).await.len(), 1);
    assert!(rows(&state.db, AUDIT_LOGS).await.is_empty());
    let pending = rows(&state.db, INTENTS).await;
    assert_eq!(
        intent_event_types(&pending),
        vec![
            "service_created",
            "service_credential_updated",
            "service_inference_changed",
            "service_lane_prices_changed",
            "service_platform_key_changed",
            "service_platform_price_set",
        ]
    );
    assert_no_secrets(
        &pending,
        &["create-secret-material-999", "credential_encrypted"],
    );

    let audits = sweep_twice_and_verify_chain(&state).await;
    assert_eq!(audits.len(), 6);

    // 1b. Replay with the same skills_request_id emits ZERO additional intents (§3.10).
    let Json(replayed) = Box::pin(create_service(
        State(state.clone()),
        test_auth_user(&admin),
        TelemetryContext::default(),
        Json(full_create_request("durable-create-1", &base_url, &req_id)),
    ))
    .await
    .unwrap();
    assert_eq!(replayed.slug, "durable-create-1");
    assert!(
        rows(&state.db, INTENTS).await.is_empty(),
        "skills_request_id replay must emit 0 intents"
    );

    // 1c. Rejected intent rolls back downstream_services, skill history & operations.
    let before_services = rows(&state.db, DOWNSTREAM_SERVICES).await;
    let before_history = rows(&state.db, SKILL_HISTORY).await;
    let before_ops = rows(&state.db, SKILL_OPERATIONS).await;
    reject_intents(&state.db).await;
    let err = Box::pin(create_service(
        State(state.clone()),
        test_auth_user(&admin),
        TelemetryContext::default(),
        Json(full_create_request(
            "durable-create-rollback",
            &base_url,
            &Uuid::new_v4().to_string(),
        )),
    ))
    .await
    .unwrap_err();
    assert!(matches!(err, AppError::DatabaseError(_)), "got {err:?}");
    assert_eq!(rows(&state.db, DOWNSTREAM_SERVICES).await, before_services);
    assert_eq!(rows(&state.db, SKILL_HISTORY).await, before_history);
    assert_eq!(rows(&state.db, SKILL_OPERATIONS).await, before_ops);
    assert!(rows(&state.db, INTENTS).await.is_empty());

    server.abort();
    cleanup(&state.db).await;
}

#[tokio::test]
async fn create_service_edge_cases_match_3_10_and_3_11_contracts() {
    let (state, _monitor, admin) = setup_db("audit_create_edges").await;
    let (base_url, server) = spawn_empty_docs_server().await;

    // Inert default (platform_key omitted), whitespace-only credential, and lane-only billing:
    // must record ONLY `service_created` + `service_lane_prices_changed` (no platform_key,
    // no credential_updated, no null-metric platform_price_set).
    let req: CreateServiceRequest = serde_json::from_value(json!({
        "name": "Lane Only",
        "slug": "lane-only-svc",
        "base_url": base_url,
        "service_type": "http",
        "service_category": "internal",
        "visibility": "public",
        "auth_method": "bearer",
        "auth_key_name": "Authorization",
        "credential": "   \t  ",
        "billing": {
            "byok_pricing": {
                "metric": "requests",
                "credits_per_unit": "0.25"
            }
        }
    }))
    .unwrap();
    let _ = Box::pin(create_service(
        State(state.clone()),
        test_auth_user(&admin),
        TelemetryContext::default(),
        Json(req),
    ))
    .await
    .unwrap();
    let intents = rows(&state.db, INTENTS).await;
    assert_eq!(
        intent_event_types(&intents),
        vec!["service_created", "service_lane_prices_changed"]
    );
    sweep_twice_and_verify_chain(&state).await;

    // §3.11: Post-commit `sync_service_price` failure (hard error after the
    // create transaction commits) still retains the service and durable intents.
    let failing_state = state_with_failing_price_sync(&state);
    let _ = state.db.create_collection("coordination_leases").await;
    state
        .db
        .run_command(doc! {
            "collMod": "coordination_leases",
            "validator": { "reject_fixture": { "$exists": true } }
        })
        .await
        .unwrap();
    let priced_req: CreateServiceRequest = serde_json::from_value(json!({
        "name": "Priced Failing Sync",
        "slug": "priced-failing-sync",
        "base_url": base_url,
        "service_type": "http",
        "service_category": "internal",
        "visibility": "public",
        "auth_method": "none",
        "billing": {
            "platform_pricing": {
                "metric": "requests",
                "credits_per_unit": "1"
            }
        }
    }))
    .unwrap();
    let err = Box::pin(create_service(
        State(failing_state.clone()),
        test_auth_user(&admin),
        TelemetryContext::default(),
        Json(priced_req),
    ))
    .await
    .unwrap_err();
    state
        .db
        .run_command(doc! { "collMod": "coordination_leases", "validator": {} })
        .await
        .unwrap();
    assert!(
        matches!(err, AppError::DatabaseError(_)),
        "expected post-commit sync_service_price error, got {err:?}"
    );
    // Service row AND its audit intents are already committed despite post-commit sync failure.
    assert!(
        state
            .db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "slug": "priced-failing-sync" })
            .await
            .unwrap()
            .is_some()
    );
    let intents = rows(&state.db, INTENTS).await;
    assert_eq!(
        intent_event_types(&intents),
        vec!["service_created", "service_platform_price_set"]
    );
    sweep_twice_and_verify_chain(&state).await;

    server.abort();
    cleanup(&state.db).await;
}

#[tokio::test]
async fn platform_models_credentials_create_offering_and_update_commit_durable_intents() {
    let (state, monitor, admin) = setup_db("audit_platform_models_creds").await;
    state
        .db
        .collection::<Document>(crate::models::feature_flag_override::COLLECTION_NAME)
        .insert_one(doc! {
            "_id": Uuid::new_v4().to_string(),
            "org_user_id": bson::Bson::Null,
            "flag_key": crate::services::platform_model_service::FLAG,
            "target_kind": "global",
            "target_key": bson::Bson::Null,
            "enabled": true,
            "created_at": bson::DateTime::now(),
            "updated_at": bson::DateTime::now(),
            "updated_by": &admin,
        })
        .await
        .unwrap();

    // Create credential
    monitor.lock().unwrap().reset();
    let Json(cred) = Box::pin(REQUEST.scope(
        (),
        create_model_credential(
            State(state.clone()),
            test_auth_user(&admin),
            TelemetryContext::default(),
            Json(CreateCredential {
                name: "Model OpenAI".into(),
                kind: crate::services::platform_model_credentials::Kind::Openai,
                credential: zeroize::Zeroizing::new("sk-model-secret-value-12345".into()),
            }),
        ),
    ))
    .await
    .unwrap();
    assert_all_commits_majority(&monitor, 1);
    let pending = rows(&state.db, INTENTS).await;
    assert_eq!(
        intent_event_types(&pending),
        vec![
            "service_created",
            "service_credential_updated",
            "service_platform_key_changed",
        ]
    );
    assert_no_secrets(&pending, &["sk-model-secret-value-12345"]);
    sweep_twice_and_verify_chain(&state).await;

    // Create offering (no credential -> no service_credential_updated)
    monitor.lock().unwrap().reset();
    let _offering = Box::pin(REQUEST.scope(
        (),
        create_model_offering(
            State(state.clone()),
            test_auth_user(&admin),
            TelemetryContext::default(),
            Json(CreateOffering {
                name: "Model Offering".into(),
            }),
        ),
    ))
    .await
    .unwrap();
    assert_all_commits_majority(&monitor, 1);
    assert_eq!(
        intent_event_types(&rows(&state.db, INTENTS).await),
        vec!["service_created", "service_platform_key_changed"]
    );
    sweep_twice_and_verify_chain(&state).await;

    // Update credential (rotate secret + disable)
    let cred_id = serde_json::to_value(&cred).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let stored = state
        .db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "_id": &cred_id })
        .await
        .unwrap()
        .unwrap();
    monitor.lock().unwrap().reset();
    let _updated = Box::pin(REQUEST.scope(
        (),
        update_model_credential(
            State(state.clone()),
            test_auth_user(&admin),
            TelemetryContext::default(),
            Path(cred_id),
            Json(UpdateCredential {
                expected_updated_at: stored.updated_at,
                credential: Some(zeroize::Zeroizing::new(
                    "sk-rotated-model-secret-67890".into(),
                )),
                enabled: Some(false),
            }),
        ),
    ))
    .await
    .unwrap();
    assert_all_commits_majority(&monitor, 1);
    let pending = rows(&state.db, INTENTS).await;
    assert_eq!(
        intent_event_types(&pending),
        vec![
            "service_credential_updated",
            "service_platform_key_changed",
            "service_updated",
        ]
    );
    assert_no_secrets(&pending, &["sk-rotated-model-secret-67890"]);
    sweep_twice_and_verify_chain(&state).await;

    // Rejected-intent rollback leaves downstream_services unchanged
    let before = rows(&state.db, DOWNSTREAM_SERVICES).await;
    reject_intents(&state.db).await;
    let Err(err) = Box::pin(create_model_offering(
        State(state.clone()),
        test_auth_user(&admin),
        TelemetryContext::default(),
        Json(CreateOffering {
            name: "Should Rollback".into(),
        }),
    ))
    .await
    else {
        panic!("expected DatabaseError when intent collection rejects writes");
    };
    assert!(matches!(err, AppError::DatabaseError(_)));
    assert_eq!(rows(&state.db, DOWNSTREAM_SERVICES).await, before);

    cleanup(&state.db).await;
}

// ============================================================================
// 2. Catalog Service Update (non-skill, skill, admin_billing, §3.10, §3.11)
// ============================================================================

#[tokio::test]
async fn update_service_non_skill_and_skill_paths_commit_durable_intents_and_rollback() {
    let (state, monitor, admin) = setup_db("audit_update_durable").await;
    let (base_url, server) = spawn_empty_docs_server().await;

    let created_req: CreateServiceRequest = serde_json::from_value(json!({
        "name": "Update Target",
        "slug": "update-target-svc",
        "base_url": base_url,
        "service_type": "http",
        "service_category": "internal",
        "visibility": "public",
        "auth_method": "bearer",
        "auth_key_name": "Authorization",
        "credential": "initial-secret-aaa"
    }))
    .unwrap();
    let Json(created) = Box::pin(create_service(
        State(state.clone()),
        test_auth_user(&admin),
        TelemetryContext::default(),
        Json(created_req),
    ))
    .await
    .unwrap();
    sweep_twice_and_verify_chain(&state).await;

    // 2a. Non-skill update exercising all 7 non-skill update event types + death at ACK.
    let mut non_skill_patch: UpdateServiceRequest = serde_json::from_value(json!({
        "name": "Updated Target Name",
        "credential": "rotated-secret-bbb",
        "platform_key": {
            "enabled": true,
            "audience": "public",
            "allowed_owner_ids": []
        },
        "billing": {
            "byok_pricing": { "metric": "requests", "credits_per_unit": "0.5" },
            "platform_pricing": { "metric": "requests", "credits_per_unit": "2" }
        },
        "default_request_headers": [
            { "name": "X-Tenant-Id", "value": "super-sensitive-header-val", "sensitive": true }
        ]
    }))
    .unwrap();
    non_skill_patch.inference = Some(inference_service::default_inference("chrono-llm"));

    monitor
        .lock()
        .unwrap()
        .arm_stop(|cmd, coll, _| cmd == "findAndModify" && coll == DOWNSTREAM_SERVICES);
    let died = std::panic::AssertUnwindSafe(REQUEST.scope(
        (),
        Box::pin(update_service(
            State(state.clone()),
            test_auth_user(&admin),
            TelemetryContext::default(),
            Path(created.id.clone()),
            Json(non_skill_patch),
        )),
    ))
    .catch_unwind()
    .await;
    assert!(
        died.err()
            .and_then(|p| p.downcast::<ProcessStopped>().ok())
            .is_some(),
        "expected death at commitTransaction ACK for non-skill update"
    );
    assert_all_commits_majority(&monitor, 1);
    let pending = rows(&state.db, INTENTS).await;
    assert_eq!(
        intent_event_types(&pending),
        vec![
            "service_credential_updated",
            "service_default_headers_updated",
            "service_inference_changed",
            "service_lane_prices_changed",
            "service_platform_key_changed",
            "service_platform_price_set",
            "service_updated",
        ]
    );
    assert_no_secrets(
        &pending,
        &["rotated-secret-bbb", "super-sensitive-header-val"],
    );
    sweep_twice_and_verify_chain(&state).await;

    // 2b. Clear credential, clear inference (`configured: false`), clear platform price (`_cleared`).
    // Also verify whitespace-only credential alone records NO `service_credential_updated`.
    let whitespace_patch: UpdateServiceRequest = serde_json::from_value(json!({
        "name": "Whitespace Cred Name",
        "credential": "   "
    }))
    .unwrap();
    let _ = Box::pin(update_service(
        State(state.clone()),
        test_auth_user(&admin),
        TelemetryContext::default(),
        Path(created.id.clone()),
        Json(whitespace_patch),
    ))
    .await
    .unwrap();
    assert_eq!(
        intent_event_types(&rows(&state.db, INTENTS).await),
        vec!["service_updated"]
    );
    sweep_twice_and_verify_chain(&state).await;

    let clear_patch: UpdateServiceRequest = serde_json::from_value(json!({
        "clear_credential": true,
        "inference": null,
        "billing": {
            "platform_pricing": null
        }
    }))
    .unwrap();
    let _ = Box::pin(update_service(
        State(state.clone()),
        test_auth_user(&admin),
        TelemetryContext::default(),
        Path(created.id.clone()),
        Json(clear_patch),
    ))
    .await
    .unwrap();
    let clear_intents = rows(&state.db, INTENTS).await;
    assert_eq!(
        intent_event_types(&clear_intents),
        vec![
            "service_credential_updated",
            "service_inference_changed",
            "service_platform_price_cleared",
            "service_updated",
        ]
    );
    let inf_intent = clear_intents
        .iter()
        .find(|row| {
            row.get_document("event").unwrap().get_str("event_type")
                == Ok("service_inference_changed")
        })
        .unwrap();
    assert_eq!(
        inf_intent
            .get_document("event")
            .unwrap()
            .get_document("event_data")
            .unwrap()
            .get_bool("configured"),
        Ok(false)
    );
    sweep_twice_and_verify_chain(&state).await;

    // 2c. Skill update path (`commit_with_intents`): majority tx, death at ACK, replay & no-op 0 intents.
    let skill_req_id = Uuid::new_v4().to_string();
    let skill_patch = || -> UpdateServiceRequest {
        serde_json::from_value(json!({
            "name": "Skill Updated Name",
            "recommended_skills": ["publisher/skill-alpha"],
            "skills_revision": 0,
            "skills_request_id": skill_req_id
        }))
        .unwrap()
    };
    monitor
        .lock()
        .unwrap()
        .arm_stop(|cmd, coll, _| cmd == "findAndModify" && coll == DOWNSTREAM_SERVICES);
    let died = std::panic::AssertUnwindSafe(REQUEST.scope(
        (),
        Box::pin(update_service(
            State(state.clone()),
            test_auth_user(&admin),
            TelemetryContext::default(),
            Path(created.id.clone()),
            Json(skill_patch()),
        )),
    ))
    .catch_unwind()
    .await;
    assert!(
        died.err()
            .and_then(|p| p.downcast::<ProcessStopped>().ok())
            .is_some(),
        "expected death at commitTransaction ACK for skill update"
    );
    assert_all_commits_majority(&monitor, 1);
    assert_eq!(
        intent_event_types(&rows(&state.db, INTENTS).await),
        vec!["catalog_skills_updated", "service_updated"]
    );
    sweep_twice_and_verify_chain(&state).await;

    // Replay with the same skills_request_id emits 0 intents.
    let _ = Box::pin(update_service(
        State(state.clone()),
        test_auth_user(&admin),
        TelemetryContext::default(),
        Path(created.id.clone()),
        Json(skill_patch()),
    ))
    .await
    .unwrap();
    assert!(rows(&state.db, INTENTS).await.is_empty());

    // No-op skill update emits 0 intents.
    let noop_skill: UpdateServiceRequest = serde_json::from_value(json!({
        "recommended_skills": ["publisher/skill-alpha"],
        "skills_revision": 1,
        "skills_request_id": Uuid::new_v4().to_string()
    }))
    .unwrap();
    let _ = Box::pin(update_service(
        State(state.clone()),
        test_auth_user(&admin),
        TelemetryContext::default(),
        Path(created.id.clone()),
        Json(noop_skill),
    ))
    .await
    .unwrap();
    assert!(rows(&state.db, INTENTS).await.is_empty());

    // 2d. Rejected-intent rollback on BOTH non-skill and skill paths.
    let before_services = rows(&state.db, DOWNSTREAM_SERVICES).await;
    let before_history = rows(&state.db, SKILL_HISTORY).await;
    let before_ops = rows(&state.db, SKILL_OPERATIONS).await;
    reject_intents(&state.db).await;

    let err = Box::pin(update_service(
        State(state.clone()),
        test_auth_user(&admin),
        TelemetryContext::default(),
        Path(created.id.clone()),
        Json(serde_json::from_value(json!({ "name": "Should Rollback Non-Skill" })).unwrap()),
    ))
    .await
    .unwrap_err();
    assert!(matches!(err, AppError::DatabaseError(_)));
    assert_eq!(rows(&state.db, DOWNSTREAM_SERVICES).await, before_services);

    let err = Box::pin(update_service(
        State(state.clone()),
        test_auth_user(&admin),
        TelemetryContext::default(),
        Path(created.id.clone()),
        Json(
            serde_json::from_value(json!({
                "name": "Should Rollback Skill",
                "recommended_skills": ["publisher/skill-beta"],
                "skills_revision": 1,
                "skills_request_id": Uuid::new_v4().to_string()
            }))
            .unwrap(),
        ),
    ))
    .await
    .unwrap_err();
    assert!(matches!(err, AppError::DatabaseError(_)));
    assert_eq!(rows(&state.db, DOWNSTREAM_SERVICES).await, before_services);
    assert_eq!(rows(&state.db, SKILL_HISTORY).await, before_history);
    assert_eq!(rows(&state.db, SKILL_OPERATIONS).await, before_ops);
    allow_intents(&state.db).await;

    // 2e. §3.11: Post-commit `sync_service_price` failure on update retains durable intents.
    let failing_state = state_with_failing_price_sync(&state);
    let _ = state.db.create_collection("coordination_leases").await;
    state
        .db
        .run_command(doc! {
            "collMod": "coordination_leases",
            "validator": { "reject_fixture": { "$exists": true } }
        })
        .await
        .unwrap();
    let err = Box::pin(update_service(
        State(failing_state.clone()),
        test_auth_user(&admin),
        TelemetryContext::default(),
        Path(created.id.clone()),
        Json(
            serde_json::from_value(json!({
                "billing": {
                    "platform_pricing": { "metric": "requests", "credits_per_unit": "3" }
                }
            }))
            .unwrap(),
        ),
    ))
    .await
    .unwrap_err();
    state
        .db
        .run_command(doc! { "collMod": "coordination_leases", "validator": {} })
        .await
        .unwrap();
    assert!(
        matches!(err, AppError::DatabaseError(_)),
        "expected post-commit sync_service_price error, got {err:?}"
    );
    assert_eq!(
        intent_event_types(&rows(&state.db, INTENTS).await),
        vec!["service_platform_price_set", "service_updated"]
    );
    sweep_twice_and_verify_chain(&state).await;

    // 2f. Central admin_billing PUT shares the durable transaction + majority write concern.
    let bearer = human_token(&state, &admin);
    monitor.lock().unwrap().reset();
    let (status, body) = REQUEST
        .scope(
            (),
            http_request(
                &state,
                "PUT",
                &format!("/api/v1/admin/billing/services/{}", created.id),
                &bearer,
                Some(json!({
                    "billing": {
                        "byok_pricing": { "metric": "requests", "credits_per_unit": "0.75" }
                    }
                })),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_all_commits_majority(&monitor, 1);
    assert_eq!(
        intent_event_types(&rows(&state.db, INTENTS).await),
        vec!["service_lane_prices_changed", "service_updated"]
    );
    sweep_twice_and_verify_chain(&state).await;

    server.abort();
    cleanup(&state.db).await;
}

// ============================================================================
// 3. Catalog Curation & CatalogEditor (catalog_curation.rs, key_updates.rs)
// ============================================================================

#[tokio::test]
async fn catalog_curation_and_editor_skill_updates_commit_durable_intents_and_rollback() {
    let (state, monitor, admin) = setup_db("audit_curation_editor").await;
    let mut service = dummy_service();
    service.id = Uuid::new_v4().to_string();
    service.slug = format!("curate-{}", service.id);
    service.created_by = admin.clone();
    service.recommended_skills = None;
    state
        .db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .insert_one(&service)
        .await
        .unwrap();

    // Create a curation service account with an active grant.
    let (sa, secret) = service_account_service::create_service_account(
        &state.db,
        "Curator",
        None,
        "catalog:skills:read catalog:skills:write",
        &[],
        None,
        &admin,
    )
    .await
    .unwrap();
    grants::issue(
        &state.db,
        &sa.id,
        &admin,
        IssueCurationGrant {
            service_ids: vec![service.id.clone()],
            ornn_proxy_service_id: None,
            expires_at: Some(Utc::now() + chrono::Duration::hours(2)),
            max_writes: 10,
            window_seconds: 3600,
        },
        None,
    )
    .await
    .unwrap();
    // Drain setup intents so we inspect only curation writes.
    security_effect_service::sweep(&state.db, &state.encryption_keys)
        .await
        .unwrap();
    state
        .db
        .collection::<Document>(AUDIT_LOGS)
        .delete_many(doc! {})
        .await
        .unwrap();

    let sa_token = service_account_service::authenticate_client_credentials(
        &state.db,
        &state.config,
        &state.jwt_keys,
        &sa.client_id,
        &secret,
        None,
    )
    .await
    .unwrap()
    .access_token;

    // 3a. Curation update_skills with death at commit ACK.
    let update_req_id = Uuid::new_v4().to_string();
    let update_path = format!("/api/v1/catalog-curation/services/{}/skills", service.id);
    let update_body = json!({
        "base_revision": 0,
        "request_id": update_req_id,
        "recommended_skills": ["publisher/curated-v1"]
    });
    monitor
        .lock()
        .unwrap()
        .arm_stop(|cmd, coll, _| cmd == "findAndModify" && coll == DOWNSTREAM_SERVICES);
    let died = std::panic::AssertUnwindSafe(REQUEST.scope(
        (),
        http_request(
            &state,
            "PUT",
            &update_path,
            &sa_token,
            Some(update_body.clone()),
        ),
    ))
    .catch_unwind()
    .await;
    assert!(
        died.err()
            .and_then(|p| p.downcast::<ProcessStopped>().ok())
            .is_some()
    );
    assert_all_commits_majority(&monitor, 1);
    assert_eq!(
        intent_event_types(&rows(&state.db, INTENTS).await),
        vec!["catalog_skills_updated"]
    );
    sweep_twice_and_verify_chain(&state).await;

    // Replay emits 0 intents.
    let (status, _) = http_request(&state, "PUT", &update_path, &sa_token, Some(update_body)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(rows(&state.db, INTENTS).await.is_empty());

    // 3b. Curation restore -> durable `catalog_skills_updated` in majority tx.
    let restore_path = format!(
        "/api/v1/catalog-curation/services/{}/skills/restore",
        service.id
    );
    monitor.lock().unwrap().reset();
    let (status, body) = REQUEST
        .scope(
            (),
            http_request(
                &state,
                "POST",
                &restore_path,
                &sa_token,
                Some(json!({
                    "revision": 0,
                    "base_revision": 1,
                    "request_id": Uuid::new_v4().to_string()
                })),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_all_commits_majority(&monitor, 1);
    assert_eq!(
        intent_event_types(&rows(&state.db, INTENTS).await),
        vec!["catalog_skills_updated"]
    );
    sweep_twice_and_verify_chain(&state).await;

    // 3c. Rejected intent rolls back service, history, operations, AND curation write budget.
    let before_services = rows(&state.db, DOWNSTREAM_SERVICES).await;
    let before_history = rows(&state.db, SKILL_HISTORY).await;
    let before_ops = rows(&state.db, SKILL_OPERATIONS).await;
    let before_sa = rows(&state.db, SERVICE_ACCOUNTS).await;
    reject_intents(&state.db).await;
    let (status, _) = http_request(
        &state,
        "PUT",
        &update_path,
        &sa_token,
        Some(json!({
            "base_revision": 2,
            "request_id": Uuid::new_v4().to_string(),
            "recommended_skills": ["publisher/should-rollback"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(rows(&state.db, DOWNSTREAM_SERVICES).await, before_services);
    assert_eq!(rows(&state.db, SKILL_HISTORY).await, before_history);
    assert_eq!(rows(&state.db, SKILL_OPERATIONS).await, before_ops);
    assert_eq!(rows(&state.db, SERVICE_ACCOUNTS).await, before_sa);
    allow_intents(&state.db).await;

    // 3d. CatalogEditor via `PUT /api/v1/keys/{id}` (`handlers/key_updates.rs`).
    let (editor_sa, editor_secret) = service_account_service::create_service_account(
        &state.db,
        "CatalogEditor",
        None,
        "catalog:skills:read catalog:skills:write",
        &[],
        None,
        &admin,
    )
    .await
    .unwrap();
    let admin_jwt = human_token(&state, &admin);
    let (status, body) = http_request(
        &state,
        "PUT",
        &format!("/api/v1/admin/service-accounts/{}", editor_sa.id),
        &admin_jwt,
        Some(json!({ "allowed_scopes": "catalog:skills:read catalog:skills:write" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    security_effect_service::sweep(&state.db, &state.encryption_keys)
        .await
        .unwrap();

    let editor_token = service_account_service::authenticate_client_credentials(
        &state.db,
        &state.config,
        &state.jwt_keys,
        &editor_sa.client_id,
        &editor_secret,
        None,
    )
    .await
    .unwrap()
    .access_token;

    let key_path = format!("/api/v1/keys/{}", service.id);
    let refs_body = json!({
        "recommended_skill_refs": [{
            "source": "ornn",
            "skill_id": "immutable-editor-skill",
            "name": "ops/setup",
            "version": "1.0",
            "sha256": "a".repeat(64),
            "dependencies": []
        }]
    });
    monitor.lock().unwrap().reset();
    let (status, body) = REQUEST
        .scope(
            (),
            http_request(
                &state,
                "PUT",
                &key_path,
                &editor_token,
                Some(refs_body.clone()),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_all_commits_majority(&monitor, 1);
    assert_eq!(
        intent_event_types(&rows(&state.db, INTENTS).await),
        vec!["catalog_skills_updated"]
    );
    sweep_twice_and_verify_chain(&state).await;

    // No-op repeat with identical refs emits 0 intents.
    let (status, _) = http_request(&state, "PUT", &key_path, &editor_token, Some(refs_body)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(rows(&state.db, INTENTS).await.is_empty());

    cleanup(&state.db).await;
}

// ============================================================================
// 4. Catalog Service Delete (§3.12, §5.2, §5.3, §5.5, sweeper & 409)
// ============================================================================

#[tokio::test]
async fn delete_service_commits_atomic_oidc_deactivation_marker_and_intent_and_rolls_back() {
    let (state, monitor, admin) = setup_db("audit_delete_oidc").await;
    let (base_url, server) = spawn_empty_docs_server().await;

    // Create an OIDC catalog service so it owns an active `oauth_clients` row.
    let create_req: CreateServiceRequest = serde_json::from_value(json!({
        "name": "OIDC Delete Target",
        "slug": "oidc-delete-target",
        "base_url": base_url,
        "service_type": "http",
        "service_category": "internal",
        "visibility": "public",
        "auth_method": "oidc"
    }))
    .unwrap();
    let Json(created) = Box::pin(create_service(
        State(state.clone()),
        test_auth_user(&admin),
        TelemetryContext::default(),
        Json(create_req),
    ))
    .await
    .unwrap();
    sweep_twice_and_verify_chain(&state).await;

    let svc = state
        .db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "_id": &created.id })
        .await
        .unwrap()
        .unwrap();
    let oauth_client_id = svc.oauth_client_id.clone().expect("OIDC client created");
    let before_oauth = state
        .db
        .collection::<Document>(OAUTH_CLIENTS)
        .find_one(doc! { "_id": &oauth_client_id })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(before_oauth.get_bool("is_active"), Ok(true));
    let before_rev = before_oauth
        .get_i64("machine_external_security_revision")
        .unwrap_or(0);

    // 4a. Rejected intent rolls back BOTH downstream_services AND oauth_clients!
    let before_services = rows(&state.db, DOWNSTREAM_SERVICES).await;
    let before_clients = rows(&state.db, OAUTH_CLIENTS).await;
    reject_intents(&state.db).await;
    let err = Box::pin(delete_service(
        State(state.clone()),
        test_auth_user(&admin),
        Path(created.id.clone()),
    ))
    .await
    .unwrap_err();
    assert!(matches!(err, AppError::DatabaseError(_)));
    assert_eq!(rows(&state.db, DOWNSTREAM_SERVICES).await, before_services);
    assert_eq!(rows(&state.db, OAUTH_CLIENTS).await, before_clients);
    allow_intents(&state.db).await;

    // 4b. Live DELETE deactivates service + oauth_client + bumps security revision + emits intent.
    monitor.lock().unwrap().reset();
    let Json(resp) = Box::pin(REQUEST.scope(
        (),
        delete_service(
            State(state.clone()),
            test_auth_user(&admin),
            Path(created.id.clone()),
        ),
    ))
    .await
    .unwrap();
    assert!(!resp.message.is_empty());
    assert_all_commits_majority(&monitor, 1);

    let after_svc = state
        .db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "_id": &created.id })
        .await
        .unwrap()
        .unwrap();
    assert!(!after_svc.is_active);
    assert!(
        after_svc.deactivation_cleanup_pending_at.is_none(),
        "inline drain cleared the cleanup marker"
    );
    let after_oauth = state
        .db
        .collection::<Document>(OAUTH_CLIENTS)
        .find_one(doc! { "_id": &oauth_client_id })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_oauth.get_bool("is_active"), Ok(false));
    assert_eq!(
        after_oauth.get_i64("machine_external_security_revision"),
        Ok(before_rev + 1)
    );
    assert_eq!(
        intent_event_types(&rows(&state.db, INTENTS).await),
        vec!["service_deleted"]
    );
    sweep_twice_and_verify_chain(&state).await;

    // 4c. Sequential DELETE on an already-inactive service returns 200 and records NO `service_deleted` (§5.5).
    let Json(_) = Box::pin(delete_service(
        State(state.clone()),
        test_auth_user(&admin),
        Path(created.id.clone()),
    ))
    .await
    .unwrap();
    assert!(
        rows(&state.db, INTENTS).await.is_empty(),
        "sequential DELETE on already-inactive service must record no service_deleted"
    );

    // 4d. Competing concurrent DELETEs record exactly ONE `service_deleted`.
    let race_svc = seed_platform_catalog_service(&state, &admin, "delete-race-svc").await;
    let (r1, r2) = tokio::join!(
        Box::pin(delete_service(
            State(state.clone()),
            test_auth_user(&admin),
            Path(race_svc.id.clone()),
        )),
        Box::pin(delete_service(
            State(state.clone()),
            test_auth_user(&admin),
            Path(race_svc.id.clone()),
        ))
    );
    assert!(
        r1.is_ok() || r2.is_ok(),
        "at least one concurrent DELETE must succeed: r1={r1:?} r2={r2:?}"
    );
    assert_eq!(
        intent_event_types(&rows(&state.db, INTENTS).await),
        vec!["service_deleted"]
    );

    server.abort();
    cleanup(&state.db).await;
}

#[tokio::test]
async fn delete_service_crash_before_drain_recovers_via_sweeper_and_blocks_reactivation() {
    let (state, monitor, admin) = setup_db("audit_delete_crash_recovery").await;
    let (base_url, server) = spawn_empty_docs_server().await;

    // Create an OIDC service with 3 active legacy user_service_connections.
    let create_req: CreateServiceRequest = serde_json::from_value(json!({
        "name": "Crash Recovery Service",
        "slug": "crash-recovery-svc",
        "base_url": base_url,
        "service_type": "http",
        "service_category": "internal",
        "visibility": "public",
        "auth_method": "oidc"
    }))
    .unwrap();
    let Json(created) = Box::pin(create_service(
        State(state.clone()),
        test_auth_user(&admin),
        TelemetryContext::default(),
        Json(create_req),
    ))
    .await
    .unwrap();
    sweep_twice_and_verify_chain(&state).await;

    let mut conn_ids = Vec::new();
    for i in 0..3 {
        let uid = Uuid::new_v4().to_string();
        conn_ids.push(
            insert_active_legacy_connection(
                &state,
                &created.id,
                &uid,
                format!("legacy-secret-{i}").as_bytes(),
            )
            .await,
        );
    }

    // Stop right at commitTransaction ACK, BEFORE the inline drain runs!
    monitor
        .lock()
        .unwrap()
        .arm_stop(|cmd, coll, _| cmd == "findAndModify" && coll == DOWNSTREAM_SERVICES);
    let died = std::panic::AssertUnwindSafe(REQUEST.scope(
        (),
        Box::pin(delete_service(
            State(state.clone()),
            test_auth_user(&admin),
            Path(created.id.clone()),
        )),
    ))
    .catch_unwind()
    .await;
    assert!(
        died.err()
            .and_then(|p| p.downcast::<ProcessStopped>().ok())
            .is_some(),
        "expected death after deactivation commitTransaction ACK"
    );
    assert_all_commits_majority(&monitor, 1);

    // State immediately after crash: deactivated, marker set, OIDC client disabled,
    // `service_deleted` intent durable, active legacy connections NOT yet drained.
    let crashed_svc = state
        .db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "_id": &created.id })
        .await
        .unwrap()
        .unwrap();
    assert!(!crashed_svc.is_active);
    assert!(crashed_svc.deactivation_cleanup_pending_at.is_some());
    let oauth_client = state
        .db
        .collection::<Document>(OAUTH_CLIENTS)
        .find_one(doc! { "_id": crashed_svc.oauth_client_id.as_deref().unwrap() })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(oauth_client.get_bool("is_active"), Ok(false));
    assert_eq!(
        state
            .db
            .collection::<Document>(USER_SERVICE_CONNECTIONS)
            .count_documents(doc! { "service_id": &created.id, "is_active": true })
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        intent_event_types(&rows(&state.db, INTENTS).await),
        vec!["service_deleted"]
    );

    // Reactivation MUST be refused with 409 Conflict while marker is set (both non-skill and skill paths).
    let reactivate_err = Box::pin(update_service(
        State(state.clone()),
        test_auth_user(&admin),
        TelemetryContext::default(),
        Path(created.id.clone()),
        Json(serde_json::from_value(json!({ "is_active": true })).unwrap()),
    ))
    .await
    .unwrap_err();
    assert!(
        matches!(reactivate_err, AppError::Conflict(_)),
        "expected 409 Conflict during pending cleanup, got {reactivate_err:?}"
    );
    let reactivate_skill_err = Box::pin(update_service(
        State(state.clone()),
        test_auth_user(&admin),
        TelemetryContext::default(),
        Path(created.id.clone()),
        Json(
            serde_json::from_value(json!({
                "is_active": true,
                "recommended_skills": ["publisher/s1"],
                "skills_revision": 0,
                "skills_request_id": Uuid::new_v4().to_string()
            }))
            .unwrap(),
        ),
    ))
    .await
    .unwrap_err();
    assert!(
        matches!(reactivate_skill_err, AppError::Conflict(_)),
        "expected 409 Conflict on skill path during pending cleanup, got {reactivate_skill_err:?}"
    );

    // Background sweeper recovers automatically!
    let wiped = catalog_deactivation_service::sweep(&state.db)
        .await
        .unwrap();
    assert_eq!(wiped, 3);

    // Marker cleared and every legacy connection row wiped cleanly (§5.2).
    let recovered_svc = state
        .db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "_id": &created.id })
        .await
        .unwrap()
        .unwrap();
    assert!(recovered_svc.deactivation_cleanup_pending_at.is_none());
    for cid in &conn_ids {
        let row = state
            .db
            .collection::<UserServiceConnection>(USER_SERVICE_CONNECTIONS)
            .find_one(doc! { "_id": cid })
            .await
            .unwrap()
            .unwrap();
        assert!(!row.is_active);
        assert!(row.credential_encrypted.is_none());
        assert!(row.secret_context_versions.is_empty());
        assert!(row.credential_type.is_none());
        assert!(row.credential_label.is_none());
        assert_eq!(row.state_version, 2);
        connection_record_service::validate(&row).unwrap();
    }

    // Reactivation now succeeds once the sweeper cleared the marker.
    let Json(reactivated) = Box::pin(update_service(
        State(state.clone()),
        test_auth_user(&admin),
        TelemetryContext::default(),
        Path(created.id.clone()),
        Json(serde_json::from_value(json!({ "is_active": true })).unwrap()),
    ))
    .await
    .unwrap();
    assert!(reactivated.is_active);

    // `service_created` + `service_deleted` + reactivation `service_updated` sweep cleanly into the chain.
    let audits = sweep_twice_and_verify_chain(&state).await;
    let mut audit_types: Vec<String> = audits
        .iter()
        .map(|row| row.get_str("event_type").unwrap().to_owned())
        .collect();
    audit_types.sort();
    assert_eq!(
        audit_types,
        vec!["service_created", "service_deleted", "service_updated"]
    );

    server.abort();
    cleanup(&state.db).await;
}

#[tokio::test]
async fn delete_service_sweeper_race_multi_batch_and_shutdown_drain() {
    let (state, _monitor, admin) = setup_db("audit_delete_sweeper_stress").await;

    // 4e. Two sweepers racing concurrently across 120 active connections.
    let mut race_svc = dummy_service();
    race_svc.id = Uuid::new_v4().to_string();
    race_svc.slug = "sweeper-race-svc".into();
    race_svc.created_by = admin.clone();
    race_svc.is_active = false;
    race_svc.deactivation_cleanup_pending_at = Some(Utc::now());
    state
        .db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .insert_one(&race_svc)
        .await
        .unwrap();

    let now = Utc::now();
    let race_docs: Vec<UserServiceConnection> = (0..120)
        .map(|i| UserServiceConnection {
            id: format!("race-{i:04}"),
            user_id: format!("user-{i:04}"),
            service_id: race_svc.id.clone(),
            credential_encrypted: Some(vec![1, 2, 3, 4]),
            secret_context_versions: std::collections::BTreeMap::from([(
                "credential_encrypted".to_owned(),
                3,
            )]),
            credential_type: Some("bearer".to_owned()),
            credential_label: Some("key".to_owned()),
            metadata: None,
            is_active: true,
            state_version: 1,
            created_at: now,
            updated_at: now,
        })
        .collect();
    state
        .db
        .collection::<UserServiceConnection>(USER_SERVICE_CONNECTIONS)
        .insert_many(&race_docs)
        .await
        .unwrap();

    let (w1, w2) = tokio::join!(
        catalog_deactivation_service::sweep(&state.db),
        catalog_deactivation_service::sweep(&state.db),
    );
    let w1 = w1.unwrap();
    let w2 = w2.unwrap();
    assert_eq!(
        w1 + w2,
        120,
        "racing sweepers must wipe each row exactly once"
    );
    let race_after = state
        .db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "_id": &race_svc.id })
        .await
        .unwrap()
        .unwrap();
    assert!(race_after.deactivation_cleanup_pending_at.is_none());
    let wrong_version = state
        .db
        .collection::<Document>(USER_SERVICE_CONNECTIONS)
        .count_documents(doc! { "service_id": &race_svc.id, "state_version": { "$ne": 2_i64 } })
        .await
        .unwrap();
    assert_eq!(wrong_version, 0, "every row must bump state_version once");

    // 4f. Drain larger than one 500-row batch (650 rows -> 500 + 150).
    let mut big_svc = dummy_service();
    big_svc.id = Uuid::new_v4().to_string();
    big_svc.slug = "multi-batch-svc".into();
    big_svc.created_by = admin.clone();
    big_svc.is_active = false;
    big_svc.deactivation_cleanup_pending_at = Some(Utc::now());
    state
        .db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .insert_one(&big_svc)
        .await
        .unwrap();

    let total_rows = (catalog_deactivation_service::BATCH_LIMIT as usize) + 150;
    let big_docs: Vec<UserServiceConnection> = (0..total_rows)
        .map(|i| UserServiceConnection {
            id: format!("big-{i:04}"),
            user_id: format!("big-user-{i:04}"),
            service_id: big_svc.id.clone(),
            credential_encrypted: Some(vec![9, 8, 7]),
            secret_context_versions: std::collections::BTreeMap::from([(
                "credential_encrypted".to_owned(),
                3,
            )]),
            credential_type: Some("api_key".to_owned()),
            credential_label: Some("big".to_owned()),
            metadata: None,
            is_active: true,
            state_version: 1,
            created_at: now,
            updated_at: now,
        })
        .collect();
    state
        .db
        .collection::<UserServiceConnection>(USER_SERVICE_CONNECTIONS)
        .insert_many(&big_docs)
        .await
        .unwrap();

    let wiped_big = catalog_deactivation_service::sweep(&state.db)
        .await
        .unwrap();
    assert_eq!(wiped_big, total_rows as u64);
    assert_eq!(
        state
            .db
            .collection::<Document>(USER_SERVICE_CONNECTIONS)
            .count_documents(doc! { "service_id": &big_svc.id, "is_active": true })
            .await
            .unwrap(),
        0
    );
    let big_after = state
        .db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "_id": &big_svc.id })
        .await
        .unwrap()
        .unwrap();
    assert!(big_after.deactivation_cleanup_pending_at.is_none());

    // 4g. Draining runtime stops claiming new services.
    let mut drain_svc = dummy_service();
    drain_svc.id = Uuid::new_v4().to_string();
    drain_svc.slug = "drain-stop-svc".into();
    drain_svc.created_by = admin.clone();
    drain_svc.is_active = false;
    drain_svc.deactivation_cleanup_pending_at = Some(Utc::now());
    state
        .db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .insert_one(&drain_svc)
        .await
        .unwrap();
    insert_active_legacy_connection(&state, &drain_svc.id, &admin, b"stay-until-next-boot").await;

    let runtime = shutdown::Runtime::default();
    runtime.begin_drain();
    let drained = catalog_deactivation_service::sweep_with_runtime(&state.db, &runtime)
        .await
        .unwrap();
    assert_eq!(drained, 0);
    assert_eq!(
        state
            .db
            .collection::<Document>(USER_SERVICE_CONNECTIONS)
            .count_documents(doc! { "service_id": &drain_svc.id, "is_active": true })
            .await
            .unwrap(),
        1
    );

    cleanup(&state.db).await;
}

// ============================================================================
// 5. commit_oidc_update majority write concern (§5.9)
// ============================================================================

#[tokio::test]
async fn regenerate_oidc_secret_commits_with_majority_write_concern() {
    let (state, monitor, admin) = setup_db("audit_oidc_majority").await;
    let (base_url, server) = spawn_empty_docs_server().await;

    let create_req: CreateServiceRequest = serde_json::from_value(json!({
        "name": "OIDC Majority",
        "slug": "oidc-majority",
        "base_url": base_url,
        "service_type": "http",
        "service_category": "internal",
        "visibility": "public",
        "auth_method": "oidc"
    }))
    .unwrap();
    let Json(created) = Box::pin(create_service(
        State(state.clone()),
        test_auth_user(&admin),
        TelemetryContext::default(),
        Json(create_req),
    ))
    .await
    .unwrap();
    sweep_twice_and_verify_chain(&state).await;

    monitor.lock().unwrap().reset();
    let Json(resp) = Box::pin(REQUEST.scope(
        (),
        regenerate_oidc_secret(
            State(state.clone()),
            test_auth_user(&admin),
            Path(created.id.clone()),
        ),
    ))
    .await
    .unwrap();
    assert!(!resp.client_secret.is_empty());
    assert_all_commits_majority(&monitor, 1);

    server.abort();
    cleanup(&state.db).await;
}

// ============================================================================
// 6. Platform Connections, Binding Switches, Cosmetics & Per-User Headers
// ============================================================================

#[tokio::test]
async fn platform_connection_binding_active_and_cosmetics_commit_durable_intents_and_rollback() {
    let (state, monitor, admin) = setup_db("audit_platform_connections").await;
    let catalog = seed_platform_catalog_service(&state, &admin, "plat-audit-svc").await;

    // Org owner + admin member + configured Member OrgRoleScope (to verify §4 single-tx scope update).
    let org_id = Uuid::new_v4().to_string();
    state
        .db
        .collection::<User>(USERS)
        .insert_one(test_user(&org_id, UserType::Org))
        .await
        .unwrap();
    let member_admin = seed_user(&state.db, false).await;
    state
        .db
        .collection::<crate::models::org_membership::OrgMembership>(MEMBERSHIPS)
        .insert_one(test_membership(
            &org_id,
            &member_admin,
            OrgRole::Admin,
            None,
        ))
        .await
        .unwrap();
    org_role_scope_service::set_scope(
        &state.db,
        &org_id,
        OrgRole::Member,
        Some(vec!["preexisting-svc".to_owned()]),
        &member_admin,
    )
    .await
    .unwrap();
    security_effect_service::sweep(&state.db, &state.encryption_keys)
        .await
        .unwrap();

    // Create platform connection owned by org (admin_only = true initially).
    let created = create_platform_key(
        &state.db,
        &org_id,
        &member_admin,
        &catalog.slug,
        "Org Platform",
        None,
        true,
        None,
    )
    .await
    .unwrap();
    let service_id = created.service.id.clone();

    // 6a. Multi-field cosmetics edit (label + skills + is_active: false + admin_only: false
    // + custom_user_agent + default_request_headers) -> ONE majority tx with BOTH intents!
    monitor
        .lock()
        .unwrap()
        .arm_stop(|cmd, coll, _| cmd == "update" && coll == USER_SERVICES);
    let multi_req: UpdateKeyRequest = serde_json::from_value(json!({
        "label": "Org Platform Renamed",
        "recommended_skills": ["org/skill-a"],
        "is_active": false,
        "admin_only": false,
        "custom_user_agent": "OrgAgent/2.0",
        "default_request_headers": [
            { "name": "X-Org-Header", "value": "secret-org-header-value", "sensitive": true }
        ]
    }))
    .unwrap();
    let died = std::panic::AssertUnwindSafe(REQUEST.scope(
        (),
        Box::pin(update_key(
            State(state.clone()),
            test_auth_user(&member_admin),
            Path(service_id.clone()),
            Json(multi_req),
        )),
    ))
    .catch_unwind()
    .await;
    assert!(
        died.err()
            .and_then(|p| p.downcast::<ProcessStopped>().ok())
            .is_some()
    );
    assert_all_commits_majority(&monitor, 1);
    assert_eq!(
        monitor.lock().unwrap().commit_write_concerns.len(),
        1,
        "cosmetics merge must commit in exactly ONE transaction"
    );

    // Verify UserService, UserEndpoint, OrgRoleScope, and BOTH intents committed together.
    let stored_us = state
        .db
        .collection::<Document>(USER_SERVICES)
        .find_one(doc! { "_id": &service_id })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored_us.get_bool("is_active"), Ok(false));
    assert_eq!(stored_us.get_bool("admin_only"), Ok(false));
    let stored_ep = state
        .db
        .collection::<Document>(USER_ENDPOINTS)
        .find_one(doc! { "_id": &created.endpoint.id })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored_ep.get_str("label"), Ok("Org Platform Renamed"));
    let scope = org_role_scope_service::get_scope(&state.db, &org_id, OrgRole::Member)
        .await
        .unwrap()
        .unwrap();
    assert!(
        scope.allowed_service_ids.unwrap().contains(&service_id),
        "OrgRoleScope must include service_id in the same transaction"
    );
    let pending = rows(&state.db, INTENTS).await;
    assert_eq!(
        intent_event_types(&pending),
        vec!["service_disabled", "user_service_default_headers_updated"]
    );
    assert_no_secrets(&pending, &["secret-org-header-value"]);
    sweep_twice_and_verify_chain(&state).await;

    // 6b. Active-only toggle (`is_active: true`) -> `service_enabled`.
    monitor.lock().unwrap().reset();
    let _ = Box::pin(REQUEST.scope(
        (),
        update_key(
            State(state.clone()),
            test_auth_user(&member_admin),
            Path(service_id.clone()),
            Json(serde_json::from_value(json!({ "is_active": true })).unwrap()),
        ),
    ))
    .await
    .unwrap();
    assert_all_commits_majority(&monitor, 1);
    assert_eq!(
        intent_event_types(&rows(&state.db, INTENTS).await),
        vec!["service_enabled"]
    );
    sweep_twice_and_verify_chain(&state).await;

    // 6c. §5.1: UserService-only cosmetics edit (no label, no skills) succeeds -> `service_updated`.
    monitor.lock().unwrap().reset();
    let _ = Box::pin(REQUEST.scope(
        (),
        update_key(
            State(state.clone()),
            test_auth_user(&member_admin),
            Path(service_id.clone()),
            Json(serde_json::from_value(json!({ "custom_user_agent": "OnlyUA/1.0" })).unwrap()),
        ),
    ))
    .await
    .unwrap();
    assert_all_commits_majority(&monitor, 1);
    assert_eq!(
        intent_event_types(&rows(&state.db, INTENTS).await),
        vec!["service_updated"]
    );
    sweep_twice_and_verify_chain(&state).await;

    // 6d. Binding switch: platform -> user, and user -> platform -> `service_credential_binding_changed`.
    monitor.lock().unwrap().reset();
    let _ = Box::pin(
        REQUEST.scope(
            (),
            update_key(
                State(state.clone()),
                test_auth_user(&member_admin),
                Path(service_id.clone()),
                Json(
                    serde_json::from_value(json!({
                        "use_platform_key": false,
                        "credential": "user-byok-secret-111"
                    }))
                    .unwrap(),
                ),
            ),
        ),
    )
    .await
    .unwrap();
    assert_all_commits_majority(&monitor, 1);
    let pending = rows(&state.db, INTENTS).await;
    assert_eq!(
        intent_event_types(&pending),
        vec!["service_credential_binding_changed"]
    );
    assert_no_secrets(&pending, &["user-byok-secret-111"]);
    sweep_twice_and_verify_chain(&state).await;

    // 6e. BYOK `PUT /api/v1/user-services/{id}` (direct AND node-routed) with default_request_headers.
    monitor.lock().unwrap().reset();
    let _ = Box::pin(REQUEST.scope(
        (),
        update_user_service(
            State(state.clone()),
            test_auth_user(&member_admin),
            TelemetryContext::default(),
            Path(service_id.clone()),
            Json(
                serde_json::from_value(json!({
                    "default_request_headers": [
                        { "name": "X-Direct-Hdr", "value": "direct-secret-header", "sensitive": true }
                    ]
                }))
                .unwrap(),
            ),
        ),
    ))
    .await
    .unwrap();
    assert_all_commits_majority(&monitor, 1);
    let pending = rows(&state.db, INTENTS).await;
    assert_eq!(
        intent_event_types(&pending),
        vec!["user_service_default_headers_updated"]
    );
    assert_no_secrets(&pending, &["direct-secret-header"]);
    sweep_twice_and_verify_chain(&state).await;

    // Node-routed `PUT /api/v1/user-services/{id}` with default_request_headers joins `commit_route_with_intents`.
    let node_owner = seed_user(&state.db, false).await;
    let node_svc_cat = seed_platform_catalog_service(&state, &admin, "node-hdr-cat").await;
    let (_tok_id, raw_reg_token, _exp) =
        node_service::create_registration_token(&state.db, &node_owner, "test-node", 10, 600)
            .await
            .unwrap();
    let (node, _node_secret, _node_id) =
        node_service::register_node(&state.db, &state.encryption_keys, &raw_reg_token, None)
            .await
            .unwrap();
    let ep_id = Uuid::new_v4().to_string();
    state
        .db
        .collection::<crate::models::user_endpoint::UserEndpoint>(USER_ENDPOINTS)
        .insert_one(test_user_endpoint(
            &ep_id,
            &node_owner,
            "Node EP",
            "https://example.com",
            None,
            Some(&node_svc_cat.id),
        ))
        .await
        .unwrap();
    let node_us_id = Uuid::new_v4().to_string();
    state
        .db
        .collection::<crate::models::user_service::UserService>(USER_SERVICES)
        .insert_one(test_user_service(
            &node_us_id,
            &node_owner,
            "node-hdr-cat",
            &ep_id,
            Some(&node_svc_cat.id),
            None,
        ))
        .await
        .unwrap();
    monitor.lock().unwrap().reset();
    let _ = Box::pin(REQUEST.scope(
        (),
        update_user_service(
            State(state.clone()),
            test_auth_user(&node_owner),
            TelemetryContext::default(),
            Path(node_us_id.clone()),
            Json(
                serde_json::from_value(json!({
                    "node_id": node.id,
                    "default_request_headers": [
                        { "name": "X-Node-Hdr", "value": "node-secret-header", "sensitive": true }
                    ]
                }))
                .unwrap(),
            ),
        ),
    ))
    .await
    .unwrap();
    assert_all_commits_majority(&monitor, 1);
    let pending = rows(&state.db, INTENTS).await;
    assert_eq!(
        intent_event_types(&pending),
        vec!["user_service_default_headers_updated"]
    );
    assert_no_secrets(&pending, &["node-secret-header"]);
    sweep_twice_and_verify_chain(&state).await;

    // Switch back from user -> platform, and verify rejected-intent rollback on cosmetics & switch.
    let _ = Box::pin(update_key(
        State(state.clone()),
        test_auth_user(&member_admin),
        Path(service_id.clone()),
        Json(serde_json::from_value(json!({ "use_platform_key": true })).unwrap()),
    ))
    .await
    .unwrap();
    assert_eq!(
        intent_event_types(&rows(&state.db, INTENTS).await),
        vec!["service_credential_binding_changed"]
    );
    sweep_twice_and_verify_chain(&state).await;

    // 6f. Rejected-intent rollback on cosmetics leaves user_services, user_endpoints & org_role_scopes unchanged.
    org_role_scope_service::set_scope(
        &state.db,
        &org_id,
        OrgRole::Member,
        Some(vec!["only-before".to_owned()]),
        &member_admin,
    )
    .await
    .unwrap();
    security_effect_service::sweep(&state.db, &state.encryption_keys)
        .await
        .unwrap();
    let before_us = rows(&state.db, USER_SERVICES).await;
    let before_ep = rows(&state.db, USER_ENDPOINTS).await;
    let before_scopes = rows(&state.db, ORG_ROLE_SCOPES).await;
    reject_intents(&state.db).await;

    let err = Box::pin(update_key(
        State(state.clone()),
        test_auth_user(&member_admin),
        Path(service_id.clone()),
        Json(
            serde_json::from_value(json!({
                "label": "Must Rollback",
                "is_active": false,
                "admin_only": false,
                "default_request_headers": [
                    { "name": "X-Rollback", "value": "val", "sensitive": false }
                ]
            }))
            .unwrap(),
        ),
    ))
    .await
    .unwrap_err();
    assert!(matches!(err, AppError::DatabaseError(_)));
    assert_eq!(rows(&state.db, USER_SERVICES).await, before_us);
    assert_eq!(rows(&state.db, USER_ENDPOINTS).await, before_ep);
    assert_eq!(rows(&state.db, ORG_ROLE_SCOPES).await, before_scopes);

    // Rejected-intent rollback on binding switch (platform -> user): KMS/UserApiKey
    // preparation runs before the binding-flip tx, and when the binding-flip tx aborts,
    // `credential_binding` stays `"platform"` and `state_version` is unchanged.
    let before_state_version = state
        .db
        .collection::<Document>(USER_SERVICES)
        .find_one(doc! { "_id": &service_id })
        .await
        .unwrap()
        .unwrap()
        .get_i64("state_version")
        .unwrap();
    let err = Box::pin(update_key(
        State(state.clone()),
        test_auth_user(&member_admin),
        Path(service_id.clone()),
        Json(
            serde_json::from_value(json!({
                "use_platform_key": false,
                "credential": "rollback-secret"
            }))
            .unwrap(),
        ),
    ))
    .await
    .unwrap_err();
    assert!(matches!(err, AppError::DatabaseError(_)));
    let after_switch_rollback = state
        .db
        .collection::<Document>(USER_SERVICES)
        .find_one(doc! { "_id": &service_id })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        after_switch_rollback.get_str("credential_binding"),
        Ok("platform")
    );
    assert_eq!(
        after_switch_rollback.get_i64("state_version"),
        Ok(before_state_version)
    );
    assert!(rows(&state.db, INTENTS).await.is_empty());

    // Rejected-intent rollback on binding switch (user -> platform) leaves the entire
    // `user_services` collection byte-for-byte unchanged.
    allow_intents(&state.db).await;
    let _ = Box::pin(update_key(
        State(state.clone()),
        test_auth_user(&member_admin),
        Path(service_id.clone()),
        Json(
            serde_json::from_value(json!({
                "use_platform_key": false,
                "credential": "user-before-rollback"
            }))
            .unwrap(),
        ),
    ))
    .await
    .unwrap();
    sweep_twice_and_verify_chain(&state).await;
    let before_user_to_plat = rows(&state.db, USER_SERVICES).await;
    reject_intents(&state.db).await;
    let err = Box::pin(update_key(
        State(state.clone()),
        test_auth_user(&member_admin),
        Path(service_id.clone()),
        Json(serde_json::from_value(json!({ "use_platform_key": true })).unwrap()),
    ))
    .await
    .unwrap_err();
    assert!(matches!(err, AppError::DatabaseError(_)));
    assert_eq!(rows(&state.db, USER_SERVICES).await, before_user_to_plat);
    assert!(rows(&state.db, INTENTS).await.is_empty());

    cleanup(&state.db).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn platform_connection_delete_races_and_missing_endpoint_rollback() {
    let (state, monitor, admin) = setup_db("audit_platform_races").await;
    let catalog = seed_platform_catalog_service(&state, &admin, "plat-race-svc").await;

    let org_id = Uuid::new_v4().to_string();
    state
        .db
        .collection::<User>(USERS)
        .insert_one(test_user(&org_id, UserType::Org))
        .await
        .unwrap();
    let actor = seed_user(&state.db, false).await;
    state
        .db
        .collection::<crate::models::org_membership::OrgMembership>(MEMBERSHIPS)
        .insert_one(test_membership(&org_id, &actor, OrgRole::Admin, None))
        .await
        .unwrap();
    org_role_scope_service::set_scope(
        &state.db,
        &org_id,
        OrgRole::Member,
        Some(vec!["preexisting".to_owned()]),
        &actor,
    )
    .await
    .unwrap();
    security_effect_service::sweep(&state.db, &state.encryption_keys)
        .await
        .unwrap();

    let created = create_platform_key(
        &state.db,
        &org_id,
        &actor,
        &catalog.slug,
        "Race Target",
        None,
        true,
        None,
    )
    .await
    .unwrap();
    let audit_actor = audit_service::AuditActor::from_auth_user(&test_auth_user(&actor));

    // 6g. §3.13: Missing `UserEndpoint` during `update_platform_connection_cosmetics` rolls back
    // `UserService`, `OrgRoleScope`, and records 0 intents.
    state
        .db
        .collection::<Document>(USER_ENDPOINTS)
        .delete_one(doc! { "_id": &created.endpoint.id })
        .await
        .unwrap();
    let before_us = rows(&state.db, USER_SERVICES).await;
    let before_scopes = rows(&state.db, ORG_ROLE_SCOPES).await;
    let hdrs = Some(vec![DefaultRequestHeader {
        name: "X-Rollback-Ep".into(),
        value: zeroize::Zeroizing::new("v".into()),
        overridable: false,
        sensitive: false,
    }]);
    let err = update_platform_connection_cosmetics_for_actor(
        &state.db,
        &state.encryption_keys,
        &org_id,
        &actor,
        &created.service.id,
        Some("New Label"),
        None,
        Some(false),
        Some(false),
        Some("NewUA/1.0"),
        Some(&hdrs),
        Some(&audit_actor),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, AppError::NotFound(_)), "got {err:?}");
    assert_eq!(rows(&state.db, USER_SERVICES).await, before_us);
    assert_eq!(rows(&state.db, ORG_ROLE_SCOPES).await, before_scopes);
    assert!(rows(&state.db, INTENTS).await.is_empty());

    // 6h. §3.13: Concurrent soft-delete landing AFTER pre-read and BEFORE the
    // transaction's `update_one` must hit the in-tx `deleted_at: null` filter,
    // return 404 NotFound, leave sibling collections untouched, and emit 0 intents.
    for (idx, kind) in ["switch", "active", "cosmetics"].into_iter().enumerate() {
        let target = create_platform_key(
            &state.db,
            &org_id,
            &actor,
            &catalog.slug,
            &format!("Race Conn {kind}"),
            Some(&format!("race-conn-{kind}-{idx}")),
            true,
            None,
        )
        .await
        .unwrap();
        let before_ep = rows(&state.db, USER_ENDPOINTS).await;
        let before_scopes = rows(&state.db, ORG_ROLE_SCOPES).await;

        // `cosmetics` calls `get_user_service` twice (once in `update_platform_connection_cosmetics_for_actor`
        // and once inside `prepare_service_update`); skip the first `find` so both pre-reads succeed
        // and `deleted_at` lands strictly before the transaction's `update_one`.
        let skip = usize::from(kind == "cosmetics");
        let (trigger_rx, done_tx) =
            monitor
                .lock()
                .unwrap()
                .arm_inject_after_read("find", USER_SERVICES, skip);
        let db_bg = state.db.clone();
        let svc_bg = target.service.id.clone();
        let injector = tokio::spawn(async move {
            tokio::task::spawn_blocking(move || trigger_rx.recv().unwrap())
                .await
                .unwrap();
            db_bg
                .collection::<Document>(USER_SERVICES)
                .update_one(
                    doc! { "_id": &svc_bg },
                    doc! { "$set": { "deleted_at": bson::DateTime::now() } },
                )
                .await
                .unwrap();
            done_tx.send(()).unwrap();
        });

        let err = REQUEST
            .scope((), async {
                match kind {
                    "switch" => switch_credential_binding_for_actor(
                        &state.db,
                        &state.encryption_keys,
                        &org_id,
                        &target.service.id,
                        false,
                        Some("race-user-secret"),
                        OauthClientCredentialsInput::None,
                        Some(&audit_actor),
                    )
                    .await
                    .unwrap_err(),
                    "active" => set_platform_connection_active_for_actor(
                        &state.db,
                        &org_id,
                        &target.service.id,
                        false,
                        Some(&audit_actor),
                    )
                    .await
                    .unwrap_err(),
                    "cosmetics" => update_platform_connection_cosmetics_for_actor(
                        &state.db,
                        &state.encryption_keys,
                        &org_id,
                        &actor,
                        &target.service.id,
                        Some("Should Not Commit"),
                        None,
                        Some(false),
                        Some(false),
                        None,
                        None,
                        Some(&audit_actor),
                    )
                    .await
                    .unwrap_err(),
                    _ => unreachable!(),
                }
            })
            .await;
        injector.await.unwrap();
        assert!(
            matches!(err, AppError::NotFound(_)),
            "{kind}: expected 404 after concurrent soft-delete, got {err:?}"
        );
        {
            let m = monitor.lock().unwrap();
            assert!(
                m.commands
                    .iter()
                    .any(|(cmd, coll)| cmd == "update" && coll == USER_SERVICES),
                "{kind}: expected transaction update_one on user_services before 404, commands={:?}",
                m.commands
            );
        }
        assert_eq!(rows(&state.db, USER_ENDPOINTS).await, before_ep);
        assert_eq!(rows(&state.db, ORG_ROLE_SCOPES).await, before_scopes);
        assert!(
            rows(&state.db, INTENTS).await.is_empty(),
            "{kind}: concurrent soft-delete must emit 0 intents"
        );
    }

    cleanup(&state.db).await;
}

// ============================================================================
// 7. Field-by-Field Parity & Variable-List Truncation
// ============================================================================

#[tokio::test]
async fn catalog_and_platform_audit_field_parity_and_truncation() {
    let (state, _monitor, admin) = setup_db("audit_field_parity").await;
    let (base_url, server) = spawn_empty_docs_server().await;

    // First-party human JWT auth (catalog platform-key/billing create requires first-party human).
    let mut human_auth = test_auth_user(&admin);
    human_auth.ip_address = Some("198.51.100.7".into());
    human_auth.user_agent = Some("ParityClient/1.0 🦀".into());

    let context = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
    let created = crate::turn_trace::scope(context, async {
        let req = full_create_request("parity-svc", &base_url, &Uuid::new_v4().to_string());
        let Json(created) = Box::pin(create_service(
            State(state.clone()),
            human_auth.clone(),
            TelemetryContext::default(),
            Json(req),
        ))
        .await
        .unwrap();
        created
    })
    .await;

    security_effect_service::sweep(&state.db, &state.encryption_keys)
        .await
        .unwrap();
    let actual_rows = rows(&state.db, AUDIT_LOGS).await;
    assert_eq!(actual_rows.len(), 6);

    // Compare each swept create row field-by-field against `audit_service::log_for_user`.
    for mut actual in actual_rows {
        let event_type = actual.get_str("event_type").unwrap().to_owned();
        let expected_data = match event_type.as_str() {
            "service_created" => json!({ "service_id": &created.id, "name": &created.name }),
            "service_platform_price_set" => {
                json!({ "service_id": &created.id, "metric_code": "platform_svc_parity-svc" })
            }
            _ => json!({ "service_id": &created.id }),
        };
        let written = audit_service::notify_on_audit_write_for_user(&event_type, &admin);
        crate::turn_trace::scope(context, async {
            audit_service::log_for_user(
                state.db.clone(),
                &human_auth,
                &event_type,
                Some(expected_data),
            );
        })
        .await;
        let old_id = written.await.unwrap();
        let mut old = state
            .db
            .collection::<Document>(AUDIT_LOGS)
            .find_one(doc! { "_id": old_id })
            .await
            .unwrap()
            .unwrap();
        for field in ["_id", "created_at", "seq", "prev_hash", "entry_hash"] {
            actual.remove(field);
            old.remove(field);
        }
        assert_eq!(actual, old, "field parity mismatch for {event_type}");
    }

    // Verify full API-key actor parity on `service_updated` AND exact `None` network/key
    // actor parity on `user_service_default_headers_updated` in one `update_key` call.
    let mut key_auth = human_auth.clone();
    key_auth.api_key_id = Some(Uuid::new_v4().to_string());
    key_auth.api_key_name = Some("Parity Key 🦀".into());

    state
        .db
        .collection::<Document>(AUDIT_LOGS)
        .delete_many(doc! {})
        .await
        .unwrap();
    let catalog = seed_platform_catalog_service(&state, &admin, "parity-hdr-svc").await;
    let plat = create_platform_key(
        &state.db,
        &admin,
        &admin,
        &catalog.slug,
        "Parity Plat",
        None,
        false,
        None,
    )
    .await
    .unwrap();
    crate::turn_trace::scope(context, async {
        let _ = Box::pin(update_key(
            State(state.clone()),
            key_auth.clone(),
            Path(plat.service.id.clone()),
            Json(
                serde_json::from_value(json!({
                    "default_request_headers": [
                        { "name": "X-Parity-One", "value": "v1", "sensitive": false }
                    ]
                }))
                .unwrap(),
            ),
        ))
        .await
        .unwrap();
    })
    .await;
    security_effect_service::sweep(&state.db, &state.encryption_keys)
        .await
        .unwrap();
    let mut svc_upd_actual = state
        .db
        .collection::<Document>(AUDIT_LOGS)
        .find_one(doc! { "event_type": "service_updated" })
        .await
        .unwrap()
        .unwrap();
    let written = audit_service::notify_on_audit_write_for_user("service_updated", &admin);
    crate::turn_trace::scope(context, async {
        audit_service::log_for_user(
            state.db.clone(),
            &key_auth,
            "service_updated",
            Some(json!({ "service_id": &plat.service.id })),
        );
    })
    .await;
    let old_id = written.await.unwrap();
    let mut svc_upd_old = state
        .db
        .collection::<Document>(AUDIT_LOGS)
        .find_one(doc! { "_id": old_id })
        .await
        .unwrap()
        .unwrap();
    for field in ["_id", "created_at", "seq", "prev_hash", "entry_hash"] {
        svc_upd_actual.remove(field);
        svc_upd_old.remove(field);
    }
    assert_eq!(
        svc_upd_actual, svc_upd_old,
        "platform service_updated full API-key actor parity"
    );
    let mut hdr_actual = state
        .db
        .collection::<Document>(AUDIT_LOGS)
        .find_one(doc! { "event_type": "user_service_default_headers_updated" })
        .await
        .unwrap()
        .unwrap();
    let written = audit_service::notify_on_audit_write_for_user(
        "user_service_default_headers_updated",
        &admin,
    );
    crate::turn_trace::scope(context, async {
        audit_service::log_async(
            state.db.clone(),
            Some(admin.clone()),
            "user_service_default_headers_updated".to_owned(),
            Some(json!({
                "user_service_id": &plat.service.id,
                "owner_user_id": &admin,
                "header_names": ["X-Parity-One"],
            })),
            None,
            None,
            None,
            None,
        );
    })
    .await;
    let old_id = written.await.unwrap();
    let mut hdr_old = state
        .db
        .collection::<Document>(AUDIT_LOGS)
        .find_one(doc! { "_id": old_id })
        .await
        .unwrap()
        .unwrap();
    for field in ["_id", "created_at", "seq", "prev_hash", "entry_hash"] {
        hdr_actual.remove(field);
        hdr_old.remove(field);
    }
    assert_eq!(
        hdr_actual, hdr_old,
        "user_service_default_headers_updated actor/payload parity"
    );

    // Verify `required::identifier_list` truncation + count + SHA-256 on > 8 KiB list.
    let oversized_names: Vec<String> = (0..60)
        .map(|i| format!("X-Header-{i:03}-{}", "a".repeat(200)))
        .collect();
    let intent: SecurityEffectIntent =
        crate::services::user_service_service::build_default_headers_audit_intent(
            &admin,
            &admin,
            &plat.service.id,
            &oversized_names,
        )
        .unwrap();
    let SecurityEffect::Audit { event } = intent.effect else {
        panic!("expected Audit effect");
    };
    let bytes = bson::to_vec(&event).unwrap().len();
    assert!(bytes < 16_384, "intent must stay below 16 KiB cap: {bytes}");
    let data = event.event_data.as_ref().unwrap();
    assert_eq!(data["header_names_count"], oversized_names.len());
    assert_eq!(data["header_names_truncated"], true);
    use sha2::Digest;
    assert_eq!(
        data["header_names_sha256"],
        hex::encode(sha2::Sha256::digest(oversized_names.join("\n").as_bytes()))
    );

    server.abort();
    cleanup(&state.db).await;
}

// ============================================================================
// 8. Command Budgets & Unchanged Read Hot Paths
// ============================================================================

#[tokio::test]
async fn catalog_and_platform_command_counts_and_hot_path_unchanged() {
    let (state, monitor, admin) = setup_db("audit_cmd_budgets").await;
    let catalog = seed_platform_catalog_service(&state, &admin, "budget-plat-svc").await;
    let user = seed_user(&state.db, false).await;

    // 8a. Hot read paths must NOT touch `security_effect_intents` or start transactions.
    monitor.lock().unwrap().reset();
    let entries = REQUEST
        .scope(
            (),
            catalog_service::list_catalog(&state.db, &state.encryption_keys, &user),
        )
        .await
        .unwrap();
    assert_eq!(entries.len(), 1);
    {
        let m = monitor.lock().unwrap();
        assert!(m.commit_write_concerns.is_empty());
        assert!(
            !m.commands.iter().any(|(_, coll)| coll == INTENTS),
            "catalog listing hot path must never touch security_effect_intents: {:?}",
            m.commands
        );
    }

    monitor.lock().unwrap().reset();
    let avail = REQUEST
        .scope(
            (),
            platform_key_service::available(&state.db, &catalog, &user),
        )
        .await
        .unwrap();
    assert!(avail);
    let grants = REQUEST
        .scope(
            (),
            platform_key_service::OwnerGrants::load(&state.db, &user),
        )
        .await
        .unwrap();
    assert!(grants.active_owner_ids().contains(&user));
    REQUEST
        .scope(
            (),
            platform_key_service::require(&state.db, &catalog, &user),
        )
        .await
        .unwrap();
    {
        let m = monitor.lock().unwrap();
        assert!(m.commit_write_concerns.is_empty());
        assert!(
            !m.commands.iter().any(|(_, coll)| coll == INTENTS),
            "platform-key ACL hot path must never touch security_effect_intents: {:?}",
            m.commands
        );
    }

    // 8b. Write-path command counts and majority commit assertions.
    let plat = create_platform_key(
        &state.db,
        &user,
        &user,
        &catalog.slug,
        "Budget Conn",
        None,
        false,
        None,
    )
    .await
    .unwrap();
    let actor = audit_service::AuditActor::from_auth_user(&test_auth_user(&user));

    // Active toggle: 1 majority tx (update + insert intent + commitTransaction).
    monitor.lock().unwrap().reset();
    REQUEST
        .scope(
            (),
            set_platform_connection_active_for_actor(
                &state.db,
                &user,
                &plat.service.id,
                false,
                Some(&actor),
            ),
        )
        .await
        .unwrap();
    assert_all_commits_majority(&monitor, 1);
    {
        let m = monitor.lock().unwrap();
        assert_eq!(m.commit_write_concerns.len(), 1);
        assert_eq!(
            m.commands
                .iter()
                .filter(|(cmd, coll)| cmd == "insert" && coll == INTENTS)
                .count(),
            1
        );
        // 1 pre-read find + 7 service_history::collection update_one cmds
        // + 1 insert security_effect_intents + 1 commitTransaction = 10 cmds
        assert_eq!(m.commands.len(), 10, "active toggle cmds: {:?}", m.commands);
    }
    sweep_twice_and_verify_chain(&state).await;

    // Multi-field cosmetics merge: 1 majority tx with 1 batched intent insert.
    let hdrs = Some(vec![DefaultRequestHeader {
        name: "X-Budget".into(),
        value: zeroize::Zeroizing::new("v".into()),
        overridable: false,
        sensitive: false,
    }]);
    monitor.lock().unwrap().reset();
    REQUEST
        .scope(
            (),
            update_platform_connection_cosmetics_for_actor(
                &state.db,
                &state.encryption_keys,
                &user,
                &user,
                &plat.service.id,
                Some("Budget Renamed"),
                None,
                Some(true),
                None,
                None,
                Some(&hdrs),
                Some(&actor),
            ),
        )
        .await
        .unwrap();
    assert_all_commits_majority(&monitor, 1);
    {
        let m = monitor.lock().unwrap();
        assert_eq!(m.commit_write_concerns.len(), 1);
        assert_eq!(
            m.commands
                .iter()
                .filter(|(cmd, coll)| cmd == "insert" && coll == INTENTS)
                .count(),
            1,
            "both intents must be batched in one insert command"
        );
    }
    sweep_twice_and_verify_chain(&state).await;

    // Catalog DELETE: 1 majority tx (fence + findAndModify + insert intent + commit) + 2 drain cmds
    // (1 empty find on user_service_connections + 1 $unset marker update).
    monitor.lock().unwrap().reset();
    let _ = Box::pin(REQUEST.scope(
        (),
        delete_service(
            State(state.clone()),
            test_auth_user(&admin),
            Path(catalog.id.clone()),
        ),
    ))
    .await
    .unwrap();
    assert_all_commits_majority(&monitor, 1);
    {
        let m = monitor.lock().unwrap();
        assert_eq!(m.commit_write_concerns.len(), 1);
        assert_eq!(
            m.commands
                .iter()
                .filter(|(cmd, coll)| cmd == "insert" && coll == INTENTS)
                .count(),
            1
        );
    }

    cleanup(&state.db).await;
}
