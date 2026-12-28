//! Real node lifecycle handlers, atomic `security_effect_intents` commit,
//! post-commit crash recovery, E11000 races, and read hot-path verification.

use std::{
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex},
};

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use bson::{Document, doc};
use chrono::{Duration, Utc};
use futures::{FutureExt, TryStreamExt};
use mongodb::event::{EventHandler, command::CommandEvent};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    AppState,
    errors::AppError,
    handlers::{admin_nodes, assistant_action_effects_nodes, devices, node_admin},
    models::{
        assistant_action_receipt::COLLECTION_NAME as RECEIPTS,
        assistant_settings::AccessMode,
        audit_log::COLLECTION_NAME as AUDIT,
        device_onboard_credential::{COLLECTION_NAME as ONBOARD, DeviceOnboardCredential},
        downstream_service::{COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService},
        machine_setup::Choices,
        node::{COLLECTION_NAME as NODES, Node, NodeConnectionOwner, NodeMetrics, NodeStatus},
        node_pending_credential::{
            COLLECTION_NAME as PENDING, CryptoBundle, FanOutNodeState, InjectionMethod,
            NodePendingCredential, RemoteCryptoState,
        },
        node_registration_token::COLLECTION_NAME as REG_TOKENS,
        node_service_binding::{COLLECTION_NAME as BINDINGS, NodeServiceBinding},
        org_membership::{COLLECTION_NAME as ORG_MEMBERSHIPS, OrgRole},
        security_effect_intent::COLLECTION_NAME as INTENTS,
        user::{COLLECTION_NAME as USERS, User, UserType},
        user_service::{COLLECTION_NAME as USER_SERVICES, UserService},
    },
    mw::auth::{AuthMethod, AuthUser},
    services::{
        assistant_account_tools::AccountTools,
        assistant_authority_tests::{chat_for_row, new_orchestrator},
        assistant_nyxagent, assistant_settings_service, audit_service, key_service,
        machine_setup_service,
        node_pending_credential_service::{self, CreateFanOutPendingCredentialInput},
        node_routing_service, node_service,
        nyxbot_watch_service::ReportProvenance,
        rci_audit_service::{self, RciAuditEventKind, RciAuditSubject},
        role_service, security_effect_service, security_readiness_service,
    },
    telemetry::context::TelemetryContext,
    test_utils::{
        connect_transaction_test_database, connect_transaction_test_database_with_command_handler,
        drop_test_database, test_app_state, test_auth_user, test_auto_connected_catalog_service,
        test_membership, test_user, test_user_service,
    },
};

tokio::task_local! {
    static REQUEST: ();
}

#[derive(Debug)]
struct ProcessStopped;

struct InterleavedWrite {
    command: &'static str,
    collection: &'static str,
    action: Box<dyn FnOnce() + Send>,
}

#[derive(Default)]
struct Monitor {
    commands: Vec<(String, String)>,
    transaction_commands: Vec<(String, String, Document, i64)>,
    commit_write_concerns: Vec<Option<String>>,
    stop_after_commit: bool,
    stop_on_ack: Option<i32>,
    before_write: Option<InterleavedWrite>,
}

struct Fixture {
    state: AppState,
    owner: String,
    org_id: String,
    org_member: String,
    admin: String,
    monitor: Arc<Mutex<Monitor>>,
    readiness_started: bool,
}

impl Fixture {
    async fn new(prefix: &str) -> Self {
        let monitor = Arc::new(Mutex::new(Monitor::default()));
        let seen = monitor.clone();
        let db = connect_transaction_test_database_with_command_handler(
            prefix,
            EventHandler::callback(move |event| {
                if REQUEST.try_with(|_| ()).is_err() {
                    return;
                }
                let mut m = seen.lock().unwrap();
                match event {
                    CommandEvent::Started(e) => {
                        let coll = e.command.get_str(&e.command_name).unwrap_or("").to_owned();
                        if e.command_name == "commitTransaction" {
                            let w = e
                                .command
                                .get_document("writeConcern")
                                .ok()
                                .and_then(|wc| wc.get_str("w").ok())
                                .map(str::to_owned);
                            assert_eq!(
                                w.as_deref(),
                                Some("majority"),
                                "commitTransaction must use WriteConcern::majority()"
                            );
                            m.commit_write_concerns.push(w);
                            if m.stop_after_commit {
                                m.stop_on_ack = Some(e.request_id);
                            }
                        }
                        if e.command.get_bool("autocommit") == Ok(false) {
                            m.transaction_commands.push((
                                e.command_name.clone(),
                                coll.clone(),
                                e.command.get_document("lsid").unwrap().clone(),
                                e.command.get_i64("txnNumber").unwrap(),
                            ));
                        }
                        let hook =
                            if m.before_write.as_ref().is_some_and(|h| {
                                h.command == e.command_name && h.collection == coll
                            }) {
                                m.before_write.take()
                            } else {
                                None
                            };
                        m.commands.push((e.command_name, coll));
                        drop(m);
                        if let Some(hook) = hook {
                            (hook.action)();
                        }
                    }
                    CommandEvent::Succeeded(e) if m.stop_on_ack == Some(e.request_id) => {
                        m.stop_on_ack = None;
                        m.stop_after_commit = false;
                        drop(m);
                        std::panic::resume_unwind(Box::new(ProcessStopped));
                    }
                    _ => {}
                }
            }),
        )
        .await;

        security_effect_service::ensure_indexes(&db).await.unwrap();
        role_service::seed_system_roles(&db).await.unwrap();
        let role_ids = role_service::get_platform_role_ids(&db).await.unwrap();

        let owner = Uuid::new_v4().to_string();
        let org_id = Uuid::new_v4().to_string();
        let org_member = Uuid::new_v4().to_string();
        let admin = Uuid::new_v4().to_string();

        let mut admin_user = test_user(&admin, UserType::Person);
        admin_user.role_ids.push(role_ids.admin);

        db.collection::<User>(USERS)
            .insert_many([
                test_user(&owner, UserType::Person),
                test_user(&org_id, UserType::Org),
                test_user(&org_member, UserType::Person),
                admin_user,
            ])
            .await
            .unwrap();

        db.collection(ORG_MEMBERSHIPS)
            .insert_many([
                test_membership(&org_id, &owner, OrgRole::Admin, None),
                test_membership(&org_id, &org_member, OrgRole::Member, None),
            ])
            .await
            .unwrap();

        Self {
            state: test_app_state(db),
            owner,
            org_id,
            org_member,
            admin,
            monitor,
            readiness_started: false,
        }
    }

    fn reset_monitor(&self) {
        let mut m = self.monitor.lock().unwrap();
        m.commands.clear();
        m.transaction_commands.clear();
        m.commit_write_concerns.clear();
        m.stop_after_commit = false;
        m.stop_on_ack = None;
        m.before_write = None;
    }

    fn auth(&self, user_id: &str) -> AuthUser {
        let mut auth = test_auth_user(user_id);
        auth.ip_address = Some("192.0.2.42".into());
        auth.user_agent = Some("NodeLifecycleAudit/1.0".into());
        auth.api_key_name = Some("Lifecycle Fixture Key".into());
        auth.api_key_id = Some(Uuid::new_v4().to_string());
        auth
    }

    async fn rows(&self, collection: &str) -> Vec<Document> {
        self.state
            .db
            .collection::<Document>(collection)
            .find(doc! {})
            .sort(doc! { "_id": 1 })
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap()
    }

    async fn reject_intents(&self) {
        self.state
            .db
            .run_command(doc! {
                "collMod": INTENTS,
                "validator": { "reject_fixture": { "$exists": true } }
            })
            .await
            .unwrap();
    }

    async fn clear_intents(&self) {
        self.state
            .db
            .collection::<Document>(INTENTS)
            .delete_many(doc! {})
            .await
            .unwrap();
    }

    async fn insert_node(
        &self,
        owner_id: &str,
        name: &str,
        owner: Option<NodeConnectionOwner>,
    ) -> Node {
        let now = Utc::now();
        let raw_token = format!("nyx_nauth_{}", Uuid::new_v4().simple());
        let raw_secret = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let node = Node {
            machine: None,
            machine_confirm: Default::default(),
            allow_single_user_saved_logins: false,
            id: Uuid::new_v4().to_string(),
            user_id: owner_id.to_string(),
            name: name.to_string(),
            status: if owner.is_some() {
                NodeStatus::Online
            } else {
                NodeStatus::Offline
            },
            auth_token_hash: crate::crypto::token::hash_token(&raw_token),
            signing_secret_encrypted: None,
            signing_secret_context_version: None,
            signing_secret_hash: crate::crypto::token::hash_token(&raw_secret),
            last_heartbeat_at: owner.as_ref().map(|_| now),
            connected_at: owner.as_ref().map(|_| now),
            metadata: None,
            metrics: NodeMetrics::default(),
            connection_owner: owner,
            is_active: true,
            created_at: now,
            updated_at: now,
        };
        self.state
            .db
            .collection::<Node>(NODES)
            .insert_one(&node)
            .await
            .unwrap();
        node
    }

    fn local_connection_owner(&self, remote_crypto: bool) -> NodeConnectionOwner {
        let now = Utc::now();
        NodeConnectionOwner {
            retirement_hash_v1: None,
            handover_pending: false,
            http_cancellation: true,
            http_signature_v2: true,
            proxy_upload_v1: false,
            instance_name: self.state.replica_identity.instance_name.clone(),
            generation_id: self.state.replica_identity.generation_id.clone(),
            connection_id: Uuid::new_v4().to_string(),
            internal_base_url: self.state.replica_identity.internal_base_url.clone(),
            claimed_at: now,
            renewed_at: now,
            expires_at: now + Duration::minutes(5),
            credential_ack_correlation: true,
            credential_target_update_v1: true,
            remote_credential_crypto_v1: remote_crypto,
            machine_execution_approval_v1: false,
            proxy_max_body_size: None,
            capabilities_resolved: true,
        }
    }

    fn unreachable_remote_connection_owner(&self) -> NodeConnectionOwner {
        let now = Utc::now();
        NodeConnectionOwner {
            retirement_hash_v1: None,
            handover_pending: false,
            http_cancellation: false,
            http_signature_v2: false,
            proxy_upload_v1: false,
            instance_name: "unreachable-peer-instance".into(),
            generation_id: Uuid::new_v4().to_string(),
            connection_id: Uuid::new_v4().to_string(),
            internal_base_url: "http://127.0.0.1:1".into(),
            claimed_at: now,
            renewed_at: now,
            expires_at: now + Duration::minutes(5),
            credential_ack_correlation: false,
            credential_target_update_v1: false,
            remote_credential_crypto_v1: false,
            machine_execution_approval_v1: false,
            proxy_max_body_size: None,
            capabilities_resolved: true,
        }
    }

    async fn insert_catalog_service(&self, slug: &str) -> DownstreamService {
        let mut svc = test_auto_connected_catalog_service();
        svc.slug = slug.to_string();
        svc.base_url = format!("https://{slug}.example.test");
        self.state
            .db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&svc)
            .await
            .unwrap();
        svc
    }

    async fn insert_binding(
        &self,
        owner_id: &str,
        node_id: &str,
        service_id: &str,
        is_active: bool,
    ) -> NodeServiceBinding {
        let now = Utc::now();
        let binding = NodeServiceBinding {
            id: Uuid::new_v4().to_string(),
            node_id: node_id.to_string(),
            user_id: owner_id.to_string(),
            service_id: service_id.to_string(),
            is_active,
            priority: 0,
            created_at: now,
            updated_at: now,
        };
        self.state
            .db
            .collection::<NodeServiceBinding>(BINDINGS)
            .insert_one(&binding)
            .await
            .unwrap();
        binding
    }

    async fn insert_pending(
        &self,
        owner_id: &str,
        actor_id: &str,
        node_id: &str,
        service_slug: &str,
        rci: bool,
    ) -> NodePendingCredential {
        let now = Utc::now();
        let pending = NodePendingCredential {
            unconfirmed_nodes: Vec::new(),
            unknown_delivery_nodes: Vec::new(),
            id: Uuid::new_v4().to_string(),
            node_id: node_id.to_string(),
            service_slug: service_slug.to_string(),
            injection_method: InjectionMethod::Header,
            field_name: "Authorization".to_string(),
            target_url: None,
            label: Some("Fixture credential".to_string()),
            created_by_user_id: actor_id.to_string(),
            owner_user_id: owner_id.to_string(),
            created_at: now,
            expires_at: now + Duration::hours(1),
            consumed_at: None,
            declined_at: None,
            crypto: rci.then(|| CryptoBundle {
                version: "v1".to_string(),
                node_pubkey: String::new(),
                admin_pubkey: None,
                nonce: None,
                ciphertext: None,
            }),
            remote_state: rci.then_some(RemoteCryptoState::PubkeyAwaiting),
            ciphertext_queued_at: None,
            ciphertext_expires_at: None,
            is_active: true,
            fan_out_nodes: Vec::new(),
            fan_out_revision: 0,
        };
        self.state
            .db
            .collection::<NodePendingCredential>(PENDING)
            .insert_one(&pending)
            .await
            .unwrap();
        pending
    }

    async fn insert_onboard(
        &self,
        owner_id: &str,
        used: bool,
        expired: bool,
    ) -> DeviceOnboardCredential {
        let now = Utc::now();
        let cred = DeviceOnboardCredential {
            id: Uuid::new_v4().to_string(),
            owner_user_id: owner_id.to_string(),
            bootstrap_token_hash: crate::crypto::token::hash_token(&Uuid::new_v4().to_string()),
            label: "Fixture Device".to_string(),
            default_service_ids: Vec::new(),
            allow_auto_connected_services: false,
            used,
            redeemed_api_key_id: None,
            redeemed_node_id: None,
            redeemed_refresh_token_hash: None,
            created_at: now - Duration::minutes(20),
            expires_at: if expired {
                now - Duration::minutes(5)
            } else {
                now + Duration::minutes(15)
            },
        };
        self.state
            .db
            .collection::<DeviceOnboardCredential>(ONBOARD)
            .insert_one(&cred)
            .await
            .unwrap();
        cred
    }

    async fn drop(self) {
        if self.readiness_started {
            security_readiness_service::stop_test_replica(&self.state.db).await;
        }
        drop_test_database(&self.state.db).await;
    }
}

async fn relay_twice(f: &Fixture, intent: &Document, event_type: &str) -> Document {
    let db = &f.state.db;
    security_effect_service::sweep(db, &f.state.encryption_keys)
        .await
        .unwrap();
    db.collection::<Document>(INTENTS)
        .insert_one(intent)
        .await
        .unwrap();
    security_effect_service::sweep(db, &f.state.encryption_keys)
        .await
        .unwrap();
    assert!(
        f.rows(INTENTS).await.is_empty(),
        "intent queue must drain after duplicate relay"
    );
    let rows: Vec<Document> = db
        .collection(AUDIT)
        .find(doc! { "event_type": event_type })
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    let [actual]: [Document; 1] = rows.try_into().unwrap_or_else(|v: Vec<Document>| {
        panic!("expected 1 {event_type} audit row, got {}", v.len())
    });
    assert_eq!(actual.get_str("_id"), intent.get_str("_id"));
    assert!(actual.get_i64("seq").unwrap() > 0);
    assert!(actual.get_str("entry_hash").is_ok());
    actual
}

async fn assert_event_parity(
    f: &Fixture,
    mut actual: Document,
    auth: &AuthUser,
    context: Option<crate::turn_trace::TurnContext>,
    event_type: &'static str,
    expected_data: Value,
) {
    let db = &f.state.db;
    let user_id = auth.user_id.to_string();
    let written = audit_service::notify_on_audit_write_for_user(event_type, &user_id);
    crate::turn_trace::scope(context, async {
        audit_service::log_for_user(db.clone(), auth, event_type, Some(expected_data));
    })
    .await;
    let mut baseline = db
        .collection::<Document>(AUDIT)
        .find_one(doc! { "_id": written.await.unwrap() })
        .await
        .unwrap()
        .unwrap();
    for key in ["_id", "created_at", "seq", "prev_hash", "entry_hash"] {
        actual.remove(key);
        baseline.remove(key);
    }
    assert_eq!(
        actual, baseline,
        "field-by-field parity mismatch for {event_type}"
    );
}

async fn assert_rci_cancel_parity(
    f: &Fixture,
    mut actual: Document,
    auth: &AuthUser,
    context: Option<crate::turn_trace::TurnContext>,
    subject: &RciAuditSubject,
) {
    let db = &f.state.db;
    let user_id = auth.user_id.to_string();
    let event_type = RciAuditEventKind::Canceled.event_type();
    let written = audit_service::notify_on_audit_write_for_user(event_type, &user_id);
    crate::turn_trace::scope(context, async {
        rci_audit_service::log_rci_for_user(db.clone(), auth, subject, RciAuditEventKind::Canceled);
    })
    .await;
    let mut baseline = db
        .collection::<Document>(AUDIT)
        .find_one(doc! { "_id": written.await.unwrap() })
        .await
        .unwrap()
        .unwrap();
    assert!(
        actual
            .get_document("event_data")
            .unwrap()
            .get_str("event_at")
            .is_ok(),
        "RCI audit event must carry event_at"
    );
    actual
        .get_document_mut("event_data")
        .unwrap()
        .remove("event_at");
    baseline
        .get_document_mut("event_data")
        .unwrap()
        .remove("event_at");
    for key in ["_id", "created_at", "seq", "prev_hash", "entry_hash"] {
        actual.remove(key);
        baseline.remove(key);
    }
    assert_eq!(actual, baseline, "RCI cancel parity mismatch");
}

async fn run_death_at_commit<F, T>(
    f: &Fixture,
    context: Option<crate::turn_trace::TurnContext>,
    fut: F,
) where
    F: std::future::Future<Output = T>,
{
    f.reset_monitor();
    f.monitor.lock().unwrap().stop_after_commit = true;
    let stopped = AssertUnwindSafe(REQUEST.scope((), crate::turn_trace::scope(context, fut)))
        .catch_unwind()
        .await;
    assert!(
        stopped
            .err()
            .is_some_and(|payload| payload.is::<ProcessStopped>()),
        "handler must stop immediately after majority commitTransaction ACK"
    );
}

fn interleave_insert(
    f: &Fixture,
    other: &mongodb::Database,
    command: &'static str,
    collection: &'static str,
    row: Document,
) {
    let target = other
        .client()
        .database(f.state.db.name())
        .collection::<Document>(collection);
    f.monitor.lock().unwrap().before_write = Some(InterleavedWrite {
        command,
        collection,
        action: Box::new(move || {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    target.insert_one(row).await.unwrap();
                });
            });
        }),
    });
}

async fn prepare_nyxbot_chat(f: &mut Fixture) -> AuthUser {
    security_readiness_service::ready_test_replica(&f.state.db).await;
    f.readiness_started = true;
    assistant_nyxagent::ensure_indexes(&f.state.db)
        .await
        .unwrap();
    let conversation = new_orchestrator(&f.state, &f.owner, "Manage nodes").await;
    let key = key_service::get_api_key(&f.state.db, &f.owner, &conversation.credential_api_key_id)
        .await
        .unwrap();
    let mut auth = f.auth(&f.owner);
    auth.auth_method = AuthMethod::ApiKey;
    auth.api_key_id = Some(key.id);
    auth.api_key_name = Some(key.name);
    auth.assistant_chat = Some(Arc::new(
        chat_for_row(&f.state, &f.owner, &conversation).await,
    ));
    assistant_settings_service::update(
        &f.state.db,
        &f.owner,
        assistant_settings_service::Update {
            access_mode: Some(AccessMode::Autopilot),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    auth
}

fn account_tools(state: &AppState) -> AccountTools<'_> {
    AccountTools {
        db: &state.db,
        keys: &state.encryption_keys,
        http: &state.http_client,
        config: &state.config,
        jwt_keys: &state.jwt_keys,
        token_exchange_cache: &state.token_exchange_cache,
        node_dispatch: &state.node_dispatch,
    }
}

#[tokio::test]
async fn human_node_admin_death_replay_and_parity() {
    // 1. create_registration_token (personal + org-admin)
    for is_org in [false, true] {
        let f = Fixture::new("nl_audit_reg_tok").await;
        let auth = f.auth(&f.owner);
        let ctx = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
        let target_owner = is_org.then(|| f.org_id.clone());
        run_death_at_commit(
            &f,
            ctx,
            node_admin::create_registration_token(
                State(f.state.clone()),
                auth.clone(),
                crate::handlers::creation::Creation::unkeyed(
                    node_admin::CreateRegistrationTokenRequest {
                        name: "edge-node".into(),
                        owner_user_id: target_owner,
                    },
                ),
            ),
        )
        .await;
        let tokens = f.rows(REG_TOKENS).await;
        assert_eq!(tokens.len(), 1);
        let token_id = tokens[0].get_str("_id").unwrap().to_owned();
        assert!(f.rows(AUDIT).await.is_empty());
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual = relay_twice(&f, &intents[0], "node_registration_token_created").await;
        let mut expected = json!({ "token_id": token_id, "name": "edge-node" });
        if is_org {
            expected["owner_user_id"] = json!(f.org_id);
        }
        assert_event_parity(
            &f,
            actual,
            &auth,
            ctx,
            "node_registration_token_created",
            expected,
        )
        .await;
        f.drop().await;
    }

    // 2. rotate_token (personal + org-admin)
    for is_org in [false, true] {
        let f = Fixture::new("nl_audit_rotate").await;
        let auth = f.auth(&f.owner);
        let owner_id = if is_org { &f.org_id } else { &f.owner };
        let node = f.insert_node(owner_id, "rot-node", None).await;
        let orig_hash = node.auth_token_hash.clone();
        let ctx = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
        run_death_at_commit(
            &f,
            ctx,
            node_admin::rotate_token(State(f.state.clone()), auth.clone(), Path(node.id.clone())),
        )
        .await;
        let stored = &f.rows(NODES).await[0];
        assert_ne!(stored.get_str("auth_token_hash").unwrap(), orig_hash);
        assert_eq!(stored.get_i64("access_revision"), Ok(1));
        assert!(f.rows(AUDIT).await.is_empty());
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual = relay_twice(&f, &intents[0], "node_token_rotated").await;
        let mut expected = json!({ "node_id": node.id });
        if is_org {
            expected["owner_user_id"] = json!(f.org_id);
        }
        assert_event_parity(&f, actual, &auth, ctx, "node_token_rotated", expected).await;
        f.drop().await;
    }

    // 3. delete_node (personal + org-admin)
    for is_org in [false, true] {
        let f = Fixture::new("nl_audit_delete").await;
        let auth = f.auth(&f.owner);
        let owner_id = if is_org { &f.org_id } else { &f.owner };
        let node = f.insert_node(owner_id, "del-node", None).await;
        let ctx = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
        run_death_at_commit(
            &f,
            ctx,
            node_admin::delete_node(
                State(f.state.clone()),
                auth.clone(),
                TelemetryContext::default(),
                Path(node.id.clone()),
            ),
        )
        .await;
        assert_eq!(f.rows(NODES).await[0].get_bool("is_active"), Ok(false));
        assert!(f.rows(AUDIT).await.is_empty());
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual = relay_twice(&f, &intents[0], "node_deleted").await;
        let mut expected = json!({ "node_id": node.id });
        if is_org {
            expected["owner_user_id"] = json!(f.org_id);
        }
        assert_event_parity(&f, actual, &auth, ctx, "node_deleted", expected).await;
        f.drop().await;
    }

    // 4. transfer_node (personal -> org with binding + pending cred + user_service)
    {
        let f = Fixture::new("nl_audit_transfer").await;
        let auth = f.auth(&f.owner);
        let node = f.insert_node(&f.owner, "xfer-node", None).await;
        let svc = f.insert_catalog_service("xfer-svc").await;
        f.insert_binding(&f.owner, &node.id, &svc.id, true).await;
        f.insert_pending(&f.owner, &f.owner, &node.id, "xfer-slug", false)
            .await;
        let mut us = test_user_service(
            &Uuid::new_v4().to_string(),
            &f.owner,
            "xfer-us",
            "ep-1",
            Some(&svc.id),
            None,
        );
        us.node_id = Some(node.id.clone());
        f.state
            .db
            .collection::<UserService>(USER_SERVICES)
            .insert_one(&us)
            .await
            .unwrap();

        let ctx = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
        run_death_at_commit(
            &f,
            ctx,
            node_admin::transfer_node(
                State(f.state.clone()),
                auth.clone(),
                Path(node.id.clone()),
                Json(node_admin::TransferNodeRequest {
                    new_owner_user_id: f.org_id.clone(),
                }),
            ),
        )
        .await;
        assert_eq!(
            f.rows(NODES).await[0].get_str("user_id"),
            Ok(f.org_id.as_str())
        );
        assert_eq!(f.rows(BINDINGS).await[0].get_bool("is_active"), Ok(false));
        assert_eq!(f.rows(PENDING).await[0].get_bool("is_active"), Ok(false));
        assert!(f.rows(USER_SERVICES).await[0].get("node_id").is_none());
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual = relay_twice(&f, &intents[0], "node_transferred").await;
        assert_event_parity(
            &f,
            actual,
            &auth,
            ctx,
            "node_transferred",
            json!({
                "actor_user_id": f.owner,
                "node_id": node.id,
                "previous_owner_user_id": f.owner,
                "new_owner_user_id": f.org_id,
                "owner_user_id": f.org_id,
                "deactivated_bindings_count": 1,
                "cleared_user_service_count": 1,
                "deactivated_pending_credentials_count": 1,
            }),
        )
        .await;
        f.drop().await;
    }

    // 5. push_pending_credential
    {
        let f = Fixture::new("nl_audit_push_cred").await;
        let auth = f.auth(&f.owner);
        let node = f.insert_node(&f.org_id, "push-node", None).await;
        let ctx = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
        run_death_at_commit(
            &f,
            ctx,
            node_admin::push_pending_credential(
                State(f.state.clone()),
                auth.clone(),
                Path(node.id.clone()),
                Json(node_admin::PushPendingCredentialRequest {
                    service_slug: "push-svc".into(),
                    injection_method: InjectionMethod::Header,
                    field_name: "X-Api-Key".into(),
                    target_url: None,
                    label: Some("Test".into()),
                    remote_crypto: Some(false),
                }),
            ),
        )
        .await;
        assert_eq!(f.rows(PENDING).await.len(), 1);
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual = relay_twice(&f, &intents[0], "node_credential_push_created").await;
        assert_event_parity(
            &f,
            actual,
            &auth,
            ctx,
            "node_credential_push_created",
            json!({
                "node_id": node.id,
                "service_slug": "push-svc",
                "injection_method": "header",
                "owner_user_id": f.org_id,
            }),
        )
        .await;
        f.drop().await;
    }

    // 6. cancel_pending_credential (non-RCI AND RCI branches)
    for rci in [false, true] {
        let f = Fixture::new("nl_audit_cancel_cred").await;
        let auth = f.auth(&f.owner);
        let node = f.insert_node(&f.org_id, "cancel-node", None).await;
        let pending = f
            .insert_pending(&f.org_id, &f.owner, &node.id, "cancel-svc", rci)
            .await;
        let ctx = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
        run_death_at_commit(
            &f,
            ctx,
            node_admin::cancel_pending_credential(
                State(f.state.clone()),
                auth.clone(),
                Path((node.id.clone(), pending.id.clone())),
            ),
        )
        .await;
        assert_eq!(f.rows(PENDING).await[0].get_bool("is_active"), Ok(false));
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        if rci {
            let stored_pending: NodePendingCredential = f
                .state
                .db
                .collection(PENDING)
                .find_one(doc! { "_id": &pending.id })
                .await
                .unwrap()
                .unwrap();
            let actual = relay_twice(&f, &intents[0], "node_credential_rci_canceled").await;
            let subject = RciAuditSubject::from_pending(&stored_pending);
            assert_rci_cancel_parity(&f, actual, &auth, ctx, &subject).await;
        } else {
            let actual = relay_twice(&f, &intents[0], "node_credential_push_canceled").await;
            assert_event_parity(
                &f,
                actual,
                &auth,
                ctx,
                "node_credential_push_canceled",
                json!({
                    "node_id": node.id,
                    "pending_credential_id": pending.id,
                    "service_slug": "cancel-svc",
                    "owner_user_id": f.org_id,
                }),
            )
            .await;
        }
        f.drop().await;
    }

    // 7. create_binding, update_binding (priority: Some), delete_binding (org-admin)
    {
        let f = Fixture::new("nl_audit_bindings").await;
        let auth = f.auth(&f.owner);
        let node = f.insert_node(&f.org_id, "bind-node", None).await;
        let svc = f.insert_catalog_service("bind-svc").await;
        let ctx = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());

        run_death_at_commit(
            &f,
            ctx,
            node_admin::create_binding(
                State(f.state.clone()),
                auth.clone(),
                Path(node.id.clone()),
                Json(node_admin::CreateBindingRequest {
                    service_id: svc.id.clone(),
                }),
            ),
        )
        .await;
        let bindings = f.rows(BINDINGS).await;
        assert_eq!(bindings.len(), 1);
        let binding_id = bindings[0].get_str("_id").unwrap().to_owned();
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual = relay_twice(&f, &intents[0], "node_binding_created").await;
        assert_event_parity(
            &f,
            actual,
            &auth,
            ctx,
            "node_binding_created",
            json!({
                "binding_id": binding_id,
                "node_id": node.id,
                "service_id": svc.id,
                "owner_user_id": f.org_id,
            }),
        )
        .await;

        run_death_at_commit(
            &f,
            ctx,
            node_admin::update_binding(
                State(f.state.clone()),
                auth.clone(),
                Path((node.id.clone(), binding_id.clone())),
                Json(node_admin::UpdateBindingRequest { priority: Some(7) }),
            ),
        )
        .await;
        assert_eq!(f.rows(BINDINGS).await[0].get_i32("priority"), Ok(7));
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual = relay_twice(&f, &intents[0], "node_binding_updated").await;
        assert_event_parity(
            &f,
            actual,
            &auth,
            ctx,
            "node_binding_updated",
            json!({
                "binding_id": binding_id,
                "node_id": node.id,
                "priority": 7,
                "owner_user_id": f.org_id,
            }),
        )
        .await;

        run_death_at_commit(
            &f,
            ctx,
            node_admin::delete_binding(
                State(f.state.clone()),
                auth.clone(),
                Path((node.id.clone(), binding_id.clone())),
            ),
        )
        .await;
        assert_eq!(f.rows(BINDINGS).await[0].get_bool("is_active"), Ok(false));
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual = relay_twice(&f, &intents[0], "node_binding_deleted").await;
        assert_event_parity(
            &f,
            actual,
            &auth,
            ctx,
            "node_binding_deleted",
            json!({
                "binding_id": binding_id,
                "node_id": node.id,
                "owner_user_id": f.org_id,
            }),
        )
        .await;
        f.drop().await;
    }
}

#[tokio::test]
async fn admin_and_device_death_replay_and_parity() {
    // 1. admin_disconnect_node (connected node): death + replay + parity + no redundant set_node_status
    {
        let f = Fixture::new("nl_audit_adm_disc").await;
        let admin_auth = f.auth(&f.admin);
        let owner = f.local_connection_owner(false);
        let node = f.insert_node(&f.owner, "adm-disc-node", Some(owner)).await;
        let ctx = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
        run_death_at_commit(
            &f,
            ctx,
            admin_nodes::admin_disconnect_node(
                State(f.state.clone()),
                admin_auth.clone(),
                TelemetryContext::default(),
                Path(node.id.clone()),
            ),
        )
        .await;
        let stored = &f.rows(NODES).await[0];
        assert_eq!(stored.get_str("status"), Ok("offline"));
        assert!(stored.get("connection_owner").is_none());
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual = relay_twice(&f, &intents[0], "admin_node_disconnected").await;
        assert_event_parity(
            &f,
            actual,
            &admin_auth,
            ctx,
            "admin_node_disconnected",
            json!({ "node_id": node.id }),
        )
        .await;

        // Reconnect and verify full handler path performs NO extra set_node_status write after commit.
        let owner2 = f.local_connection_owner(false);
        f.state
            .db
            .collection::<Document>(NODES)
            .update_one(
                doc! { "_id": &node.id },
                doc! { "$set": { "status": "online", "connection_owner": bson::to_bson(&owner2).unwrap() } },
            )
            .await
            .unwrap();
        f.clear_intents().await;
        f.reset_monitor();
        let resp = REQUEST
            .scope(
                (),
                admin_nodes::admin_disconnect_node(
                    State(f.state.clone()),
                    admin_auth,
                    TelemetryContext::default(),
                    Path(node.id.clone()),
                ),
            )
            .await
            .unwrap()
            .into_response();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        let commands = f.monitor.lock().unwrap().commands.clone();
        let commit_idx = commands
            .iter()
            .position(|(cmd, _)| cmd == "commitTransaction")
            .unwrap();
        assert!(
            !commands[commit_idx + 1..]
                .iter()
                .any(|(cmd, coll)| cmd == "update" && coll == NODES),
            "admin_disconnect_node must not repeat set_node_status after commit: {commands:?}"
        );
        f.drop().await;
    }

    // 2. admin_delete_node: full owner-delete cleanup in one majority tx + intent
    {
        let f = Fixture::new("nl_audit_adm_del").await;
        let admin_auth = f.auth(&f.admin);
        let node = f.insert_node(&f.owner, "adm-del-node", None).await;
        f.state
            .db
            .collection::<Document>(NODES)
            .update_one(
                doc! { "_id": &node.id },
                doc! { "$set": { "state_version": 3_i64 } },
            )
            .await
            .unwrap();
        let svc1 = f.insert_catalog_service("adm-del-s1").await;
        let svc2 = f.insert_catalog_service("adm-del-s2").await;
        let active_binding = f.insert_binding(&f.owner, &node.id, &svc1.id, true).await;
        let inactive_binding = f.insert_binding(&f.owner, &node.id, &svc2.id, false).await;
        let inactive_updated_at = f
            .state
            .db
            .collection::<Document>(BINDINGS)
            .find_one(doc! { "_id": &inactive_binding.id })
            .await
            .unwrap()
            .unwrap()
            .get_datetime("updated_at")
            .unwrap()
            .to_owned();

        // Single-node pending credential + fan-out pending credential referencing this node
        f.insert_pending(&f.owner, &f.owner, &node.id, "single-slug", false)
            .await;
        let mut fanout = f
            .insert_pending(
                &f.owner,
                &f.owner,
                "other-primary-node",
                "fanout-slug",
                true,
            )
            .await;
        fanout.fan_out_nodes.push(FanOutNodeState {
            node_id: node.id.clone(),
            generation: 1,
            crypto: CryptoBundle {
                version: "v1".into(),
                node_pubkey: String::new(),
                admin_pubkey: None,
                nonce: None,
                ciphertext: None,
            },
            remote_state: Some(RemoteCryptoState::PubkeyAwaiting),
            decrypt_outcome: None,
            error_code: None,
            error_kind: None,
            pubkey_posted_at: None,
            ciphertext_queued_at: None,
            ciphertext_expires_at: None,
            consumed_at: None,
            declined_at: None,
            updated_at: Utc::now(),
        });
        f.state
            .db
            .collection::<NodePendingCredential>(PENDING)
            .replace_one(doc! { "_id": &fanout.id }, &fanout)
            .await
            .unwrap();

        let mut us = test_user_service(
            &Uuid::new_v4().to_string(),
            &f.owner,
            "adm-del-us",
            "ep-adm",
            Some(&svc1.id),
            None,
        );
        us.node_id = Some(node.id.clone());
        f.state
            .db
            .collection::<UserService>(USER_SERVICES)
            .insert_one(&us)
            .await
            .unwrap();

        let ctx = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
        run_death_at_commit(
            &f,
            ctx,
            admin_nodes::admin_delete_node(
                State(f.state.clone()),
                admin_auth.clone(),
                TelemetryContext::default(),
                Path(node.id.clone()),
            ),
        )
        .await;

        let stored_node = &f.rows(NODES).await[0];
        assert_eq!(stored_node.get_bool("is_active"), Ok(false));
        assert_eq!(stored_node.get_str("status"), Ok("offline"));
        assert_eq!(stored_node.get_i64("state_version"), Ok(4));

        let active_after = f
            .state
            .db
            .collection::<Document>(BINDINGS)
            .find_one(doc! { "_id": &active_binding.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(active_after.get_bool("is_active"), Ok(false));

        let inactive_after = f
            .state
            .db
            .collection::<Document>(BINDINGS)
            .find_one(doc! { "_id": &inactive_binding.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            inactive_after.get_datetime("updated_at").unwrap(),
            &inactive_updated_at,
            "already-inactive binding must not be touched by admin_delete_node"
        );

        assert!(
            f.rows(PENDING).await.is_empty(),
            "both single and fan-out pending credentials must be removed"
        );
        assert!(
            f.rows(USER_SERVICES).await[0].get("node_id").is_none(),
            "user_services.node_id must be unset"
        );

        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual = relay_twice(&f, &intents[0], "admin_node_deleted").await;
        assert_event_parity(
            &f,
            actual,
            &admin_auth,
            ctx,
            "admin_node_deleted",
            json!({ "node_id": node.id }),
        )
        .await;
        f.drop().await;
    }

    // 3. devices::onboard_device (personal + org) and devices::revoke_onboard_device
    for is_org in [false, true] {
        let f = Fixture::new("nl_audit_dev_onboard").await;
        let auth = f.auth(&f.owner);
        let ctx = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
        let org_id = is_org.then(|| f.org_id.clone());
        run_death_at_commit(
            &f,
            ctx,
            devices::onboard_device(
                State(f.state.clone()),
                auth.clone(),
                Json(devices::OnboardDeviceRequest {
                    org_id: org_id.clone(),
                    label: "Lab Sensor".into(),
                    default_services: None,
                    allow_auto_connected_services: false,
                }),
            ),
        )
        .await;
        let rows = f.rows(ONBOARD).await;
        assert_eq!(rows.len(), 1);
        let bootstrap_id = rows[0].get_str("_id").unwrap().to_owned();
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual = relay_twice(&f, &intents[0], "device_onboard_created").await;
        let expected_expires = actual
            .get_document("event_data")
            .unwrap()
            .get_str("expires_at")
            .unwrap()
            .to_owned();
        let stored_expires = rows[0].get_datetime("expires_at").unwrap().to_chrono();
        let parsed_expires = chrono::DateTime::parse_from_rfc3339(&expected_expires)
            .unwrap()
            .with_timezone(&Utc);
        assert!(
            (parsed_expires - stored_expires).num_milliseconds().abs() < 1000,
            "device_onboard_created expires_at must match stored bootstrap expiry"
        );
        assert_event_parity(
            &f,
            actual,
            &auth,
            ctx,
            "device_onboard_created",
            json!({
                "bootstrap_id": bootstrap_id,
                "label": "Lab Sensor",
                "org_id": org_id,
                "expires_at": expected_expires,
            }),
        )
        .await;

        // Now revoke that bootstrap credential and verify death + replay + parity.
        run_death_at_commit(
            &f,
            ctx,
            devices::revoke_onboard_device(
                State(f.state.clone()),
                auth.clone(),
                Path(bootstrap_id.clone()),
            ),
        )
        .await;
        assert!(f.rows(ONBOARD).await.is_empty());
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual = relay_twice(&f, &intents[0], "device_onboard_revoked").await;
        assert_event_parity(
            &f,
            actual,
            &auth,
            ctx,
            "device_onboard_revoked",
            json!({ "bootstrap_id": bootstrap_id }),
        )
        .await;
        f.drop().await;
    }
}

#[tokio::test]
async fn assistant_action_effects_death_replay_receipt_recovery_and_parity() {
    // 1. register_node_token
    {
        let f = Fixture::new("nl_asst_reg").await;
        let auth = f.auth(&f.owner);
        let ctx = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
        let req_id = Uuid::new_v4().to_string();
        run_death_at_commit(
            &f,
            ctx,
            assistant_action_effects_nodes::register_node_token(
                State(f.state.clone()),
                auth.clone(),
                Json(assistant_action_effects_nodes::RegisterNodeTokenRequest {
                    action_request_id: req_id.clone(),
                    name: "asst-reg-node".into(),
                    target_org_id: Some(f.org_id.clone()),
                }),
            ),
        )
        .await;
        assert_eq!(f.rows(REG_TOKENS).await.len(), 1);
        assert_eq!(f.rows(RECEIPTS).await[0].get_str("status"), Ok("pending"));
        assert_eq!(f.rows(INTENTS).await.len(), 1);

        // Retry with same action_request_id -> recovers pending receipt without second mutation/intent.
        let Json(replayed) = assistant_action_effects_nodes::register_node_token(
            State(f.state.clone()),
            auth.clone(),
            Json(assistant_action_effects_nodes::RegisterNodeTokenRequest {
                action_request_id: req_id,
                name: "asst-reg-node".into(),
                target_org_id: Some(f.org_id.clone()),
            }),
        )
        .await
        .unwrap();
        assert!(replayed.replayed);
        assert_eq!(f.rows(RECEIPTS).await[0].get_str("status"), Ok("completed"));
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual =
            relay_twice(&f, &intents[0], "assistant_node_registration_token_created").await;
        assert_event_parity(
            &f,
            actual,
            &auth,
            ctx,
            "assistant_node_registration_token_created",
            json!({
                "node_id": replayed.resource.node_id,
                "owner_user_id": f.org_id,
            }),
        )
        .await;
        f.drop().await;
    }

    // 2. rotate_node_token
    {
        let f = Fixture::new("nl_asst_rot").await;
        let auth = f.auth(&f.owner);
        let node = f.insert_node(&f.owner, "asst-rot-node", None).await;
        let ctx = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
        let req_id = Uuid::new_v4().to_string();
        run_death_at_commit(
            &f,
            ctx,
            assistant_action_effects_nodes::rotate_node_token(
                State(f.state.clone()),
                auth.clone(),
                Json(assistant_action_effects_nodes::NodeIdentityRequest {
                    action_request_id: req_id.clone(),
                    node_id: node.id.clone(),
                }),
            ),
        )
        .await;
        assert_eq!(f.rows(NODES).await[0].get_i64("access_revision"), Ok(1));
        assert_eq!(f.rows(RECEIPTS).await[0].get_str("status"), Ok("pending"));
        assert_eq!(f.rows(INTENTS).await.len(), 1);

        let Json(replayed) = assistant_action_effects_nodes::rotate_node_token(
            State(f.state.clone()),
            auth.clone(),
            Json(assistant_action_effects_nodes::NodeIdentityRequest {
                action_request_id: req_id,
                node_id: node.id.clone(),
            }),
        )
        .await
        .unwrap();
        assert!(replayed.replayed);
        assert_eq!(f.rows(RECEIPTS).await[0].get_str("status"), Ok("completed"));
        assert_eq!(f.rows(NODES).await[0].get_i64("access_revision"), Ok(1));
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual = relay_twice(&f, &intents[0], "assistant_node_token_rotated").await;
        assert_event_parity(
            &f,
            actual,
            &auth,
            ctx,
            "assistant_node_token_rotated",
            json!({ "node_id": node.id }),
        )
        .await;
        f.drop().await;
    }

    // 3. delete_node
    {
        let f = Fixture::new("nl_asst_del").await;
        let auth = f.auth(&f.owner);
        let node = f.insert_node(&f.owner, "asst-del-node", None).await;
        let ctx = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
        let req_id = Uuid::new_v4().to_string();
        run_death_at_commit(
            &f,
            ctx,
            assistant_action_effects_nodes::delete_node(
                State(f.state.clone()),
                auth.clone(),
                Json(assistant_action_effects_nodes::DeleteNodeRequest {
                    action_request_id: req_id.clone(),
                    node_id: node.id.clone(),
                    expected_state_version: 1,
                }),
            ),
        )
        .await;
        assert_eq!(f.rows(NODES).await[0].get_bool("is_active"), Ok(false));
        assert_eq!(f.rows(RECEIPTS).await[0].get_str("status"), Ok("pending"));
        assert_eq!(f.rows(INTENTS).await.len(), 1);

        let Json(replayed) = assistant_action_effects_nodes::delete_node(
            State(f.state.clone()),
            auth.clone(),
            Json(assistant_action_effects_nodes::DeleteNodeRequest {
                action_request_id: req_id,
                node_id: node.id.clone(),
                expected_state_version: 1,
            }),
        )
        .await
        .unwrap();
        assert!(replayed.replayed);
        assert_eq!(f.rows(RECEIPTS).await[0].get_str("status"), Ok("completed"));
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual = relay_twice(&f, &intents[0], "assistant_node_deleted").await;
        assert_event_parity(
            &f,
            actual,
            &auth,
            ctx,
            "assistant_node_deleted",
            json!({ "node_id": node.id }),
        )
        .await;
        f.drop().await;
    }

    // 4. transfer_node
    {
        let f = Fixture::new("nl_asst_xfer").await;
        let auth = f.auth(&f.owner);
        let node = f.insert_node(&f.owner, "asst-xfer-node", None).await;
        let ctx = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
        let req_id = Uuid::new_v4().to_string();
        run_death_at_commit(
            &f,
            ctx,
            assistant_action_effects_nodes::transfer_node(
                State(f.state.clone()),
                auth.clone(),
                Json(assistant_action_effects_nodes::TransferNodeRequest {
                    action_request_id: req_id.clone(),
                    node_id: node.id.clone(),
                    new_owner_user_id: f.org_id.clone(),
                    expected_state_version: 1,
                }),
            ),
        )
        .await;
        assert_eq!(
            f.rows(NODES).await[0].get_str("user_id"),
            Ok(f.org_id.as_str())
        );
        assert_eq!(f.rows(RECEIPTS).await[0].get_str("status"), Ok("pending"));
        assert_eq!(f.rows(INTENTS).await.len(), 1);

        let Json(replayed) = assistant_action_effects_nodes::transfer_node(
            State(f.state.clone()),
            auth.clone(),
            Json(assistant_action_effects_nodes::TransferNodeRequest {
                action_request_id: req_id,
                node_id: node.id.clone(),
                new_owner_user_id: f.org_id.clone(),
                expected_state_version: 1,
            }),
        )
        .await
        .unwrap();
        assert!(replayed.replayed);
        assert_eq!(f.rows(RECEIPTS).await[0].get_str("status"), Ok("completed"));
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual = relay_twice(&f, &intents[0], "assistant_node_transferred").await;
        assert_event_parity(
            &f,
            actual,
            &auth,
            ctx,
            "assistant_node_transferred",
            json!({
                "node_id": node.id,
                "new_owner_user_id": f.org_id,
            }),
        )
        .await;
        f.drop().await;
    }

    // 5 & 6. inject_node_credential AND push_pending_credential
    for (inject, expected_action) in [
        (true, "node.inject_credential"),
        (false, "pending_credential.push"),
    ] {
        let f = Fixture::new("nl_asst_push").await;
        let auth = f.auth(&f.owner);
        let owner = inject.then(|| f.local_connection_owner(true));
        let node = f.insert_node(&f.owner, "asst-push-node", owner).await;
        let ctx = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
        let req_id = Uuid::new_v4().to_string();
        let make_req = || assistant_action_effects_nodes::PushCredentialRequest {
            action_request_id: req_id.clone(),
            node_id: node.id.clone(),
            service_slug: "asst-svc".into(),
            injection_method: InjectionMethod::Header,
            field_name: "Authorization".into(),
            target_url: None,
            label: Some("Assistant".into()),
        };
        if inject {
            run_death_at_commit(
                &f,
                ctx,
                assistant_action_effects_nodes::inject_node_credential(
                    State(f.state.clone()),
                    auth.clone(),
                    Json(make_req()),
                ),
            )
            .await;
        } else {
            run_death_at_commit(
                &f,
                ctx,
                assistant_action_effects_nodes::push_pending_credential(
                    State(f.state.clone()),
                    auth.clone(),
                    Json(make_req()),
                ),
            )
            .await;
        }
        assert_eq!(f.rows(PENDING).await.len(), 1);
        assert_eq!(f.rows(RECEIPTS).await[0].get_str("status"), Ok("pending"));
        assert_eq!(f.rows(INTENTS).await.len(), 1);

        let Json(replayed) = if inject {
            assistant_action_effects_nodes::inject_node_credential(
                State(f.state.clone()),
                auth.clone(),
                Json(make_req()),
            )
            .await
            .unwrap()
        } else {
            assistant_action_effects_nodes::push_pending_credential(
                State(f.state.clone()),
                auth.clone(),
                Json(make_req()),
            )
            .await
            .unwrap()
        };
        assert!(replayed.replayed);
        assert_eq!(f.rows(RECEIPTS).await[0].get_str("status"), Ok("completed"));
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual = relay_twice(&f, &intents[0], "assistant_node_credential_push_created").await;
        assert_event_parity(
            &f,
            actual,
            &auth,
            ctx,
            "assistant_node_credential_push_created",
            json!({
                "node_id": node.id,
                "pending_credential_id": replayed.resource.pending_credential_id,
                "action": expected_action,
            }),
        )
        .await;
        f.drop().await;
    }

    // 7. cancel_pending_credential
    {
        let f = Fixture::new("nl_asst_cancel").await;
        let auth = f.auth(&f.owner);
        let node = f.insert_node(&f.owner, "asst-cancel-node", None).await;
        let pending = f
            .insert_pending(&f.owner, &f.owner, &node.id, "asst-cancel-svc", true)
            .await;
        let ctx = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
        let req_id = Uuid::new_v4().to_string();
        run_death_at_commit(
            &f,
            ctx,
            assistant_action_effects_nodes::cancel_pending_credential(
                State(f.state.clone()),
                auth.clone(),
                Json(
                    assistant_action_effects_nodes::CancelPendingCredentialRequest {
                        action_request_id: req_id.clone(),
                        node_id: node.id.clone(),
                        pending_credential_id: pending.id.clone(),
                    },
                ),
            ),
        )
        .await;
        assert_eq!(f.rows(PENDING).await[0].get_bool("is_active"), Ok(false));
        assert_eq!(f.rows(RECEIPTS).await[0].get_str("status"), Ok("pending"));
        assert_eq!(f.rows(INTENTS).await.len(), 1);

        let Json(replayed) = assistant_action_effects_nodes::cancel_pending_credential(
            State(f.state.clone()),
            auth.clone(),
            Json(
                assistant_action_effects_nodes::CancelPendingCredentialRequest {
                    action_request_id: req_id,
                    node_id: node.id.clone(),
                    pending_credential_id: pending.id.clone(),
                },
            ),
        )
        .await
        .unwrap();
        assert!(replayed.replayed);
        assert_eq!(f.rows(RECEIPTS).await[0].get_str("status"), Ok("completed"));
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual = relay_twice(&f, &intents[0], "assistant_pending_credential_cancelled").await;
        assert_event_parity(
            &f,
            actual,
            &auth,
            ctx,
            "assistant_pending_credential_cancelled",
            json!({
                "node_id": node.id,
                "pending_credential_id": pending.id,
            }),
        )
        .await;
        f.drop().await;
    }

    // 8. onboard_device
    {
        let f = Fixture::new("nl_asst_onboard").await;
        let auth = f.auth(&f.owner);
        let ctx = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
        let req_id = Uuid::new_v4().to_string();
        run_death_at_commit(
            &f,
            ctx,
            assistant_action_effects_nodes::onboard_device(
                State(f.state.clone()),
                auth.clone(),
                Json(assistant_action_effects_nodes::OnboardDeviceRequest {
                    action_request_id: req_id.clone(),
                    label: "Assistant Device".into(),
                    target_org_id: Some(f.org_id.clone()),
                    default_service_ids: None,
                    allow_auto_connected_services: Some(false),
                }),
            ),
        )
        .await;
        assert_eq!(f.rows(ONBOARD).await.len(), 1);
        assert_eq!(f.rows(RECEIPTS).await[0].get_str("status"), Ok("pending"));
        assert_eq!(f.rows(INTENTS).await.len(), 1);

        let Json(replayed) = assistant_action_effects_nodes::onboard_device(
            State(f.state.clone()),
            auth.clone(),
            Json(assistant_action_effects_nodes::OnboardDeviceRequest {
                action_request_id: req_id,
                label: "Assistant Device".into(),
                target_org_id: Some(f.org_id.clone()),
                default_service_ids: None,
                allow_auto_connected_services: Some(false),
            }),
        )
        .await
        .unwrap();
        assert!(replayed.replayed);
        assert_eq!(f.rows(RECEIPTS).await[0].get_str("status"), Ok("completed"));
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual = relay_twice(&f, &intents[0], "assistant_device_onboard_created").await;
        assert_event_parity(
            &f,
            actual,
            &auth,
            ctx,
            "assistant_device_onboard_created",
            json!({
                "device_id": replayed.resource.device_id,
                "owner_user_id": f.org_id,
            }),
        )
        .await;
        f.drop().await;
    }
}

#[tokio::test]
async fn nyxbot_delete_node_death_replay_disconnect_and_rollback() {
    // 1. Death after commit -> durable assistant_node_deleted attributed to conversation key
    {
        let mut f = Fixture::new("nl_nyxbot_del_death").await;
        let auth = prepare_nyxbot_chat(&mut f).await;
        let owner = f.local_connection_owner(false);
        let node = f.insert_node(&f.owner, "nyxbot-del", Some(owner)).await;
        let ctx = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
        let before_audit = f.rows(AUDIT).await;

        run_death_at_commit(
            &f,
            ctx,
            Box::pin(account_tools(&f.state).execute(
                &auth,
                "nyxid__delete_node",
                &json!({ "node_id": node.id }),
            )),
        )
        .await;
        assert_eq!(f.rows(NODES).await[0].get_bool("is_active"), Ok(false));
        assert_eq!(f.rows(AUDIT).await, before_audit);
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        let actual = relay_twice(&f, &intents[0], "assistant_node_deleted").await;
        assert_eq!(
            actual.get_str("api_key_id").ok(),
            auth.api_key_id.as_deref()
        );
        assert_event_parity(
            &f,
            actual,
            &auth,
            ctx,
            "assistant_node_deleted",
            json!({ "node_id": node.id }),
        )
        .await;
        f.drop().await;
    }

    // 2. Normal completion clears connection_owner via node_dispatch.disconnect
    {
        let mut f = Fixture::new("nl_nyxbot_del_disc").await;
        let auth = prepare_nyxbot_chat(&mut f).await;
        let owner = f.local_connection_owner(false);
        let node = f
            .insert_node(&f.owner, "nyxbot-del-conn", Some(owner))
            .await;
        let result = Box::pin(account_tools(&f.state).execute(
            &auth,
            "nyxid__delete_node",
            &json!({ "node_id": node.id }),
        ))
        .await;
        assert!(!result.is_error, "{}", result.value);
        assert_eq!(result.value, json!({ "deleted": true }));
        let stored = &f.rows(NODES).await[0];
        assert_eq!(stored.get_bool("is_active"), Ok(false));
        assert!(
            stored.get("connection_owner").is_none(),
            "nyxbot delete_node must invalidate connection_owner via node_dispatch.disconnect"
        );
        assert_eq!(f.rows(INTENTS).await.len(), 1);
        f.drop().await;
    }

    // 3. Rejected intent rolls back node + bindings + pending credentials + user_services
    {
        let mut f = Fixture::new("nl_nyxbot_del_rb").await;
        let auth = prepare_nyxbot_chat(&mut f).await;
        let node = f.insert_node(&f.owner, "nyxbot-rb", None).await;
        let svc = f.insert_catalog_service("nyxbot-rb-svc").await;
        f.insert_binding(&f.owner, &node.id, &svc.id, true).await;
        f.insert_pending(&f.owner, &f.owner, &node.id, "nyxbot-rb-slug", false)
            .await;
        let mut us = test_user_service(
            &Uuid::new_v4().to_string(),
            &f.owner,
            "nyxbot-rb-us",
            "ep-rb",
            Some(&svc.id),
            None,
        );
        us.node_id = Some(node.id.clone());
        f.state
            .db
            .collection::<UserService>(USER_SERVICES)
            .insert_one(&us)
            .await
            .unwrap();

        let nodes_before = f.rows(NODES).await;
        let bindings_before = f.rows(BINDINGS).await;
        let pending_before = f.rows(PENDING).await;
        let us_before = f.rows(USER_SERVICES).await;
        f.reject_intents().await;

        let result = Box::pin(account_tools(&f.state).execute(
            &auth,
            "nyxid__delete_node",
            &json!({ "node_id": node.id }),
        ))
        .await;
        assert!(result.is_error);
        assert_eq!(f.rows(NODES).await, nodes_before);
        assert_eq!(f.rows(BINDINGS).await, bindings_before);
        assert_eq!(f.rows(PENDING).await, pending_before);
        assert_eq!(f.rows(USER_SERVICES).await, us_before);
        assert!(f.rows(INTENTS).await.is_empty());
        f.drop().await;
    }
}

#[tokio::test]
async fn rejected_intent_rolls_back_every_node_lifecycle_mutation() {
    #[derive(Clone, Copy, Debug)]
    enum Site {
        HumanRegToken,
        HumanRotate,
        HumanDelete,
        HumanTransfer,
        HumanPushCred,
        HumanCancelNonRci,
        HumanCancelRci,
        HumanCreateBinding,
        HumanUpdateBinding,
        HumanDeleteBinding,
        AdminDisconnect,
        AdminDelete,
        DeviceOnboard,
        DeviceRevokeOnboard,
        AssistantRegToken,
        AssistantRotate,
        AssistantDelete,
        AssistantTransfer,
        AssistantInjectCred,
        AssistantPushCred,
        AssistantCancelCred,
        AssistantOnboard,
    }

    let sites = [
        Site::HumanRegToken,
        Site::HumanRotate,
        Site::HumanDelete,
        Site::HumanTransfer,
        Site::HumanPushCred,
        Site::HumanCancelNonRci,
        Site::HumanCancelRci,
        Site::HumanCreateBinding,
        Site::HumanUpdateBinding,
        Site::HumanDeleteBinding,
        Site::AdminDisconnect,
        Site::AdminDelete,
        Site::DeviceOnboard,
        Site::DeviceRevokeOnboard,
        Site::AssistantRegToken,
        Site::AssistantRotate,
        Site::AssistantDelete,
        Site::AssistantTransfer,
        Site::AssistantInjectCred,
        Site::AssistantPushCred,
        Site::AssistantCancelCred,
        Site::AssistantOnboard,
    ];

    let tracked = [REG_TOKENS, NODES, BINDINGS, PENDING, USER_SERVICES, ONBOARD];

    for site in sites {
        let f = Fixture::new("nl_rb_site").await;
        let auth = f.auth(&f.owner);
        let admin_auth = f.auth(&f.admin);
        let owner_conn = matches!(site, Site::AdminDisconnect | Site::AssistantInjectCred)
            .then(|| f.local_connection_owner(true));
        let node = f.insert_node(&f.owner, "rb-node", owner_conn).await;
        let svc = f.insert_catalog_service("rb-svc").await;
        let binding = if !matches!(site, Site::HumanCreateBinding) {
            Some(f.insert_binding(&f.owner, &node.id, &svc.id, true).await)
        } else {
            None
        };
        let pending = if matches!(
            site,
            Site::HumanDelete
                | Site::HumanTransfer
                | Site::AdminDelete
                | Site::HumanCancelNonRci
                | Site::HumanCancelRci
                | Site::AssistantDelete
                | Site::AssistantTransfer
                | Site::AssistantCancelCred
        ) {
            Some(
                f.insert_pending(
                    &f.owner,
                    &f.owner,
                    &node.id,
                    "rb-cred",
                    matches!(site, Site::HumanCancelRci | Site::AssistantCancelCred),
                )
                .await,
            )
        } else {
            None
        };
        let mut us = test_user_service(
            &Uuid::new_v4().to_string(),
            &f.owner,
            "rb-us",
            "ep-rb",
            Some(&svc.id),
            None,
        );
        us.node_id = Some(node.id.clone());
        f.state
            .db
            .collection::<UserService>(USER_SERVICES)
            .insert_one(&us)
            .await
            .unwrap();
        let onboard = if matches!(site, Site::DeviceRevokeOnboard) {
            Some(f.insert_onboard(&f.owner, false, false).await)
        } else {
            None
        };

        let mut snapshots = Vec::new();
        for coll in tracked {
            snapshots.push((coll, f.rows(coll).await));
        }
        f.reject_intents().await;

        let err: AppError = match site {
            Site::HumanRegToken => node_admin::create_registration_token(
                State(f.state.clone()),
                auth,
                crate::handlers::creation::Creation::unkeyed(
                    node_admin::CreateRegistrationTokenRequest {
                        name: "rb-tok".into(),
                        owner_user_id: None,
                    },
                ),
            )
            .await
            .unwrap_err(),
            Site::HumanRotate => {
                node_admin::rotate_token(State(f.state.clone()), auth, Path(node.id.clone()))
                    .await
                    .unwrap_err()
            }
            Site::HumanDelete => node_admin::delete_node(
                State(f.state.clone()),
                auth,
                TelemetryContext::default(),
                Path(node.id.clone()),
            )
            .await
            .err()
            .expect("human delete must fail"),
            Site::HumanTransfer => node_admin::transfer_node(
                State(f.state.clone()),
                auth,
                Path(node.id.clone()),
                Json(node_admin::TransferNodeRequest {
                    new_owner_user_id: f.org_id.clone(),
                }),
            )
            .await
            .unwrap_err(),
            Site::HumanPushCred => node_admin::push_pending_credential(
                State(f.state.clone()),
                auth,
                Path(node.id.clone()),
                Json(node_admin::PushPendingCredentialRequest {
                    service_slug: "rb-push".into(),
                    injection_method: InjectionMethod::Header,
                    field_name: "X-Key".into(),
                    target_url: None,
                    label: None,
                    remote_crypto: Some(false),
                }),
            )
            .await
            .unwrap_err(),
            Site::HumanCancelNonRci | Site::HumanCancelRci => {
                node_admin::cancel_pending_credential(
                    State(f.state.clone()),
                    auth,
                    Path((node.id.clone(), pending.as_ref().unwrap().id.clone())),
                )
                .await
                .err()
                .expect("human cancel must fail")
            }
            Site::HumanCreateBinding => node_admin::create_binding(
                State(f.state.clone()),
                auth,
                Path(node.id.clone()),
                Json(node_admin::CreateBindingRequest {
                    service_id: svc.id.clone(),
                }),
            )
            .await
            .unwrap_err(),
            Site::HumanUpdateBinding => node_admin::update_binding(
                State(f.state.clone()),
                auth,
                Path((node.id.clone(), binding.as_ref().unwrap().id.clone())),
                Json(node_admin::UpdateBindingRequest { priority: Some(9) }),
            )
            .await
            .err()
            .expect("human update binding must fail"),
            Site::HumanDeleteBinding => node_admin::delete_binding(
                State(f.state.clone()),
                auth,
                Path((node.id.clone(), binding.as_ref().unwrap().id.clone())),
            )
            .await
            .err()
            .expect("human delete binding must fail"),
            Site::AdminDisconnect => admin_nodes::admin_disconnect_node(
                State(f.state.clone()),
                admin_auth,
                TelemetryContext::default(),
                Path(node.id.clone()),
            )
            .await
            .err()
            .expect("admin disconnect must fail"),
            Site::AdminDelete => admin_nodes::admin_delete_node(
                State(f.state.clone()),
                admin_auth,
                TelemetryContext::default(),
                Path(node.id.clone()),
            )
            .await
            .err()
            .expect("admin delete must fail"),
            Site::DeviceOnboard => devices::onboard_device(
                State(f.state.clone()),
                auth,
                Json(devices::OnboardDeviceRequest {
                    org_id: None,
                    label: "RB Dev".into(),
                    default_services: None,
                    allow_auto_connected_services: false,
                }),
            )
            .await
            .unwrap_err(),
            Site::DeviceRevokeOnboard => devices::revoke_onboard_device(
                State(f.state.clone()),
                auth,
                Path(onboard.as_ref().unwrap().id.clone()),
            )
            .await
            .unwrap_err(),
            Site::AssistantRegToken => assistant_action_effects_nodes::register_node_token(
                State(f.state.clone()),
                auth,
                Json(assistant_action_effects_nodes::RegisterNodeTokenRequest {
                    action_request_id: Uuid::new_v4().to_string(),
                    name: "rb-asst".into(),
                    target_org_id: None,
                }),
            )
            .await
            .unwrap_err(),
            Site::AssistantRotate => assistant_action_effects_nodes::rotate_node_token(
                State(f.state.clone()),
                auth,
                Json(assistant_action_effects_nodes::NodeIdentityRequest {
                    action_request_id: Uuid::new_v4().to_string(),
                    node_id: node.id.clone(),
                }),
            )
            .await
            .unwrap_err(),
            Site::AssistantDelete => assistant_action_effects_nodes::delete_node(
                State(f.state.clone()),
                auth,
                Json(assistant_action_effects_nodes::DeleteNodeRequest {
                    action_request_id: Uuid::new_v4().to_string(),
                    node_id: node.id.clone(),
                    expected_state_version: 1,
                }),
            )
            .await
            .unwrap_err(),
            Site::AssistantTransfer => assistant_action_effects_nodes::transfer_node(
                State(f.state.clone()),
                auth,
                Json(assistant_action_effects_nodes::TransferNodeRequest {
                    action_request_id: Uuid::new_v4().to_string(),
                    node_id: node.id.clone(),
                    new_owner_user_id: f.org_id.clone(),
                    expected_state_version: 1,
                }),
            )
            .await
            .unwrap_err(),
            Site::AssistantInjectCred => assistant_action_effects_nodes::inject_node_credential(
                State(f.state.clone()),
                auth,
                Json(assistant_action_effects_nodes::PushCredentialRequest {
                    action_request_id: Uuid::new_v4().to_string(),
                    node_id: node.id.clone(),
                    service_slug: "rb-inj".into(),
                    injection_method: InjectionMethod::Header,
                    field_name: "Authorization".into(),
                    target_url: None,
                    label: None,
                }),
            )
            .await
            .unwrap_err(),
            Site::AssistantPushCred => assistant_action_effects_nodes::push_pending_credential(
                State(f.state.clone()),
                auth,
                Json(assistant_action_effects_nodes::PushCredentialRequest {
                    action_request_id: Uuid::new_v4().to_string(),
                    node_id: node.id.clone(),
                    service_slug: "rb-apush".into(),
                    injection_method: InjectionMethod::Header,
                    field_name: "Authorization".into(),
                    target_url: None,
                    label: None,
                }),
            )
            .await
            .unwrap_err(),
            Site::AssistantCancelCred => assistant_action_effects_nodes::cancel_pending_credential(
                State(f.state.clone()),
                auth,
                Json(
                    assistant_action_effects_nodes::CancelPendingCredentialRequest {
                        action_request_id: Uuid::new_v4().to_string(),
                        node_id: node.id.clone(),
                        pending_credential_id: pending.as_ref().unwrap().id.clone(),
                    },
                ),
            )
            .await
            .unwrap_err(),
            Site::AssistantOnboard => assistant_action_effects_nodes::onboard_device(
                State(f.state.clone()),
                auth,
                Json(assistant_action_effects_nodes::OnboardDeviceRequest {
                    action_request_id: Uuid::new_v4().to_string(),
                    label: "RB Asst Dev".into(),
                    target_org_id: None,
                    default_service_ids: None,
                    allow_auto_connected_services: None,
                }),
            )
            .await
            .unwrap_err(),
        };

        assert!(
            matches!(err, AppError::DatabaseError(_)),
            "{site:?} expected DatabaseError on validator rejection, got {err:?}"
        );
        for (coll, before) in snapshots {
            assert_eq!(
                f.rows(coll).await,
                before,
                "{site:?} must roll back collection {coll}"
            );
        }
        assert!(f.rows(INTENTS).await.is_empty(), "{site:?} left intent");
        assert!(f.rows(AUDIT).await.is_empty(), "{site:?} left audit row");
        f.drop().await;
    }
}

#[tokio::test]
async fn update_binding_none_priority_enforces_write_authority_and_writes_nothing() {
    let f = Fixture::new("nl_upd_none").await;
    let org_node = f.insert_node(&f.org_id, "org-bind-node", None).await;
    let svc = f.insert_catalog_service("upd-none-svc").await;
    let active_binding = f
        .insert_binding(&f.org_id, &org_node.id, &svc.id, true)
        .await;
    let svc2 = f.insert_catalog_service("upd-none-svc2").await;
    let inactive_binding = f
        .insert_binding(&f.org_id, &org_node.id, &svc2.id, false)
        .await;

    // 1. Org Member (read-only) sending `{}` -> write-refusal (NodeNotFound), 0 writes, 0 intents/audits.
    f.reset_monitor();
    let member_err = REQUEST
        .scope(
            (),
            node_admin::update_binding(
                State(f.state.clone()),
                f.auth(&f.org_member),
                Path((org_node.id.clone(), active_binding.id.clone())),
                Json(node_admin::UpdateBindingRequest { priority: None }),
            ),
        )
        .await
        .err()
        .expect("org Member must be refused on update_binding {}");
    assert!(
        matches!(member_err, AppError::NodeNotFound(_)),
        "expected NodeNotFound write refusal for org Member, got {member_err:?}"
    );
    assert!(f.rows(INTENTS).await.is_empty());
    assert!(f.rows(AUDIT).await.is_empty());

    // 2. Owner/org-admin sending `{}` for nonexistent or inactive binding -> 404 NotFound, 0 intents.
    for bad_id in [Uuid::new_v4().to_string(), inactive_binding.id.clone()] {
        let err = node_admin::update_binding(
            State(f.state.clone()),
            f.auth(&f.owner),
            Path((org_node.id.clone(), bad_id)),
            Json(node_admin::UpdateBindingRequest { priority: None }),
        )
        .await
        .err()
        .expect("missing/inactive binding must return 404");
        assert!(matches!(err, AppError::NotFound(_)), "{err:?}");
    }
    assert!(f.rows(INTENTS).await.is_empty());

    // 3. Org admin sending `{}` for active binding -> 204 NO_CONTENT, 0 DB writes, 0 intents/audits.
    let before = f.rows(BINDINGS).await;
    f.reset_monitor();
    let resp = REQUEST
        .scope(
            (),
            node_admin::update_binding(
                State(f.state.clone()),
                f.auth(&f.owner),
                Path((org_node.id.clone(), active_binding.id.clone())),
                Json(node_admin::UpdateBindingRequest { priority: None }),
            ),
        )
        .await
        .unwrap()
        .into_response();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let commands = f.monitor.lock().unwrap().commands.clone();
    assert!(
        !commands.iter().any(|(cmd, _)| matches!(
            cmd.as_str(),
            "insert" | "update" | "delete" | "findAndModify" | "commitTransaction"
        )),
        "priority: None must write nothing, saw {commands:?}"
    );
    assert_eq!(f.rows(BINDINGS).await, before);
    assert!(f.rows(INTENTS).await.is_empty());
    assert!(f.rows(AUDIT).await.is_empty());
    f.drop().await;
}

#[tokio::test]
async fn admin_disconnect_node_noop_records_no_audit() {
    let f = Fixture::new("nl_adm_disc_noop").await;
    let offline_node = f.insert_node(&f.owner, "offline-node", None).await;
    let missing_id = Uuid::new_v4().to_string();

    for node_id in [offline_node.id, missing_id] {
        let resp = admin_nodes::admin_disconnect_node(
            State(f.state.clone()),
            f.auth(&f.admin),
            TelemetryContext::default(),
            Path(node_id),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    }
    assert!(f.rows(INTENTS).await.is_empty());
    assert!(f.rows(AUDIT).await.is_empty());
    f.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn duplicate_key_races_map_to_conflict_and_release_assistant_receipt() {
    // 1. Pending credential E11000 race on HTTP push_pending_credential
    {
        let f = Fixture::new("nl_race_pend_http").await;
        crate::db::ensure_indexes(&f.state.db).await.unwrap();
        let other = connect_transaction_test_database("nl_race_pend_http_w").await;
        let node = f.insert_node(&f.owner, "race-p-http", None).await;
        let winner_id = Uuid::new_v4().to_string();
        let now = Utc::now();
        let winner_doc = bson::to_document(&NodePendingCredential {
            unconfirmed_nodes: Vec::new(),
            unknown_delivery_nodes: Vec::new(),
            id: winner_id.clone(),
            node_id: node.id.clone(),
            service_slug: "race-slug".into(),
            injection_method: InjectionMethod::Header,
            field_name: "Authorization".into(),
            target_url: None,
            label: None,
            created_by_user_id: f.owner.clone(),
            owner_user_id: f.owner.clone(),
            created_at: now,
            expires_at: now + Duration::hours(1),
            consumed_at: None,
            declined_at: None,
            crypto: None,
            remote_state: None,
            ciphertext_queued_at: None,
            ciphertext_expires_at: None,
            is_active: true,
            fan_out_nodes: Vec::new(),
            fan_out_revision: 0,
        })
        .unwrap();

        f.reset_monitor();
        interleave_insert(&f, &other, "insert", PENDING, winner_doc);
        let err = REQUEST
            .scope(
                (),
                node_admin::push_pending_credential(
                    State(f.state.clone()),
                    f.auth(&f.owner),
                    Path(node.id.clone()),
                    Json(node_admin::PushPendingCredentialRequest {
                        service_slug: "race-slug".into(),
                        injection_method: InjectionMethod::Header,
                        field_name: "Authorization".into(),
                        target_url: None,
                        label: None,
                        remote_crypto: Some(false),
                    }),
                ),
            )
            .await
            .unwrap_err();
        match err {
            AppError::Conflict(msg) => {
                assert!(
                    msg.contains(&winner_id),
                    "conflict message should name winning pending id {winner_id}: {msg}"
                );
            }
            other_err => panic!("expected Conflict on pending E11000 race, got {other_err:?}"),
        }
        assert!(f.rows(INTENTS).await.is_empty());
        drop_test_database(&other).await;
        f.drop().await;
    }

    // 2. Pending credential E11000 race on assistant push_pending_credential releases receipt
    {
        let f = Fixture::new("nl_race_pend_asst").await;
        crate::db::ensure_indexes(&f.state.db).await.unwrap();
        let other = connect_transaction_test_database("nl_race_pend_asst_w").await;
        let node = f.insert_node(&f.owner, "race-p-asst", None).await;
        let winner_id = Uuid::new_v4().to_string();
        let now = Utc::now();
        let winner_doc = bson::to_document(&NodePendingCredential {
            unconfirmed_nodes: Vec::new(),
            unknown_delivery_nodes: Vec::new(),
            id: winner_id.clone(),
            node_id: node.id.clone(),
            service_slug: "race-asst-slug".into(),
            injection_method: InjectionMethod::Header,
            field_name: "Authorization".into(),
            target_url: None,
            label: None,
            created_by_user_id: f.owner.clone(),
            owner_user_id: f.owner.clone(),
            created_at: now,
            expires_at: now + Duration::hours(1),
            consumed_at: None,
            declined_at: None,
            crypto: None,
            remote_state: None,
            ciphertext_queued_at: None,
            ciphertext_expires_at: None,
            is_active: true,
            fan_out_nodes: Vec::new(),
            fan_out_revision: 0,
        })
        .unwrap();

        f.reset_monitor();
        interleave_insert(&f, &other, "insert", PENDING, winner_doc);
        let err = REQUEST
            .scope(
                (),
                assistant_action_effects_nodes::push_pending_credential(
                    State(f.state.clone()),
                    f.auth(&f.owner),
                    Json(assistant_action_effects_nodes::PushCredentialRequest {
                        action_request_id: Uuid::new_v4().to_string(),
                        node_id: node.id.clone(),
                        service_slug: "race-asst-slug".into(),
                        injection_method: InjectionMethod::Header,
                        field_name: "Authorization".into(),
                        target_url: None,
                        label: None,
                    }),
                ),
            )
            .await
            .unwrap_err();
        match err {
            AppError::Conflict(msg) => {
                assert!(
                    msg.contains(&winner_id),
                    "assistant conflict message should name winning pending id {winner_id}: {msg}"
                );
            }
            other_err => {
                panic!("expected Conflict on assistant pending E11000 race, got {other_err:?}")
            }
        }
        assert!(
            f.rows(RECEIPTS).await.is_empty(),
            "assistant pending receipt must be released on E11000 Conflict"
        );
        assert!(f.rows(INTENTS).await.is_empty());
        drop_test_database(&other).await;
        f.drop().await;
    }

    // 3. Binding E11000 race on create_binding (same-owner interleaved insert + foreign-owner pre-existing)
    {
        let f = Fixture::new("nl_race_bind").await;
        crate::db::ensure_indexes(&f.state.db).await.unwrap();
        let other = connect_transaction_test_database("nl_race_bind_w").await;
        let node = f.insert_node(&f.owner, "race-b-node", None).await;
        let svc1 = f.insert_catalog_service("race-b-s1").await;
        let svc2 = f.insert_catalog_service("race-b-s2").await;

        let now = Utc::now();
        let winner_doc = bson::to_document(&NodeServiceBinding {
            id: Uuid::new_v4().to_string(),
            node_id: node.id.clone(),
            user_id: f.owner.clone(),
            service_id: svc1.id.clone(),
            is_active: true,
            priority: 0,
            created_at: now,
            updated_at: now,
        })
        .unwrap();
        f.reset_monitor();
        interleave_insert(&f, &other, "insert", BINDINGS, winner_doc);
        let err = REQUEST
            .scope(
                (),
                node_admin::create_binding(
                    State(f.state.clone()),
                    f.auth(&f.owner),
                    Path(node.id.clone()),
                    Json(node_admin::CreateBindingRequest {
                        service_id: svc1.id.clone(),
                    }),
                ),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, AppError::Conflict(_)),
            "expected Conflict on interleaved binding E11000 race, got {err:?}"
        );
        assert!(f.rows(INTENTS).await.is_empty());

        // Foreign-owner active binding on the same (node_id, service_id) bypasses the owner-scoped find_one and hits E11000.
        f.insert_binding(&Uuid::new_v4().to_string(), &node.id, &svc2.id, true)
            .await;
        let foreign_err = node_admin::create_binding(
            State(f.state.clone()),
            f.auth(&f.owner),
            Path(node.id.clone()),
            Json(node_admin::CreateBindingRequest {
                service_id: svc2.id.clone(),
            }),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(foreign_err, AppError::Conflict(_)),
            "expected Conflict on foreign-owner binding E11000, got {foreign_err:?}"
        );
        assert!(f.rows(INTENTS).await.is_empty());

        drop_test_database(&other).await;
        f.drop().await;
    }
}

#[tokio::test]
async fn post_commit_disconnect_error_succeeds_after_delete_and_rotation() {
    // 1. node_admin::delete_node
    {
        let f = Fixture::new("nl_disc_err_hdel").await;
        let node = f
            .insert_node(
                &f.owner,
                "disc-hdel",
                Some(f.unreachable_remote_connection_owner()),
            )
            .await;
        let resp = node_admin::delete_node(
            State(f.state.clone()),
            f.auth(&f.owner),
            TelemetryContext::default(),
            Path(node.id.clone()),
        )
        .await
        .expect("committed delete must succeed even when remote disconnect fails")
        .into_response();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        assert_eq!(f.rows(NODES).await[0].get_bool("is_active"), Ok(false));
        assert_eq!(f.rows(INTENTS).await.len(), 1);
        f.drop().await;
    }

    // 2. node_admin::rotate_token
    {
        let f = Fixture::new("nl_disc_err_hrot").await;
        let node = f
            .insert_node(
                &f.owner,
                "disc-hrot",
                Some(f.unreachable_remote_connection_owner()),
            )
            .await;
        let Json(resp) = node_admin::rotate_token(
            State(f.state.clone()),
            f.auth(&f.owner),
            Path(node.id.clone()),
        )
        .await
        .expect("committed rotate must succeed even when remote disconnect fails");
        assert!(resp.auth_token.starts_with("nyx_nauth_"));
        assert_eq!(f.rows(NODES).await[0].get_i64("access_revision"), Ok(1));
        assert_eq!(f.rows(INTENTS).await.len(), 1);
        f.drop().await;
    }

    // 3. admin_nodes::admin_delete_node
    {
        let f = Fixture::new("nl_disc_err_adel").await;
        let node = f
            .insert_node(
                &f.owner,
                "disc-adel",
                Some(f.unreachable_remote_connection_owner()),
            )
            .await;
        let resp = admin_nodes::admin_delete_node(
            State(f.state.clone()),
            f.auth(&f.admin),
            TelemetryContext::default(),
            Path(node.id.clone()),
        )
        .await
        .expect("committed admin delete must succeed even when remote disconnect fails")
        .into_response();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        assert_eq!(f.rows(NODES).await[0].get_bool("is_active"), Ok(false));
        assert_eq!(f.rows(INTENTS).await.len(), 1);
        f.drop().await;
    }

    // 4. assistant_action_effects_nodes::delete_node
    {
        let f = Fixture::new("nl_disc_err_asst_del").await;
        let node = f
            .insert_node(
                &f.owner,
                "disc-asst-del",
                Some(f.unreachable_remote_connection_owner()),
            )
            .await;
        let Json(resp) = assistant_action_effects_nodes::delete_node(
            State(f.state.clone()),
            f.auth(&f.owner),
            Json(assistant_action_effects_nodes::DeleteNodeRequest {
                action_request_id: Uuid::new_v4().to_string(),
                node_id: node.id.clone(),
                expected_state_version: 1,
            }),
        )
        .await
        .expect("committed assistant delete must succeed even when remote disconnect fails");
        assert!(!resp.replayed);
        assert_eq!(f.rows(RECEIPTS).await[0].get_str("status"), Ok("completed"));
        assert_eq!(f.rows(INTENTS).await.len(), 1);
        f.drop().await;
    }

    // 5. assistant_action_effects_nodes::rotate_node_token
    {
        let f = Fixture::new("nl_disc_err_asst_rot").await;
        let node = f
            .insert_node(
                &f.owner,
                "disc-asst-rot",
                Some(f.unreachable_remote_connection_owner()),
            )
            .await;
        let Json(resp) = assistant_action_effects_nodes::rotate_node_token(
            State(f.state.clone()),
            f.auth(&f.owner),
            Json(assistant_action_effects_nodes::NodeIdentityRequest {
                action_request_id: Uuid::new_v4().to_string(),
                node_id: node.id.clone(),
            }),
        )
        .await
        .expect("committed assistant rotate must succeed even when remote disconnect fails");
        assert!(!resp.replayed);
        assert!(resp.auth_token.is_some());
        assert_eq!(f.rows(RECEIPTS).await[0].get_str("status"), Ok("completed"));
        assert_eq!(f.rows(INTENTS).await.len(), 1);
        f.drop().await;
    }

    // 6. assistant_account_tools nyxid__delete_node
    {
        let mut f = Fixture::new("nl_disc_err_nyxbot").await;
        let auth = prepare_nyxbot_chat(&mut f).await;
        let node = f
            .insert_node(
                &f.owner,
                "disc-nyxbot",
                Some(f.unreachable_remote_connection_owner()),
            )
            .await;
        let result = Box::pin(account_tools(&f.state).execute(
            &auth,
            "nyxid__delete_node",
            &json!({ "node_id": node.id }),
        ))
        .await;
        assert!(!result.is_error, "{}", result.value);
        assert_eq!(result.value, json!({ "deleted": true }));
        assert_eq!(f.rows(NODES).await[0].get_bool("is_active"), Ok(false));
        assert_eq!(f.rows(INTENTS).await.len(), 1);
        f.drop().await;
    }
}

#[tokio::test]
async fn zero_match_race_losers_commit_no_intent() {
    let f = Fixture::new("nl_zero_match").await;
    let auth = f.auth(&f.owner);
    let admin_auth = f.auth(&f.admin);

    // Inactive node -> delete / rotate / admin_delete / transfer fail with 0 intents.
    let inactive_node = f.insert_node(&f.owner, "inactive-n", None).await;
    f.state
        .db
        .collection::<Document>(NODES)
        .update_one(
            doc! { "_id": &inactive_node.id },
            doc! { "$set": { "is_active": false } },
        )
        .await
        .unwrap();

    assert!(matches!(
        node_admin::rotate_token(
            State(f.state.clone()),
            auth.clone(),
            Path(inactive_node.id.clone()),
        )
        .await
        .unwrap_err(),
        AppError::NodeNotFound(_)
    ));
    assert!(matches!(
        node_admin::delete_node(
            State(f.state.clone()),
            auth.clone(),
            TelemetryContext::default(),
            Path(inactive_node.id.clone()),
        )
        .await
        .err()
        .unwrap(),
        AppError::NodeNotFound(_)
    ));
    assert!(matches!(
        admin_nodes::admin_delete_node(
            State(f.state.clone()),
            admin_auth,
            TelemetryContext::default(),
            Path(inactive_node.id.clone()),
        )
        .await
        .err()
        .unwrap(),
        AppError::NodeNotFound(_)
    ));

    // Active node with stale expected_state_version on assistant delete & transfer -> Conflict, 0 intents.
    let active_node = f.insert_node(&f.owner, "active-n", None).await;
    f.state
        .db
        .collection::<Document>(NODES)
        .update_one(
            doc! { "_id": &active_node.id },
            doc! { "$set": { "state_version": 5_i64 } },
        )
        .await
        .unwrap();
    assert!(matches!(
        assistant_action_effects_nodes::delete_node(
            State(f.state.clone()),
            auth.clone(),
            Json(assistant_action_effects_nodes::DeleteNodeRequest {
                action_request_id: Uuid::new_v4().to_string(),
                node_id: active_node.id.clone(),
                expected_state_version: 1,
            }),
        )
        .await
        .unwrap_err(),
        AppError::Conflict(_)
    ));
    assert!(matches!(
        assistant_action_effects_nodes::transfer_node(
            State(f.state.clone()),
            auth.clone(),
            Json(assistant_action_effects_nodes::TransferNodeRequest {
                action_request_id: Uuid::new_v4().to_string(),
                node_id: active_node.id.clone(),
                new_owner_user_id: f.org_id.clone(),
                expected_state_version: 1,
            }),
        )
        .await
        .unwrap_err(),
        AppError::Conflict(_)
    ));

    // Inactive binding -> update (Some) & delete -> NotFound, 0 intents.
    let svc = f.insert_catalog_service("zero-svc").await;
    let inactive_binding = f
        .insert_binding(&f.owner, &active_node.id, &svc.id, false)
        .await;
    assert!(matches!(
        node_admin::update_binding(
            State(f.state.clone()),
            auth.clone(),
            Path((active_node.id.clone(), inactive_binding.id.clone())),
            Json(node_admin::UpdateBindingRequest { priority: Some(3) }),
        )
        .await
        .err()
        .unwrap(),
        AppError::NotFound(_)
    ));
    assert!(matches!(
        node_admin::delete_binding(
            State(f.state.clone()),
            auth.clone(),
            Path((active_node.id.clone(), inactive_binding.id.clone())),
        )
        .await
        .err()
        .unwrap(),
        AppError::NotFound(_)
    ));

    // Already-canceled pending credential -> HTTP & assistant cancel -> NotFound, 0 intents.
    let canceled_pending = f
        .insert_pending(&f.owner, &f.owner, &active_node.id, "zero-cred", false)
        .await;
    f.state
        .db
        .collection::<Document>(PENDING)
        .update_one(
            doc! { "_id": &canceled_pending.id },
            doc! { "$set": { "is_active": false } },
        )
        .await
        .unwrap();
    assert!(matches!(
        node_admin::cancel_pending_credential(
            State(f.state.clone()),
            auth.clone(),
            Path((active_node.id.clone(), canceled_pending.id.clone())),
        )
        .await
        .err()
        .unwrap(),
        AppError::NotFound(_)
    ));
    assert!(matches!(
        assistant_action_effects_nodes::cancel_pending_credential(
            State(f.state.clone()),
            auth.clone(),
            Json(
                assistant_action_effects_nodes::CancelPendingCredentialRequest {
                    action_request_id: Uuid::new_v4().to_string(),
                    node_id: active_node.id.clone(),
                    pending_credential_id: canceled_pending.id.clone(),
                }
            ),
        )
        .await
        .unwrap_err(),
        AppError::NotFound(_)
    ));

    // Expired and already-used onboard bootstraps -> DeviceCodeExpired, 0 intents.
    let expired_onboard = f.insert_onboard(&f.owner, false, true).await;
    let used_onboard = f.insert_onboard(&f.owner, true, false).await;
    for bad_id in [expired_onboard.id, used_onboard.id] {
        assert!(matches!(
            devices::revoke_onboard_device(State(f.state.clone()), auth.clone(), Path(bad_id))
                .await
                .unwrap_err(),
            AppError::DeviceCodeExpired
        ));
    }

    assert!(f.rows(INTENTS).await.is_empty());
    f.drop().await;
}

#[tokio::test]
async fn non_target_callers_produce_no_unintended_intents() {
    let f = Fixture::new("nl_nontarget").await;

    // 1. machine_setup_service::mint delegates to create_registration_token_with_id_for_actor (audit: None)
    let setup = machine_setup_service::create_link(
        &f.state.db,
        &f.owner,
        None,
        Choices {
            separation: None,
            legacy_warning_acknowledged: false,
            automatic_updates: None,
            owner_id: None,
            name: "setup-machine".into(),
            location: "docker".into(),
            capabilities: vec!["shell".into()],
            grant_to: None,
        },
        &ReportProvenance::LEGACY,
    )
    .await
    .unwrap();
    let token = machine_setup_service::mint(&f.state.db, &f.owner, &setup.id, None, 10, "review")
        .await
        .unwrap();
    assert!(token.starts_with("nyx_nreg_"));
    assert!(
        f.rows(INTENTS).await.is_empty(),
        "machine_setup_service::mint must not enqueue registration token audit intents"
    );

    // 2. Single-target create_fan_out_pending_credential delegates to create_pending_credential (audit: None)
    let node = f
        .insert_node(
            &f.owner,
            "fanout-single",
            Some(f.local_connection_owner(true)),
        )
        .await;
    let svc = f.insert_catalog_service("fanout-single-svc").await;
    f.insert_binding(&f.owner, &node.id, &svc.id, true).await;
    let fanout_res = node_pending_credential_service::create_fan_out_pending_credential(
        &f.state.db,
        &f.owner,
        CreateFanOutPendingCredentialInput {
            owner_user_id: f.owner.clone(),
            service_id: svc.id.clone(),
            service_slug: "fanout-single-slug".into(),
            injection_method: InjectionMethod::Header,
            field_name: "X-API-Key".into(),
            target_url: None,
            label: None,
            ttl_secs: 3600,
            remote_crypto: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(fanout_res.pending.node_id, node.id);
    assert!(
        f.rows(INTENTS).await.is_empty(),
        "1-target create_fan_out_pending_credential must not enqueue push_created intents"
    );

    f.drop().await;
}

#[tokio::test]
async fn transaction_command_counts_and_read_hot_paths() {
    fn assert_single_majority_tx(f: &Fixture, label: &str, expected: &[(&str, &str)]) {
        let m = f.monitor.lock().unwrap();
        let actual: Vec<(&str, &str)> = m
            .transaction_commands
            .iter()
            .map(|(cmd, coll, _, _)| (cmd.as_str(), coll.as_str()))
            .collect();
        assert_eq!(actual, expected, "{label} transaction commands mismatch");
        assert!(
            m.transaction_commands.iter().all(|(_, _, sid, num)| {
                sid == &m.transaction_commands[0].2 && num == &m.transaction_commands[0].3
            }),
            "{label} commands must share one session and txnNumber"
        );
        assert_eq!(
            m.commit_write_concerns,
            vec![Some("majority".to_string())],
            "{label} must commit exactly once with majority write concern"
        );
    }

    // 1. Human create_registration_token (existing tx + 1 intent insert)
    {
        let f = Fixture::new("nl_cmd_reg").await;
        f.reset_monitor();
        let _ = REQUEST
            .scope(
                (),
                node_admin::create_registration_token(
                    State(f.state.clone()),
                    f.auth(&f.owner),
                    crate::handlers::creation::Creation::unkeyed(
                        node_admin::CreateRegistrationTokenRequest {
                            name: "cmd-reg".into(),
                            owner_user_id: None,
                        },
                    ),
                ),
            )
            .await
            .unwrap();
        assert_single_majority_tx(
            &f,
            "human create_registration_token",
            &[
                ("update", USERS),
                ("insert", REG_TOKENS),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
        );
        f.drop().await;
    }

    // 2. Human rotate_token (standalone -> tx: update nodes + insert intent + commit)
    {
        let f = Fixture::new("nl_cmd_rot").await;
        let node = f.insert_node(&f.owner, "cmd-rot", None).await;
        f.reset_monitor();
        let _ = REQUEST
            .scope(
                (),
                node_admin::rotate_token(
                    State(f.state.clone()),
                    f.auth(&f.owner),
                    Path(node.id.clone()),
                ),
            )
            .await
            .unwrap();
        assert_single_majority_tx(
            &f,
            "human rotate_token",
            &[
                ("update", NODES),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
        );
        f.drop().await;
    }

    // 3. Human delete_node and admin_delete_node (shared majority tx + 1 intent insert)
    for is_admin in [false, true] {
        let f = Fixture::new("nl_cmd_del").await;
        let node = f.insert_node(&f.owner, "cmd-del", None).await;
        f.reset_monitor();
        if is_admin {
            REQUEST
                .scope(
                    (),
                    admin_nodes::admin_delete_node(
                        State(f.state.clone()),
                        f.auth(&f.admin),
                        TelemetryContext::default(),
                        Path(node.id.clone()),
                    ),
                )
                .await
                .unwrap();
        } else {
            REQUEST
                .scope(
                    (),
                    node_admin::delete_node(
                        State(f.state.clone()),
                        f.auth(&f.owner),
                        TelemetryContext::default(),
                        Path(node.id.clone()),
                    ),
                )
                .await
                .unwrap();
        }
        assert_single_majority_tx(
            &f,
            if is_admin {
                "admin_delete_node"
            } else {
                "human delete_node"
            },
            &[
                ("update", NODES),
                ("update", BINDINGS),
                ("delete", PENDING),
                ("find", USER_SERVICES),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
        );
        f.drop().await;
    }

    // 3b. Human transfer_node (existing tx + 1 intent insert)
    {
        let f = Fixture::new("nl_cmd_xfer").await;
        let node = f.insert_node(&f.owner, "cmd-xfer", None).await;
        f.reset_monitor();
        let _ = REQUEST
            .scope(
                (),
                node_admin::transfer_node(
                    State(f.state.clone()),
                    f.auth(&f.owner),
                    Path(node.id.clone()),
                    Json(node_admin::TransferNodeRequest {
                        new_owner_user_id: f.org_id.clone(),
                    }),
                ),
            )
            .await
            .unwrap();
        {
            let m = f.monitor.lock().unwrap();
            assert_eq!(m.commit_write_concerns, vec![Some("majority".to_string())]);
            let tx_cmds: Vec<(&str, &str)> = m
                .transaction_commands
                .iter()
                .map(|(cmd, coll, _, _)| (cmd.as_str(), coll.as_str()))
                .collect();
            assert_eq!(
                tx_cmds.last_chunk::<2>(),
                Some(&[("insert", INTENTS), ("commitTransaction", "")]),
                "human transfer_node must commit intent in the same tx: {tx_cmds:?}"
            );
            assert!(
                m.transaction_commands.iter().all(|(_, _, sid, num)| {
                    sid == &m.transaction_commands[0].2 && num == &m.transaction_commands[0].3
                }),
                "human transfer_node commands must share one session and txnNumber"
            );
        }
        f.drop().await;
    }

    // 4. Human push_pending_credential & cancel_pending_credential
    {
        let f = Fixture::new("nl_cmd_pend").await;
        let node = f.insert_node(&f.owner, "cmd-pend", None).await;
        f.reset_monitor();
        let Json(info) = REQUEST
            .scope(
                (),
                node_admin::push_pending_credential(
                    State(f.state.clone()),
                    f.auth(&f.owner),
                    Path(node.id.clone()),
                    Json(node_admin::PushPendingCredentialRequest {
                        service_slug: "cmd-slug".into(),
                        injection_method: InjectionMethod::Header,
                        field_name: "Authorization".into(),
                        target_url: None,
                        label: None,
                        remote_crypto: Some(false),
                    }),
                ),
            )
            .await
            .unwrap();
        assert_single_majority_tx(
            &f,
            "human push_pending_credential",
            &[
                ("find", PENDING),
                ("insert", PENDING),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
        );

        f.reset_monitor();
        REQUEST
            .scope(
                (),
                node_admin::cancel_pending_credential(
                    State(f.state.clone()),
                    f.auth(&f.owner),
                    Path((node.id.clone(), info.id)),
                ),
            )
            .await
            .unwrap();
        assert_single_majority_tx(
            &f,
            "human cancel_pending_credential",
            &[
                ("findAndModify", PENDING),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
        );
        f.drop().await;
    }

    // 5. Bindings (create, update Some, delete)
    {
        let f = Fixture::new("nl_cmd_bind").await;
        let node = f.insert_node(&f.owner, "cmd-bind", None).await;
        let svc = f.insert_catalog_service("cmd-bind-svc").await;
        f.reset_monitor();
        let Json(created) = REQUEST
            .scope(
                (),
                node_admin::create_binding(
                    State(f.state.clone()),
                    f.auth(&f.owner),
                    Path(node.id.clone()),
                    Json(node_admin::CreateBindingRequest {
                        service_id: svc.id.clone(),
                    }),
                ),
            )
            .await
            .unwrap();
        assert_single_majority_tx(
            &f,
            "human create_binding",
            &[
                ("find", BINDINGS),
                ("insert", BINDINGS),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
        );

        f.reset_monitor();
        REQUEST
            .scope(
                (),
                node_admin::update_binding(
                    State(f.state.clone()),
                    f.auth(&f.owner),
                    Path((node.id.clone(), created.id.clone())),
                    Json(node_admin::UpdateBindingRequest { priority: Some(2) }),
                ),
            )
            .await
            .unwrap();
        assert_single_majority_tx(
            &f,
            "human update_binding",
            &[
                ("update", BINDINGS),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
        );

        f.reset_monitor();
        REQUEST
            .scope(
                (),
                node_admin::delete_binding(
                    State(f.state.clone()),
                    f.auth(&f.owner),
                    Path((node.id.clone(), created.id)),
                ),
            )
            .await
            .unwrap();
        assert_single_majority_tx(
            &f,
            "human delete_binding",
            &[
                ("update", BINDINGS),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
        );
        f.drop().await;
    }

    // 6. admin_disconnect_node (connected)
    {
        let f = Fixture::new("nl_cmd_adisc").await;
        let node = f
            .insert_node(&f.owner, "cmd-adisc", Some(f.local_connection_owner(false)))
            .await;
        f.reset_monitor();
        REQUEST
            .scope(
                (),
                admin_nodes::admin_disconnect_node(
                    State(f.state.clone()),
                    f.auth(&f.admin),
                    TelemetryContext::default(),
                    Path(node.id.clone()),
                ),
            )
            .await
            .unwrap();
        assert_single_majority_tx(
            &f,
            "admin_disconnect_node",
            &[
                ("findAndModify", NODES),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
        );
        f.drop().await;
    }

    // 7. devices onboard + revoke_onboard
    {
        let f = Fixture::new("nl_cmd_dev").await;
        f.reset_monitor();
        let Json(onboarded) = REQUEST
            .scope(
                (),
                devices::onboard_device(
                    State(f.state.clone()),
                    f.auth(&f.owner),
                    Json(devices::OnboardDeviceRequest {
                        org_id: None,
                        label: "Cmd Dev".into(),
                        default_services: None,
                        allow_auto_connected_services: false,
                    }),
                ),
            )
            .await
            .unwrap();
        assert_single_majority_tx(
            &f,
            "devices::onboard_device",
            &[
                ("insert", ONBOARD),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
        );

        f.reset_monitor();
        REQUEST
            .scope(
                (),
                devices::revoke_onboard_device(
                    State(f.state.clone()),
                    f.auth(&f.owner),
                    Path(onboarded.bootstrap_id),
                ),
            )
            .await
            .unwrap();
        assert_single_majority_tx(
            &f,
            "devices::revoke_onboard_device",
            &[
                ("delete", ONBOARD),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
        );
        f.drop().await;
    }

    // 8. Zero-change read hot paths: get_node_by_id, validate_auth_token, resolve_node_route
    {
        let f = Fixture::new("nl_hot_paths").await;
        let raw_token = format!("nyx_nauth_{}", Uuid::new_v4().simple());
        let mut node = f.insert_node(&f.owner, "hot-node", None).await;
        node.auth_token_hash = crate::crypto::token::hash_token(&raw_token);
        f.state
            .db
            .collection::<Document>(NODES)
            .update_one(
                doc! { "_id": &node.id },
                doc! { "$set": { "auth_token_hash": &node.auth_token_hash } },
            )
            .await
            .unwrap();
        let svc = f.insert_catalog_service("hot-svc").await;
        f.insert_binding(&f.owner, &node.id, &svc.id, true).await;

        // get_node_by_id
        f.reset_monitor();
        let loaded = REQUEST
            .scope((), node_service::get_node_by_id(&f.state.db, &node.id))
            .await
            .unwrap();
        assert!(loaded.is_some());
        {
            let m = f.monitor.lock().unwrap();
            assert!(m.transaction_commands.is_empty());
            assert_eq!(m.commands, vec![("find".into(), NODES.into())]);
        }

        // validate_auth_token
        f.reset_monitor();
        let authed = REQUEST
            .scope(
                (),
                node_service::validate_auth_token(&f.state.db, &raw_token),
            )
            .await
            .unwrap();
        assert_eq!(authed.id, node.id);
        {
            let m = f.monitor.lock().unwrap();
            assert!(m.transaction_commands.is_empty());
            assert_eq!(m.commands, vec![("find".into(), NODES.into())]);
        }

        // resolve_node_route
        f.reset_monitor();
        let _route = REQUEST
            .scope(
                (),
                node_routing_service::resolve_node_route(
                    &f.state.db,
                    &f.owner,
                    &svc.id,
                    &f.state.node_ws_manager,
                ),
            )
            .await
            .unwrap();
        {
            let m = f.monitor.lock().unwrap();
            assert!(m.transaction_commands.is_empty());
            assert!(
                !m.commands.iter().any(|(_, coll)| coll == INTENTS),
                "resolve_node_route must not touch security_effect_intents: {:?}",
                m.commands
            );
            assert!(
                m.commands
                    .iter()
                    .all(|(cmd, _)| matches!(cmd.as_str(), "find" | "aggregate")),
                "resolve_node_route must be read-only: {:?}",
                m.commands
            );
        }
        f.drop().await;
    }
}
