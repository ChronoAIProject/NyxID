use crate::{
    AppState,
    errors::{AppError, AppResult},
    handlers::{
        machine_access, machine_external_grant, machine_setup, machine_update, node_admin,
        platform_binding, saved_logins,
    },
    models::{
        api_key::{ApiKey, COLLECTION_NAME as API_KEYS},
        assistant_acknowledgement::{AssistantAcknowledgement, COLLECTION_NAME as ACKS},
        assistant_agent::{AssistantAgent, COLLECTION_NAME as AGENTS},
        assistant_settings::AccessMode,
        machine_access::{self as machine_model, HumanContextAction, Selection},
        machine_external_grant::{COLLECTION_NAME as EXT_GRANTS, MachineExternalGrant},
        machine_setup::{COLLECTION_NAME as SETUPS, MachineSetup},
        machine_update::{COLLECTION_NAME as UPDATES, MachineUpdate},
        node::{COLLECTION_NAME as NODES, Node, NodeMetadata, NodeStatus},
        nyxbot_channel::WATCHES_COLLECTION_NAME as WATCHES,
        platform_binding::{
            COLLECTION_NAME as BINDINGS, PlatformBinding, PlatformBindingRequest,
            REQUESTS as BINDING_REQUESTS,
        },
        platform_bot_config::{
            COLLECTION_NAME as BOT_CONFIGS, PlatformBotConfig, PlatformExecutionProfile,
        },
        saved_login::{COLLECTION_NAME as SAVED_LOGINS, SavedLogin},
        user::{COLLECTION_NAME as USERS, User, UserType},
    },
    mw::auth::AuthUser,
    services::{
        assistant_acknowledgement_service as acks,
        assistant_authority_tests::{chat_for_row, new_orchestrator},
        assistant_nyxagent, assistant_settings_service, audit_service, consent_service,
        feature_flag_service, machine_access_service as access,
        machine_external_grant_service as ext_grants, machine_oauth_consent_service,
        machine_setup_service, machine_update_service, node_service, oauth_client_service,
        platform_binding_service, saved_login_service, security_effect_service,
        security_readiness_service,
    },
    test_utils::{
        connect_transaction_test_database, connect_transaction_test_database_with_command_handler,
        drop_test_database, init_test_audit_chain_hmac_key, test_app_state, test_auth_user,
        test_user,
    },
};
use axum::{
    Json,
    extract::{ConnectInfo, Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use bson::{Document, doc};
use chrono::Utc;
use futures::{FutureExt, TryStreamExt};
use mongodb::event::{EventHandler, command::CommandEvent};
use nyxid_machine::{
    MachineProfile, Operation, authority::Capabilities, context::Choice, update::Installation,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex},
};
use uuid::Uuid;
use zeroize::Zeroizing;

const INTENTS: &str = crate::models::security_effect_intent::COLLECTION_NAME;
const AUDIT: &str = crate::models::audit_log::COLLECTION_NAME;

tokio::task_local! { static REQUEST: (); }

#[derive(Default)]
struct Monitor {
    commands: Vec<(String, String)>,
    transaction_commands: Vec<(String, String, Document, i64)>,
    stop_after_commit: bool,
    stop_on_ack: Option<i32>,
    before_write: Option<InterleavedWrite>,
}

struct InterleavedWrite {
    command: &'static str,
    collection: &'static str,
    action: Box<dyn FnOnce() + Send>,
}

#[derive(Debug)]
struct ProcessStopped;

struct Fixture {
    state: AppState,
    owner: String,
    monitor: Arc<Mutex<Monitor>>,
}

struct MonitorSnapshot {
    commands: Vec<(String, String)>,
    transaction_commands: Vec<(String, String, Document, i64)>,
}

impl Fixture {
    async fn new(label: &str) -> Self {
        init_test_audit_chain_hmac_key();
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
                    CommandEvent::Started(e) => {
                        let coll = e.command.get_str(&e.command_name).unwrap_or("").to_owned();
                        if m.stop_after_commit && e.command_name == "commitTransaction" {
                            m.stop_on_ack = Some(e.request_id);
                        }
                        if e.command_name == "commitTransaction" {
                            assert_eq!(
                                e.command
                                    .get_document("writeConcern")
                                    .expect("commitTransaction writeConcern")
                                    .get_str("w"),
                                Ok("majority"),
                                "commitTransaction must use majority write concern"
                            );
                        }
                        if e.command.get_bool("autocommit") == Ok(false) {
                            m.transaction_commands.push((
                                e.command_name.clone(),
                                coll.clone(),
                                e.command.get_document("lsid").unwrap().clone(),
                                e.command.get_i64("txnNumber").unwrap(),
                            ));
                        }
                        let hook = if m.before_write.as_ref().is_some_and(|hook| {
                            hook.command == e.command_name && hook.collection == coll
                        }) {
                            m.before_write.take()
                        } else {
                            None
                        };
                        m.commands.push((e.command_name, coll));
                        drop(m);
                        if let Some(write) = hook {
                            (write.action)();
                        }
                    }
                    CommandEvent::Succeeded(e) if m.stop_on_ack == Some(e.request_id) => {
                        m.stop_on_ack = None;
                        drop(m);
                        std::panic::resume_unwind(Box::new(ProcessStopped));
                    }
                    _ => {}
                }
            }),
        )
        .await;
        let owner = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&owner, UserType::Person))
            .await
            .unwrap();
        security_effect_service::ensure_indexes(&db).await.unwrap();
        Self {
            state: test_app_state(db),
            owner,
            monitor,
        }
    }

    fn auth(&self) -> AuthUser {
        let mut auth = test_auth_user(&self.owner);
        auth.ip_address = Some("192.0.2.42".into());
        auth.user_agent = Some("MachineAuditFixture/1.0".into());
        auth
    }

    async fn rows(&self, collection: &str) -> Vec<Document> {
        self.state
            .db
            .collection::<Document>(collection)
            .find(doc! {})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap()
    }

    async fn reject_intents(&self) {
        let _ = self.state.db.run_command(doc! {"create": INTENTS}).await;
        self.state
            .db
            .run_command(doc! {
                "collMod": INTENTS,
                "validator": {"$jsonSchema": {"bsonType": "object", "required": ["__reject_intent__"]}},
                "validationLevel": "strict",
                "validationAction": "error",
            })
            .await
            .unwrap();
    }

    fn reset_monitor(&self) {
        let mut m = self.monitor.lock().unwrap();
        m.commands.clear();
        m.transaction_commands.clear();
        m.stop_after_commit = false;
        m.stop_on_ack = None;
        m.before_write = None;
    }

    fn snapshot_monitor(&self) -> MonitorSnapshot {
        let m = self.monitor.lock().unwrap();
        MonitorSnapshot {
            commands: m.commands.clone(),
            transaction_commands: m.transaction_commands.clone(),
        }
    }

    async fn audit_rows_for(&self, event_types: &[&str]) -> Vec<Document> {
        self.state
            .db
            .collection::<Document>(AUDIT)
            .find(doc! {"event_type": {"$in": event_types}})
            .sort(doc! {"seq": 1})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap()
    }

    async fn clear_intents(&self) {
        self.state
            .db
            .collection::<Document>(INTENTS)
            .delete_many(doc! {})
            .await
            .unwrap();
    }

    async fn drop(self) {
        drop_test_database(&self.state.db).await;
    }
}

fn test_node(owner: &str, updater_ready: bool) -> Node {
    let now = Utc::now();
    Node {
        id: Uuid::new_v4().to_string(),
        user_id: owner.to_owned(),
        name: "audit-machine".into(),
        status: NodeStatus::Online,
        auth_token_hash: "11".repeat(32),
        signing_secret_encrypted: None,
        signing_secret_context_version: None,
        signing_secret_hash: "22".repeat(32),
        last_heartbeat_at: Some(now),
        connected_at: Some(now),
        metadata: Some(NodeMetadata {
            agent_version: Some("0.0.1".into()),
            os: Some("linux".into()),
            arch: Some("aarch64".into()),
            ip_address: None,
            provisioning_source: None,
        }),
        metrics: Default::default(),
        connection_owner: None,
        machine: Some(MachineProfile {
            version: nyxid_machine::PROTOCOL_VERSION,
            runtime_id: Uuid::new_v4().to_string(),
            shell: true,
            files: true,
            browser: Some(true),
            authority_versions: vec![2, 3],
            authority_timing_v1: true,
            separation_choice: Some(Choice::SharedLegacy),
            roots: vec!["/workspace".into()],
            os: "linux".into(),
            arch: "aarch64".into(),
            updater_ready,
            installation: Some(Installation::Container),
            ..Default::default()
        }),
        machine_confirm: Default::default(),
        allow_single_user_saved_logins: false,
        is_active: true,
        created_at: now,
        updated_at: now,
    }
}

fn saved_login_input(label: &str) -> saved_login_service::Input {
    saved_login_service::Input {
        label: label.into(),
        allowed_origins: vec!["https://app.example.test".into()],
        username: Zeroizing::new("alice@example.test".into()),
        password: Some(Zeroizing::new("fixture-secret-value".into())),
        totp_secret: None,
        confirm_each_sign_in: false,
    }
}

fn grant_selection(node_id: &str, files: bool) -> ext_grants::GrantSelection {
    ext_grants::GrantSelection {
        separation: Some(Choice::SharedLegacy),
        legacy_warning_acknowledged: true,
        assignments: BTreeMap::from([(
            node_id.to_owned(),
            ext_grants::GrantAssignment {
                capabilities: Capabilities {
                    shell: true,
                    files,
                    ..Default::default()
                },
                file_roots: vec!["/workspace".into()],
                service_ids: vec![],
            },
        )]),
        expires_at: None,
    }
}

async fn insert_key(f: &Fixture) -> ApiKey {
    let key: ApiKey = bson::from_document(doc! {
        "_id": Uuid::new_v4().to_string(),
        "user_id": &f.owner,
        "name": "External key",
        "key_prefix": "test-only",
        "key_hash": "00".repeat(32),
        "scopes": "proxy",
        "is_active": true,
        "state_version": 1_i64,
        "created_at": bson::DateTime::now(),
        "allow_all_nodes": true,
        "allow_all_services": true,
    })
    .unwrap();
    f.state
        .db
        .collection::<ApiKey>(API_KEYS)
        .insert_one(&key)
        .await
        .unwrap();
    key
}

async fn setup_machine_env(f: &Fixture) -> (acks::ChatAuthority, Node) {
    let db = &f.state.db;
    security_readiness_service::ready_test_replica(db).await;
    assistant_nyxagent::ensure_indexes(db).await.unwrap();
    access::ensure_indexes(db).await.unwrap();
    feature_flag_service::set_platform_override(
        db,
        access::FLAG,
        &feature_flag_service::FlagTarget::Global,
        true,
        &f.owner,
    )
    .await
    .unwrap();
    feature_flag_service::set_platform_override(
        db,
        access::CONTEXT_FLAG,
        &feature_flag_service::FlagTarget::Global,
        true,
        &f.owner,
    )
    .await
    .unwrap();
    let conversation = new_orchestrator(&f.state, &f.owner, "Machine authority").await;
    let chat = chat_for_row(&f.state, &f.owner, &conversation).await;
    let node = test_node(&f.owner, true);
    db.collection::<Node>(NODES)
        .insert_one(&node)
        .await
        .unwrap();
    // Pre-materialize policy so configure runs the steady-state migrated path.
    let policy = machine_model::Policy {
        version: 2,
        revision: 1,
        assignments: BTreeMap::from([(
            node.id.clone(),
            machine_model::Assignment {
                capabilities: Capabilities {
                    shell: true,
                    ..Default::default()
                },
                mode: "shared_legacy".into(),
                revision: 1,
                legacy: false,
                saved_login_ids: None,
            },
        )]),
    };
    db.collection::<Document>(AGENTS)
        .update_one(
            doc! {"_id": &chat.agent_id},
            doc! {"$set": {"machine_access": bson::to_bson(&policy).unwrap(), "machine_node_ids": [&node.id]}},
        )
        .await
        .unwrap();
    (chat, node)
}

async fn setup_platform_bot(f: &Fixture) -> PlatformBotConfig {
    let db = &f.state.db;
    platform_binding_service::ensure_indexes(db).await.unwrap();
    let now = Utc::now();
    let profile = PlatformBotConfig {
        id: Uuid::new_v4().to_string(),
        channel_bot_id: Uuid::new_v4().to_string(),
        manager_bot_id: Uuid::new_v4().to_string(),
        identity_version: None,
        native_entry: None,
        observation_id: Uuid::new_v4().to_string(),
        execution_profile: PlatformExecutionProfile::PlatformOnboarding,
        generation: 1,
        enabled: true,
        guide: None,
        funding_owner_user_id: f.owner.clone(),
        configured_by: f.owner.clone(),
        created_at: now,
        updated_at: now,
        deleted_at: None,
    };
    db.collection::<PlatformBotConfig>(BOT_CONFIGS)
        .insert_one(&profile)
        .await
        .unwrap();
    profile
}

async fn setup_oauth_grant(f: &Fixture, node_id: &str) -> (String, MachineExternalGrant) {
    let db = &f.state.db;
    ext_grants::create_indexes(db).await.unwrap();
    let (client, _) = oauth_client_service::create_client(
        db,
        "Audit OAuth client",
        &["https://example.invalid/callback".into()],
        "public",
        &f.owner,
        "",
        "openid proxy machine offline_access",
        crate::models::oauth_client::ScopeProvenance::Explicit,
        false,
        None,
        None,
        &[],
    )
    .await
    .unwrap();
    let approval = machine_oauth_consent_service::MachineConsentApproval {
        request_id: Uuid::new_v4().to_string(),
        signed_request: format!("verified-test-consent-{}", Uuid::new_v4()),
    };
    machine_oauth_consent_service::prepare(
        db,
        &f.owner,
        &client.id,
        &approval.request_id,
        &approval.signed_request,
        &grant_selection(node_id, true),
    )
    .await
    .unwrap();
    consent_service::grant_consent_with_machine(
        db,
        &f.owner,
        &client.id,
        "openid proxy machine offline_access",
        false,
        Some(vec![]),
        Some(&approval),
    )
    .await
    .unwrap();
    let grant = ext_grants::get_active_for_oauth(db, &f.owner, &client.id)
        .await
        .unwrap()
        .unwrap();
    (client.id, grant)
}

#[derive(Clone)]
enum ExpectedActor {
    Full(Box<AuthUser>),
    UserOnly(String),
    Chat { user_id: String, api_key_id: String },
}

struct ExpectedEvent {
    event_type: &'static str,
    actor: ExpectedActor,
    metadata: Value,
}

async fn relay_twice_and_assert_parity(
    f: &Fixture,
    intents: &[Document],
    context: Option<crate::turn_trace::TurnContext>,
    expected: &[ExpectedEvent],
) {
    let db = &f.state.db;
    assert_eq!(intents.len(), expected.len());
    security_effect_service::sweep(db, &f.state.encryption_keys)
        .await
        .unwrap();
    for intent in intents {
        db.collection::<Document>(INTENTS)
            .insert_one(intent)
            .await
            .unwrap();
    }
    security_effect_service::sweep(db, &f.state.encryption_keys)
        .await
        .unwrap();
    assert!(
        f.rows(INTENTS).await.is_empty(),
        "intents queue should drain completely after replay"
    );

    let event_types: Vec<&str> = expected.iter().map(|e| e.event_type).collect();
    let actual_rows = f.audit_rows_for(&event_types).await;
    assert_eq!(actual_rows.len(), expected.len());

    for exp in expected {
        let intent = intents
            .iter()
            .find(|row| {
                row.get_document("event")
                    .and_then(|event| event.get_str("event_type"))
                    == Ok(exp.event_type)
            })
            .unwrap_or_else(|| panic!("missing intent for {}", exp.event_type));
        let mut actual = actual_rows
            .iter()
            .find(|row| row.get_str("event_type") == Ok(exp.event_type))
            .unwrap_or_else(|| panic!("missing relayed audit row for {}", exp.event_type))
            .clone();
        assert_eq!(actual.get_str("_id"), intent.get_str("_id"));
        assert!(actual.get_i64("seq").is_ok_and(|seq| seq >= 1));
        assert!(actual.get_str("entry_hash").is_ok());

        let user_id = match &exp.actor {
            ExpectedActor::Full(a) => a.user_id.to_string(),
            ExpectedActor::UserOnly(u) => u.clone(),
            ExpectedActor::Chat { user_id, .. } => user_id.clone(),
        };
        let written = audit_service::notify_on_audit_write_for_user(exp.event_type, &user_id);
        crate::turn_trace::scope(context, async {
            match &exp.actor {
                ExpectedActor::Full(auth) => {
                    audit_service::log_for_user(
                        db.clone(),
                        auth,
                        exp.event_type,
                        Some(exp.metadata.clone()),
                    );
                }
                ExpectedActor::UserOnly(uid) => {
                    audit_service::log_async(
                        db.clone(),
                        Some(uid.clone()),
                        exp.event_type.into(),
                        Some(exp.metadata.clone()),
                        None,
                        None,
                        None,
                        None,
                    );
                }
                ExpectedActor::Chat {
                    user_id,
                    api_key_id,
                } => {
                    audit_service::log_async(
                        db.clone(),
                        Some(user_id.clone()),
                        exp.event_type.into(),
                        Some(exp.metadata.clone()),
                        None,
                        None,
                        Some(api_key_id.clone()),
                        None,
                    );
                }
            }
        })
        .await;
        let mut legacy = db
            .collection::<Document>(AUDIT)
            .find_one(doc! {"_id": written.await.unwrap()})
            .await
            .unwrap()
            .unwrap();
        for key in ["_id", "created_at", "seq", "prev_hash", "entry_hash"] {
            actual.remove(key);
            legacy.remove(key);
        }
        assert_eq!(
            actual, legacy,
            "field-for-field parity failed for {}",
            exp.event_type
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EventCase {
    MachineCapabilitiesPut,
    MachineContextCard,
    SavedLoginCreate,
    SavedLoginReplace,
    SavedLoginDelete,
    ExternalGrantCreate,
    ExternalGrantRevoke,
    MachineSettings,
    MachinePairingDecide,
    MachineUpdateStart,
    PlatformBindingApprove,
    PlatformBindingDeny,
    PlatformBindingRevoke,
}

struct PreparedCase {
    auth: AuthUser,
    source_collections: Vec<&'static str>,
    node_id: Option<String>,
    agent_id: Option<String>,
    conversation_id: Option<String>,
    card: Option<AssistantAcknowledgement>,
    login_id: Option<String>,
    key_id: Option<String>,
    grant_id: Option<String>,
    setup_id: Option<String>,
    setup_code: Option<String>,
    binding_request_id: Option<String>,
    binding_code: Option<String>,
    platform_config_id: Option<String>,
    binding_id: Option<String>,
}

impl EventCase {
    const ALL: [Self; 13] = [
        Self::MachineCapabilitiesPut,
        Self::MachineContextCard,
        Self::SavedLoginCreate,
        Self::SavedLoginReplace,
        Self::SavedLoginDelete,
        Self::ExternalGrantCreate,
        Self::ExternalGrantRevoke,
        Self::MachineSettings,
        Self::MachinePairingDecide,
        Self::MachineUpdateStart,
        Self::PlatformBindingApprove,
        Self::PlatformBindingDeny,
        Self::PlatformBindingRevoke,
    ];

    async fn prepare(self, f: &Fixture) -> PreparedCase {
        let auth = f.auth();
        let db = &f.state.db;
        let mut p = PreparedCase {
            auth: auth.clone(),
            source_collections: Vec::new(),
            node_id: None,
            agent_id: None,
            conversation_id: None,
            card: None,
            login_id: None,
            key_id: None,
            grant_id: None,
            setup_id: None,
            setup_code: None,
            binding_request_id: None,
            binding_code: None,
            platform_config_id: None,
            binding_id: None,
        };
        match self {
            Self::MachineCapabilitiesPut => {
                let (chat, node) = setup_machine_env(f).await;
                p.agent_id = Some(chat.agent_id);
                p.node_id = Some(node.id);
                p.source_collections = vec![AGENTS, machine_model::OUTBOX];
            }
            Self::MachineContextCard => {
                let (chat, node) = setup_machine_env(f).await;
                let action = HumanContextAction {
                    agent_id: chat.agent_id.clone(),
                    node_id: node.id.clone(),
                    selection: Selection {
                        mode: Some("shared_legacy".into()),
                        expected_revision: 1,
                        capabilities: Capabilities {
                            shell: true,
                            files: true,
                            ..Default::default()
                        },
                        saved_login_ids: Some(vec![]),
                    },
                };
                let card = acks::request_machine_context(db, &chat, action, "Approve mode")
                    .await
                    .unwrap();
                p.agent_id = Some(chat.agent_id);
                p.node_id = Some(node.id);
                p.conversation_id = Some(chat.conversation_id);
                p.card = Some(card);
                p.source_collections = vec![ACKS, AGENTS, machine_model::OUTBOX];
            }
            Self::SavedLoginCreate => {
                p.source_collections = vec![SAVED_LOGINS];
            }
            Self::SavedLoginReplace | Self::SavedLoginDelete => {
                let (chat, _) = setup_machine_env(f).await;
                let login = saved_login_service::put(
                    db,
                    &f.state.encryption_keys,
                    &f.owner,
                    &f.owner,
                    None,
                    saved_login_input("initial"),
                )
                .await
                .unwrap();
                db.collection::<Document>(AGENTS)
                    .update_one(
                        doc! {"_id": &chat.agent_id},
                        doc! {"$set": {"saved_login_ids": [&login.id]}},
                    )
                    .await
                    .unwrap();
                db.collection::<Document>(INTENTS)
                    .delete_many(doc! {})
                    .await
                    .unwrap();
                p.login_id = Some(login.id);
                p.source_collections = vec![SAVED_LOGINS, AGENTS];
            }
            Self::ExternalGrantCreate => {
                ext_grants::create_indexes(db).await.unwrap();
                let key = insert_key(f).await;
                let node = test_node(&f.owner, true);
                db.collection::<Node>(NODES)
                    .insert_one(&node)
                    .await
                    .unwrap();
                p.key_id = Some(key.id);
                p.node_id = Some(node.id);
                p.source_collections = vec![EXT_GRANTS, API_KEYS];
            }
            Self::ExternalGrantRevoke => {
                ext_grants::create_indexes(db).await.unwrap();
                let key = insert_key(f).await;
                let node = test_node(&f.owner, true);
                db.collection::<Node>(NODES)
                    .insert_one(&node)
                    .await
                    .unwrap();
                let grant = ext_grants::approve_api_key(
                    db,
                    &f.owner,
                    &key.id,
                    key.state_version,
                    &grant_selection(&node.id, true),
                )
                .await
                .unwrap();
                db.collection::<Document>(INTENTS)
                    .delete_many(doc! {})
                    .await
                    .unwrap();
                p.key_id = Some(key.id);
                p.node_id = Some(node.id);
                p.grant_id = Some(grant.id);
                p.source_collections = vec![EXT_GRANTS];
            }
            Self::MachineSettings => {
                let node = test_node(&f.owner, true);
                db.collection::<Node>(NODES)
                    .insert_one(&node)
                    .await
                    .unwrap();
                p.node_id = Some(node.id);
                p.source_collections = vec![NODES];
            }
            Self::MachinePairingDecide => {
                let pair = machine_setup_service::initiate(
                    db,
                    f.state.auth_device_hmac_key.as_slice(),
                    "dev-box",
                    "linux",
                    "127.0.0.1",
                    vec!["shell".into()],
                )
                .await
                .unwrap();
                let row = machine_setup_service::by_code(
                    db,
                    f.state.auth_device_hmac_key.as_slice(),
                    &pair.code,
                )
                .await
                .unwrap();
                p.setup_id = Some(row.id);
                p.setup_code = Some(pair.code);
                p.source_collections = vec![SETUPS];
            }
            Self::MachineUpdateStart => {
                let node = test_node(&f.owner, true);
                db.collection::<Node>(NODES)
                    .insert_one(&node)
                    .await
                    .unwrap();
                machine_update_service::policy(db, &node, false)
                    .await
                    .unwrap();
                p.node_id = Some(node.id);
                p.source_collections = vec![UPDATES];
            }
            Self::PlatformBindingApprove | Self::PlatformBindingDeny => {
                let profile = setup_platform_bot(f).await;
                let (req, code) = platform_binding_service::begin(
                    db,
                    f.state.auth_device_hmac_key.as_slice(),
                    &profile,
                    "700",
                    "700",
                    100,
                )
                .await
                .unwrap();
                p.binding_request_id = Some(req.id);
                p.binding_code = Some(code.to_string());
                p.platform_config_id = Some(profile.id);
                p.source_collections = vec![BINDING_REQUESTS];
            }
            Self::PlatformBindingRevoke => {
                let profile = setup_platform_bot(f).await;
                let key = f.state.auth_device_hmac_key.as_slice();
                let (_, code) =
                    platform_binding_service::begin(db, key, &profile, "700", "700", 100)
                        .await
                        .unwrap();
                let confirm =
                    platform_binding_service::decide(db, key, &f.owner, &code, &code, true, false)
                        .await
                        .unwrap()
                        .confirmation_code
                        .unwrap();
                let binding = platform_binding_service::confirm_from_chat(
                    db, key, &profile, "700", "700", &confirm,
                )
                .await
                .unwrap();
                db.collection::<Document>(INTENTS)
                    .delete_many(doc! {})
                    .await
                    .unwrap();
                p.binding_id = Some(binding.id);
                p.source_collections = vec![BINDINGS, BINDING_REQUESTS];
            }
        }
        p
    }

    async fn call(self, f: &Fixture, p: &PreparedCase) -> AppResult<()> {
        let state = State(f.state.clone());
        let auth = p.auth.clone();
        let peer: SocketAddr = "127.0.0.1:40000".parse().unwrap();
        match self {
            Self::MachineCapabilitiesPut => {
                let _ = machine_access::put(
                    state,
                    auth,
                    Path((p.agent_id.clone().unwrap(), p.node_id.clone().unwrap())),
                    Json(Selection {
                        mode: None,
                        expected_revision: 1,
                        capabilities: Capabilities {
                            shell: true,
                            files: true,
                            ..Default::default()
                        },
                        saved_login_ids: None,
                    }),
                )
                .await?;
                Ok(())
            }
            Self::MachineContextCard => {
                let _ = machine_access::decide_and_apply_human_context(
                    &f.state,
                    &auth,
                    p.conversation_id.as_deref().unwrap(),
                    p.card.clone().unwrap(),
                )
                .await?;
                Ok(())
            }
            Self::SavedLoginCreate => {
                let _ = saved_logins::create(
                    state,
                    auth,
                    Query(saved_logins::Owner {
                        available: false,
                        owner_id: None,
                    }),
                    Json(saved_login_input("created")),
                )
                .await?;
                Ok(())
            }
            Self::SavedLoginReplace => {
                let _ = saved_logins::replace(
                    state,
                    auth,
                    Path(p.login_id.clone().unwrap()),
                    Json(saved_login_input("replaced")),
                )
                .await?;
                Ok(())
            }
            Self::SavedLoginDelete => {
                let status =
                    saved_logins::delete(state, auth, Path(p.login_id.clone().unwrap())).await?;
                assert_eq!(status, StatusCode::NO_CONTENT);
                Ok(())
            }
            Self::ExternalGrantCreate => {
                let _ = machine_external_grant::put_key(
                    state,
                    auth,
                    Path(p.key_id.clone().unwrap()),
                    Json(machine_external_grant::KeyGrantPut {
                        expected_revision: None,
                        expected_grant_id: None,
                        expected_state_version: 1,
                        selection: grant_selection(p.node_id.as_deref().unwrap(), true),
                    }),
                )
                .await?;
                Ok(())
            }
            Self::ExternalGrantRevoke => {
                let _ = machine_external_grant::revoke_key(
                    state,
                    auth,
                    Path(p.key_id.clone().unwrap()),
                    Json(machine_external_grant::GrantRevoke {
                        expected_revision: 1,
                        expected_grant_id: p.grant_id.clone().unwrap(),
                    }),
                )
                .await?;
                Ok(())
            }
            Self::MachineSettings => {
                let body: node_admin::MachineSettingsRequest = serde_json::from_value(json!({
                    "machine_confirm": "changes",
                    "allow_single_user_saved_logins": true,
                    "acknowledge_single_user_risk": true,
                }))
                .unwrap();
                let status = node_admin::machine_settings(
                    state,
                    auth,
                    Path(p.node_id.clone().unwrap()),
                    Json(body),
                )
                .await?;
                assert_eq!(status, StatusCode::NO_CONTENT);
                Ok(())
            }
            Self::MachinePairingDecide => {
                let body: machine_setup::Decision = serde_json::from_value(json!({
                    "code": p.setup_code.as_deref().unwrap(),
                    "approve": true,
                    "automatic_updates": true,
                }))
                .unwrap();
                let _ = machine_setup::decide(state, auth, Json(body)).await?;
                Ok(())
            }
            Self::MachineUpdateStart => {
                let _ =
                    machine_update::start(state, auth, Path(p.node_id.clone().unwrap())).await?;
                Ok(())
            }
            Self::PlatformBindingApprove => {
                let _ = platform_binding::approve(
                    state,
                    auth,
                    ConnectInfo(peer),
                    HeaderMap::new(),
                    Json(platform_binding::DecisionInput {
                        code: Zeroizing::new(p.binding_code.clone().unwrap()),
                        matched_code: Zeroizing::new(p.binding_code.clone().unwrap()),
                        replace_existing: false,
                    }),
                )
                .await?;
                Ok(())
            }
            Self::PlatformBindingDeny => {
                let _ = platform_binding::deny(
                    state,
                    auth,
                    ConnectInfo(peer),
                    HeaderMap::new(),
                    Json(platform_binding::DecisionInput {
                        code: Zeroizing::new(p.binding_code.clone().unwrap()),
                        matched_code: Zeroizing::new(p.binding_code.clone().unwrap()),
                        replace_existing: false,
                    }),
                )
                .await?;
                Ok(())
            }
            Self::PlatformBindingRevoke => {
                let id = Uuid::parse_str(p.binding_id.as_deref().unwrap()).unwrap();
                let status = platform_binding::revoke(
                    state,
                    auth,
                    Path(id),
                    Json(platform_binding::RevokeInput { generation: 1 }),
                )
                .await?;
                assert_eq!(status, StatusCode::NO_CONTENT);
                Ok(())
            }
        }
    }

    async fn assert_committed_and_expected(
        self,
        f: &Fixture,
        p: &PreparedCase,
    ) -> Vec<ExpectedEvent> {
        let db = &f.state.db;
        match self {
            Self::MachineCapabilitiesPut => {
                let agent = db
                    .collection::<AssistantAgent>(AGENTS)
                    .find_one(doc! {"_id": p.agent_id.as_deref().unwrap()})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(agent.machine_access.unwrap().revision, 2);
                vec![ExpectedEvent {
                    event_type: "machine_capabilities_changed",
                    actor: ExpectedActor::UserOnly(f.owner.clone()),
                    metadata: json!({
                        "agent_id": p.agent_id.as_deref().unwrap(),
                        "node_id": p.node_id.as_deref().unwrap(),
                        "revision": 2,
                    }),
                }]
            }
            Self::MachineContextCard => {
                let card = db
                    .collection::<AssistantAcknowledgement>(ACKS)
                    .find_one(doc! {"_id": &p.card.as_ref().unwrap().id})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(card.status, "used");
                let agent = db
                    .collection::<AssistantAgent>(AGENTS)
                    .find_one(doc! {"_id": p.agent_id.as_deref().unwrap()})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(agent.machine_access.unwrap().revision, 2);
                vec![
                    ExpectedEvent {
                        event_type: "assistant_acknowledgement_decided",
                        actor: ExpectedActor::Full(Box::new(p.auth.clone())),
                        metadata: json!({
                            "conversation_id": card.conversation_id,
                            "kind": card.kind,
                            "service_id": card.service_id,
                            "tool_name": card.tool_name,
                            "decision": "allow",
                            "requester_agent_id": card.requester_agent_id,
                            "approver_user_id": f.owner,
                            "approver_api_key_id": p.auth.api_key_id,
                            "approver_kind": "owner",
                        }),
                    },
                    ExpectedEvent {
                        event_type: "machine_context_mode_changed",
                        actor: ExpectedActor::UserOnly(f.owner.clone()),
                        metadata: json!({
                            "agent_id": p.agent_id.as_deref().unwrap(),
                            "node_id": p.node_id.as_deref().unwrap(),
                            "mode": "shared_legacy",
                            "revision": 2,
                            "source": "human_action_card",
                        }),
                    },
                ]
            }
            Self::SavedLoginCreate => {
                let rows = f.rows(SAVED_LOGINS).await;
                assert_eq!(rows.len(), 1);
                let id = rows[0].get_str("_id").unwrap().to_owned();
                vec![ExpectedEvent {
                    event_type: "saved_login_created",
                    actor: ExpectedActor::Full(Box::new(p.auth.clone())),
                    metadata: json!({"login_id": id, "owner_id": f.owner}),
                }]
            }
            Self::SavedLoginReplace => {
                let login = db
                    .collection::<SavedLogin>(SAVED_LOGINS)
                    .find_one(doc! {"_id": p.login_id.as_deref().unwrap()})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(login.label, "replaced");
                vec![ExpectedEvent {
                    event_type: "saved_login_replaced",
                    actor: ExpectedActor::Full(Box::new(p.auth.clone())),
                    metadata: json!({"login_id": p.login_id.as_deref().unwrap()}),
                }]
            }
            Self::SavedLoginDelete => {
                assert!(f.rows(SAVED_LOGINS).await.is_empty());
                vec![ExpectedEvent {
                    event_type: "saved_login_deleted",
                    actor: ExpectedActor::Full(Box::new(p.auth.clone())),
                    metadata: json!({"login_id": p.login_id.as_deref().unwrap()}),
                }]
            }
            Self::ExternalGrantCreate => {
                let rows = f.rows(EXT_GRANTS).await;
                assert_eq!(rows.len(), 1);
                let grant_id = rows[0].get_str("_id").unwrap().to_owned();
                let revision = rows[0].get_i64("revision").unwrap();
                vec![ExpectedEvent {
                    event_type: "machine_external_grant_changed",
                    actor: ExpectedActor::UserOnly(f.owner.clone()),
                    metadata: json!({"grant_id": grant_id, "revision": revision}),
                }]
            }
            Self::ExternalGrantRevoke => {
                let grant = db
                    .collection::<MachineExternalGrant>(EXT_GRANTS)
                    .find_one(doc! {"_id": p.grant_id.as_deref().unwrap()})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    grant.status,
                    crate::models::machine_external_grant::GrantStatus::Revoked
                );
                vec![ExpectedEvent {
                    event_type: "machine_external_grant_revoked",
                    actor: ExpectedActor::UserOnly(f.owner.clone()),
                    metadata: json!({"grant_id": grant.id, "revision": grant.revision}),
                }]
            }
            Self::MachineSettings => {
                let node = db
                    .collection::<Node>(NODES)
                    .find_one(doc! {"_id": p.node_id.as_deref().unwrap()})
                    .await
                    .unwrap()
                    .unwrap();
                assert!(node.allow_single_user_saved_logins);
                assert_eq!(node.machine_confirm, nyxid_machine::Confirmation::Changes);
                vec![ExpectedEvent {
                    event_type: "machine_settings_changed",
                    actor: ExpectedActor::Full(Box::new(p.auth.clone())),
                    metadata: json!({
                        "node_id": p.node_id.as_deref().unwrap(),
                        "machine_confirm": "changes",
                        "single_user_saved_logins": true,
                    }),
                }]
            }
            Self::MachinePairingDecide => {
                let row = db
                    .collection::<MachineSetup>(SETUPS)
                    .find_one(doc! {"_id": p.setup_id.as_deref().unwrap()})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(row.status, "approved");
                vec![ExpectedEvent {
                    event_type: "machine_pairing_decided",
                    actor: ExpectedActor::Full(Box::new(p.auth.clone())),
                    metadata: json!({"setup_id": row.id, "approved": true}),
                }]
            }
            Self::MachineUpdateStart => {
                let row = db
                    .collection::<MachineUpdate>(UPDATES)
                    .find_one(doc! {"_id": p.node_id.as_deref().unwrap()})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(row.phase, "queued");
                vec![ExpectedEvent {
                    event_type: "machine_update_requested",
                    actor: ExpectedActor::UserOnly(f.owner.clone()),
                    metadata: json!({
                        "node_id": p.node_id.as_deref().unwrap(),
                        "target_version": machine_update_service::TARGET,
                        "automatic": false,
                        "manual_step": false,
                    }),
                }]
            }
            Self::PlatformBindingApprove => {
                let row = db
                    .collection::<PlatformBindingRequest>(BINDING_REQUESTS)
                    .find_one(doc! {"_id": p.binding_request_id.as_deref().unwrap()})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    row.state,
                    crate::models::platform_binding::BindingRequestState::AwaitingChatConfirmation
                );
                vec![ExpectedEvent {
                    event_type: "platform_binding_reviewed",
                    actor: ExpectedActor::Full(Box::new(p.auth.clone())),
                    metadata: json!({
                        "binding_request_id": row.id,
                        "platform_config_id": p.platform_config_id.as_deref().unwrap(),
                    }),
                }]
            }
            Self::PlatformBindingDeny => {
                let row = db
                    .collection::<PlatformBindingRequest>(BINDING_REQUESTS)
                    .find_one(doc! {"_id": p.binding_request_id.as_deref().unwrap()})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    row.state,
                    crate::models::platform_binding::BindingRequestState::Denied
                );
                vec![ExpectedEvent {
                    event_type: "platform_binding_denied",
                    actor: ExpectedActor::Full(Box::new(p.auth.clone())),
                    metadata: json!({
                        "binding_request_id": row.id,
                        "platform_config_id": p.platform_config_id.as_deref().unwrap(),
                    }),
                }]
            }
            Self::PlatformBindingRevoke => {
                let row = db
                    .collection::<PlatformBinding>(BINDINGS)
                    .find_one(doc! {"_id": p.binding_id.as_deref().unwrap()})
                    .await
                    .unwrap()
                    .unwrap();
                assert!(!row.is_active);
                vec![ExpectedEvent {
                    event_type: "platform_binding_revoked",
                    actor: ExpectedActor::Full(Box::new(p.auth.clone())),
                    metadata: json!({"binding_id": row.id}),
                }]
            }
        }
    }
}

#[tokio::test]
async fn death_replay_and_parity_per_event_type() {
    for case in EventCase::ALL {
        let f = Fixture::new("mp_audit_death").await;
        let prepared = case.prepare(&f).await;
        f.clear_intents().await;
        let context = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
        f.reset_monitor();
        f.monitor.lock().unwrap().stop_after_commit = true;
        let stopped = AssertUnwindSafe(REQUEST.scope(
            (),
            crate::turn_trace::scope(context, Box::pin(case.call(&f, &prepared))),
        ))
        .catch_unwind()
        .await;
        assert!(
            stopped.unwrap_err().is::<ProcessStopped>(),
            "{case:?} should stop right after commitTransaction majority ACK"
        );
        let expected = case.assert_committed_and_expected(&f, &prepared).await;
        let event_types: Vec<&str> = expected.iter().map(|e| e.event_type).collect();
        assert!(
            f.audit_rows_for(&event_types).await.is_empty(),
            "{case:?} should write zero audit_log rows before relay"
        );
        let intents = f.rows(INTENTS).await;
        assert_eq!(
            intents.len(),
            expected.len(),
            "{case:?} should leave durable intent(s)"
        );
        relay_twice_and_assert_parity(&f, &intents, context, &expected).await;
        f.drop().await;
    }
}

#[tokio::test]
async fn rejected_intent_rolls_back_per_event_type() {
    for case in EventCase::ALL {
        let f = Fixture::new("mp_audit_rollback").await;
        let prepared = case.prepare(&f).await;
        f.clear_intents().await;
        let mut before = Vec::new();
        for coll in &prepared.source_collections {
            before.push((*coll, f.rows(coll).await));
        }
        f.reject_intents().await;
        let result = Box::pin(case.call(&f, &prepared)).await;
        assert!(
            result.is_err(),
            "{case:?} must fail when security_effect_intents rejects insert"
        );
        for (coll, mut snapshot) in before {
            let mut after = f.rows(coll).await;
            if coll == UPDATES {
                // `machine_update_service::begin` ensures the idle policy row
                // exists before opening the admission transaction, refreshing
                // `updated_at` without changing phase or attempt fields.
                for doc in snapshot.iter_mut().chain(after.iter_mut()) {
                    doc.remove("updated_at");
                }
            }
            assert_eq!(after, snapshot, "{case:?} must roll back collection {coll}");
        }
        assert!(f.rows(INTENTS).await.is_empty());
        f.drop().await;
    }
}

#[tokio::test]
async fn pair_tool_audits_machine_pairing_decided_atomically() {
    // Death + replay + parity attributed to the calling conversation key.
    let f = Fixture::new("mp_audit_pair_tool").await;
    let (chat, _) = setup_machine_env(&f).await;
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
    let pair = machine_setup_service::initiate(
        &f.state.db,
        f.state.auth_device_hmac_key.as_slice(),
        "tool-box",
        "linux",
        "127.0.0.1",
        vec!["shell".into()],
    )
    .await
    .unwrap();
    let setup = machine_setup_service::by_code(
        &f.state.db,
        f.state.auth_device_hmac_key.as_slice(),
        &pair.code,
    )
    .await
    .unwrap();
    f.clear_intents().await;
    let context = crate::turn_trace::TurnContext::for_turn(&Uuid::new_v4().to_string());
    f.reset_monitor();
    f.monitor.lock().unwrap().stop_after_commit = true;
    let stopped = AssertUnwindSafe(REQUEST.scope(
        (),
        crate::turn_trace::scope(
            context,
            Box::pin(machine_setup::pair_tool(
                &f.state,
                &chat,
                &json!({"code": pair.code}),
            )),
        ),
    ))
    .catch_unwind()
    .await;
    assert!(stopped.unwrap_err().is::<ProcessStopped>());
    let decided = f
        .state
        .db
        .collection::<MachineSetup>(SETUPS)
        .find_one(doc! {"_id": &setup.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(decided.status, "approved");
    assert_eq!(f.rows(WATCHES).await.len(), 1);
    assert!(
        f.audit_rows_for(&["machine_pairing_decided"])
            .await
            .is_empty()
    );
    let intents = f.rows(INTENTS).await;
    assert_eq!(intents.len(), 1);
    relay_twice_and_assert_parity(
        &f,
        &intents,
        context,
        &[ExpectedEvent {
            event_type: "machine_pairing_decided",
            actor: ExpectedActor::Chat {
                user_id: chat.user_id.clone(),
                api_key_id: chat.api_key_id.clone(),
            },
            metadata: json!({"setup_id": setup.id, "approved": true}),
        }],
    )
    .await;
    f.drop().await;

    // Validator rejection rolls back both machine_setups and nyxbot_watches.
    let f = Fixture::new("mp_audit_pair_tool_rb").await;
    let (chat, _) = setup_machine_env(&f).await;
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
    let pair = machine_setup_service::initiate(
        &f.state.db,
        f.state.auth_device_hmac_key.as_slice(),
        "tool-box",
        "linux",
        "127.0.0.1",
        vec!["shell".into()],
    )
    .await
    .unwrap();
    f.clear_intents().await;
    let setups_before = f.rows(SETUPS).await;
    let watches_before = f.rows(WATCHES).await;
    f.reject_intents().await;
    let err = Box::pin(machine_setup::pair_tool(
        &f.state,
        &chat,
        &json!({"code": pair.code}),
    ))
    .await;
    assert!(err.is_err());
    assert_eq!(f.rows(SETUPS).await, setups_before);
    assert_eq!(f.rows(WATCHES).await, watches_before);
    assert!(f.rows(INTENTS).await.is_empty());
    f.drop().await;
}

fn check_single_transaction_ends_with_intent(
    label: &str,
    f: &Fixture,
    expected_tx_cmds: &[(&str, &str)],
    expected_total_cmds: usize,
) {
    let MonitorSnapshot {
        commands,
        transaction_commands,
    } = f.snapshot_monitor();
    let actual_tx: Vec<(&str, &str)> = transaction_commands
        .iter()
        .map(|(cmd, coll, _, _)| (cmd.as_str(), coll.as_str()))
        .collect();
    println!(
        "AUDIT_COST producer={label} total_cmds={} tx_cmds={} tx={actual_tx:?}",
        commands.len(),
        transaction_commands.len(),
    );
    assert!(
        transaction_commands.iter().all(|(_, _, sid, num)| {
            sid == &transaction_commands[0].2 && num == &transaction_commands[0].3
        }),
        "{label}: all transaction commands must share one session and txnNumber"
    );
    assert_eq!(
        actual_tx, expected_tx_cmds,
        "{label}: unexpected transaction commands"
    );
    assert_eq!(
        commands.len(),
        expected_total_cmds,
        "{label}: unexpected total commands {commands:?}"
    );
}

#[tokio::test]
async fn producer_request_command_counts() {
    // 1. machine_access::put
    {
        let f = Fixture::new("mp_cost_access_put").await;
        let p = EventCase::MachineCapabilitiesPut.prepare(&f).await;
        f.reset_monitor();
        REQUEST
            .scope((), Box::pin(EventCase::MachineCapabilitiesPut.call(&f, &p)))
            .await
            .unwrap();
        check_single_transaction_ends_with_intent(
            "machine_access::put",
            &f,
            &[
                ("find", AGENTS),
                ("update", AGENTS),
                ("insert", machine_model::OUTBOX),
                (
                    "find",
                    crate::models::assistant_conversation::COLLECTION_NAME,
                ),
                ("update", ACKS),
                (
                    "update",
                    crate::models::assistant_notification::COLLECTION_NAME,
                ),
                (
                    "find",
                    crate::models::assistant_agent_credential::COLLECTION_NAME,
                ),
                ("find", API_KEYS),
                ("find", API_KEYS),
                ("update", API_KEYS),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
            37,
        );
        f.drop().await;
    }

    // 2. machine_access::native (narrowing, no card/auto-allow receipt)
    {
        let f = Fixture::new("mp_cost_access_native").await;
        let (chat, node) = setup_machine_env(&f).await;
        f.reset_monitor();
        let (_, is_err) = REQUEST
            .scope(
                (),
                Box::pin(machine_access::native(
                    &f.state,
                    &chat,
                    &json!({
                        "machine": node.id,
                        "selection": Selection {
                            mode: None,
                            expected_revision: 1,
                            capabilities: Capabilities::default(),
                            saved_login_ids: None,
                        }
                    }),
                )),
            )
            .await
            .unwrap();
        assert!(!is_err);
        check_single_transaction_ends_with_intent(
            "machine_access::native",
            &f,
            &[
                ("find", AGENTS),
                ("update", AGENTS),
                ("insert", machine_model::OUTBOX),
                (
                    "find",
                    crate::models::assistant_conversation::COLLECTION_NAME,
                ),
                ("update", ACKS),
                (
                    "update",
                    crate::models::assistant_notification::COLLECTION_NAME,
                ),
                (
                    "find",
                    crate::models::assistant_agent_credential::COLLECTION_NAME,
                ),
                ("find", API_KEYS),
                ("find", API_KEYS),
                ("update", API_KEYS),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
            41,
        );
        f.drop().await;
    }

    // 3. machine_access::decide_and_apply_human_context (2 intents batched in 1 insert)
    {
        let f = Fixture::new("mp_cost_context_card").await;
        let p = EventCase::MachineContextCard.prepare(&f).await;
        f.clear_intents().await;
        f.reset_monitor();
        REQUEST
            .scope((), Box::pin(EventCase::MachineContextCard.call(&f, &p)))
            .await
            .unwrap();
        check_single_transaction_ends_with_intent(
            "machine_access::decide_and_apply_human_context",
            &f,
            &[
                ("find", ACKS),
                (
                    "find",
                    crate::models::assistant_conversation::COLLECTION_NAME,
                ),
                ("find", "personal_owner_write_fences"),
                ("update", "personal_owner_write_fences"),
                ("find", crate::models::service_account::COLLECTION_NAME),
                (
                    "update",
                    crate::models::assistant_agent_credential::COLLECTION_NAME,
                ),
                (
                    "findAndModify",
                    crate::models::assistant_conversation::COLLECTION_NAME,
                ),
                ("find", API_KEYS),
                ("update", ACKS),
                (
                    "update",
                    crate::models::assistant_notification::COLLECTION_NAME,
                ),
                ("update", ACKS),
                ("find", AGENTS),
                ("update", machine_model::CONTEXTS),
                ("update", AGENTS),
                ("insert", machine_model::OUTBOX),
                ("update", machine_model::OUTBOX),
                (
                    "find",
                    crate::models::assistant_conversation::COLLECTION_NAME,
                ),
                ("update", ACKS),
                (
                    "update",
                    crate::models::assistant_notification::COLLECTION_NAME,
                ),
                (
                    "find",
                    crate::models::assistant_agent_credential::COLLECTION_NAME,
                ),
                ("find", API_KEYS),
                ("find", API_KEYS),
                ("update", API_KEYS),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
            40,
        );
        assert_eq!(f.rows(INTENTS).await.len(), 2);
        f.drop().await;
    }

    // 4. saved_logins::create
    {
        let f = Fixture::new("mp_cost_sl_create").await;
        let p = EventCase::SavedLoginCreate.prepare(&f).await;
        f.reset_monitor();
        REQUEST
            .scope((), Box::pin(EventCase::SavedLoginCreate.call(&f, &p)))
            .await
            .unwrap();
        check_single_transaction_ends_with_intent(
            "saved_logins::create",
            &f,
            &[
                ("find", "personal_owner_write_fences"),
                ("update", "personal_owner_write_fences"),
                ("find", crate::models::service_account::COLLECTION_NAME),
                ("insert", SAVED_LOGINS),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
            6,
        );
        f.drop().await;
    }

    // 5. saved_logins::replace
    {
        let f = Fixture::new("mp_cost_sl_replace").await;
        let p = EventCase::SavedLoginReplace.prepare(&f).await;
        f.reset_monitor();
        REQUEST
            .scope((), Box::pin(EventCase::SavedLoginReplace.call(&f, &p)))
            .await
            .unwrap();
        check_single_transaction_ends_with_intent(
            "saved_logins::replace",
            &f,
            &[
                ("find", "personal_owner_write_fences"),
                ("update", "personal_owner_write_fences"),
                ("find", crate::models::service_account::COLLECTION_NAME),
                ("update", SAVED_LOGINS),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
            8,
        );
        f.drop().await;
    }

    // 6. saved_logins::delete
    {
        let f = Fixture::new("mp_cost_sl_delete").await;
        let p = EventCase::SavedLoginDelete.prepare(&f).await;
        f.reset_monitor();
        REQUEST
            .scope((), Box::pin(EventCase::SavedLoginDelete.call(&f, &p)))
            .await
            .unwrap();
        check_single_transaction_ends_with_intent(
            "saved_logins::delete",
            &f,
            &[
                ("delete", SAVED_LOGINS),
                ("find", machine_model::CONTEXTS),
                ("update", AGENTS),
                ("update", ACKS),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
            7,
        );
        f.drop().await;
    }

    // 7. machine_external_grant::put_key (create)
    {
        let f = Fixture::new("mp_cost_grant_key_create").await;
        let p = EventCase::ExternalGrantCreate.prepare(&f).await;
        f.reset_monitor();
        REQUEST
            .scope((), Box::pin(EventCase::ExternalGrantCreate.call(&f, &p)))
            .await
            .unwrap();
        check_single_transaction_ends_with_intent(
            "machine_external_grant::put_key(create)",
            &f,
            &[
                ("find", USERS),
                ("update", USERS),
                ("find", NODES),
                ("update", NODES),
                ("find", API_KEYS),
                (
                    "find",
                    crate::models::assistant_agent_credential::COLLECTION_NAME,
                ),
                (
                    "find",
                    crate::models::assistant_conversation::COLLECTION_NAME,
                ),
                ("update", API_KEYS),
                ("find", EXT_GRANTS),
                ("find", USERS),
                ("update", USERS),
                ("insert", EXT_GRANTS),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
            14,
        );
        f.drop().await;
    }

    // 8. machine_external_grant::put_key (edit)
    {
        let f = Fixture::new("mp_cost_grant_key_edit").await;
        let p = EventCase::ExternalGrantRevoke.prepare(&f).await;
        f.reset_monitor();
        let _ = REQUEST
            .scope(
                (),
                machine_external_grant::put_key(
                    State(f.state.clone()),
                    p.auth.clone(),
                    Path(p.key_id.clone().unwrap()),
                    Json(machine_external_grant::KeyGrantPut {
                        expected_revision: Some(1),
                        expected_grant_id: p.grant_id.clone(),
                        expected_state_version: 2,
                        selection: grant_selection(p.node_id.as_deref().unwrap(), false),
                    }),
                ),
            )
            .await
            .unwrap();
        check_single_transaction_ends_with_intent(
            "machine_external_grant::put_key(edit)",
            &f,
            &[
                ("find", EXT_GRANTS),
                ("find", USERS),
                ("update", USERS),
                ("find", NODES),
                ("update", NODES),
                ("find", USERS),
                ("update", USERS),
                ("find", API_KEYS),
                (
                    "find",
                    crate::models::assistant_agent_credential::COLLECTION_NAME,
                ),
                (
                    "find",
                    crate::models::assistant_conversation::COLLECTION_NAME,
                ),
                ("update", API_KEYS),
                ("find", API_KEYS),
                (
                    "find",
                    crate::models::assistant_agent_credential::COLLECTION_NAME,
                ),
                (
                    "find",
                    crate::models::assistant_conversation::COLLECTION_NAME,
                ),
                ("update", EXT_GRANTS),
                ("update", machine_model::OUTBOX),
                ("update", "machine_confirmations"),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
            20,
        );
        f.drop().await;
    }

    // 9. machine_external_grant::revoke_key
    {
        let f = Fixture::new("mp_cost_grant_key_revoke").await;
        let p = EventCase::ExternalGrantRevoke.prepare(&f).await;
        f.reset_monitor();
        REQUEST
            .scope((), Box::pin(EventCase::ExternalGrantRevoke.call(&f, &p)))
            .await
            .unwrap();
        check_single_transaction_ends_with_intent(
            "machine_external_grant::revoke_key",
            &f,
            &[
                ("find", USERS),
                ("update", USERS),
                ("find", EXT_GRANTS),
                ("update", EXT_GRANTS),
                ("update", machine_model::OUTBOX),
                ("update", "machine_confirmations"),
                ("find", EXT_GRANTS),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
            10,
        );
        f.drop().await;
    }

    // 10. machine_external_grant::put_oauth
    {
        let f = Fixture::new("mp_cost_grant_oauth_edit").await;
        let node = test_node(&f.owner, true);
        f.state
            .db
            .collection::<Node>(NODES)
            .insert_one(&node)
            .await
            .unwrap();
        let (client_id, grant) = setup_oauth_grant(&f, &node.id).await;
        f.reset_monitor();
        let _ = REQUEST
            .scope(
                (),
                machine_external_grant::put_oauth(
                    State(f.state.clone()),
                    f.auth(),
                    Path(client_id),
                    Json(machine_external_grant::OAuthGrantPut {
                        expected_revision: grant.revision,
                        expected_grant_id: grant.id,
                        selection: grant_selection(&node.id, false),
                    }),
                ),
            )
            .await
            .unwrap();
        check_single_transaction_ends_with_intent(
            "machine_external_grant::put_oauth",
            &f,
            &[
                ("find", EXT_GRANTS),
                ("find", USERS),
                ("update", USERS),
                ("find", NODES),
                ("update", NODES),
                ("find", USERS),
                ("update", USERS),
                ("find", crate::models::oauth_client::COLLECTION_NAME),
                ("update", crate::models::oauth_client::COLLECTION_NAME),
                ("find", crate::models::consent::COLLECTION_NAME),
                ("update", crate::models::consent::COLLECTION_NAME),
                ("find", crate::models::consent::COLLECTION_NAME),
                ("update", EXT_GRANTS),
                ("update", machine_model::OUTBOX),
                ("update", "machine_confirmations"),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
            18,
        );
        f.drop().await;
    }

    // 11. machine_external_grant::revoke_oauth
    {
        let f = Fixture::new("mp_cost_grant_oauth_revoke").await;
        let node = test_node(&f.owner, true);
        f.state
            .db
            .collection::<Node>(NODES)
            .insert_one(&node)
            .await
            .unwrap();
        let (client_id, grant) = setup_oauth_grant(&f, &node.id).await;
        f.reset_monitor();
        let _ = REQUEST
            .scope(
                (),
                machine_external_grant::revoke_oauth(
                    State(f.state.clone()),
                    f.auth(),
                    Path(client_id),
                    Json(machine_external_grant::GrantRevoke {
                        expected_revision: grant.revision,
                        expected_grant_id: grant.id,
                    }),
                ),
            )
            .await
            .unwrap();
        check_single_transaction_ends_with_intent(
            "machine_external_grant::revoke_oauth",
            &f,
            &[
                ("find", USERS),
                ("update", USERS),
                ("find", EXT_GRANTS),
                ("update", EXT_GRANTS),
                ("update", machine_model::OUTBOX),
                ("update", "machine_confirmations"),
                ("find", EXT_GRANTS),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
            10,
        );
        f.drop().await;
    }

    // 12. node_admin::machine_settings
    {
        let f = Fixture::new("mp_cost_settings").await;
        let p = EventCase::MachineSettings.prepare(&f).await;
        f.reset_monitor();
        REQUEST
            .scope((), Box::pin(EventCase::MachineSettings.call(&f, &p)))
            .await
            .unwrap();
        check_single_transaction_ends_with_intent(
            "node_admin::machine_settings",
            &f,
            &[
                ("update", NODES),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
            5,
        );
        f.drop().await;
    }

    // 13. machine_setup::decide
    {
        let f = Fixture::new("mp_cost_setup_decide").await;
        let p = EventCase::MachinePairingDecide.prepare(&f).await;
        f.reset_monitor();
        REQUEST
            .scope((), Box::pin(EventCase::MachinePairingDecide.call(&f, &p)))
            .await
            .unwrap();
        check_single_transaction_ends_with_intent(
            "machine_setup::decide",
            &f,
            &[
                ("findAndModify", SETUPS),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
            5,
        );
        f.drop().await;
    }

    // 14. machine_setup::pair_tool (pairing+watch+intent tx, then Autopilot auto-allow receipt tx)
    {
        let f = Fixture::new("mp_cost_pair_tool").await;
        let (chat, _) = setup_machine_env(&f).await;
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
        let pair = machine_setup_service::initiate(
            &f.state.db,
            f.state.auth_device_hmac_key.as_slice(),
            "tool-box",
            "linux",
            "127.0.0.1",
            vec!["shell".into()],
        )
        .await
        .unwrap();
        f.reset_monitor();
        let (_, is_err) = REQUEST
            .scope(
                (),
                Box::pin(machine_setup::pair_tool(
                    &f.state,
                    &chat,
                    &json!({"code": pair.code}),
                )),
            )
            .await
            .unwrap();
        assert!(!is_err);
        let MonitorSnapshot {
            commands,
            transaction_commands: tx_cmds,
        } = f.snapshot_monitor();
        let pairing_tx = &tx_cmds[..4];
        assert!(
            pairing_tx
                .iter()
                .all(|(_, _, sid, num)| sid == &pairing_tx[0].2 && num == &pairing_tx[0].3)
        );
        assert_eq!(
            pairing_tx
                .iter()
                .map(|(c, coll, _, _)| (c.as_str(), coll.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("findAndModify", SETUPS),
                ("update", WATCHES),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ]
        );
        assert_eq!(commands.len(), 15, "{commands:?}");
        println!(
            "AUDIT_COST producer=machine_setup::pair_tool total_cmds={} pairing_tx_cmds=4 commands={commands:?}",
            commands.len()
        );
        f.drop().await;
    }

    // 15. machine_update::start (machine_update_service::begin)
    {
        let f = Fixture::new("mp_cost_update_start").await;
        let p = EventCase::MachineUpdateStart.prepare(&f).await;
        f.reset_monitor();
        REQUEST
            .scope((), Box::pin(EventCase::MachineUpdateStart.call(&f, &p)))
            .await
            .unwrap();
        check_single_transaction_ends_with_intent(
            "machine_update::start",
            &f,
            &[
                ("findAndModify", UPDATES),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
            11,
        );
        f.drop().await;
    }

    // 16. platform_binding::approve
    {
        let f = Fixture::new("mp_cost_pb_approve").await;
        let p = EventCase::PlatformBindingApprove.prepare(&f).await;
        f.reset_monitor();
        REQUEST
            .scope((), Box::pin(EventCase::PlatformBindingApprove.call(&f, &p)))
            .await
            .unwrap();
        check_single_transaction_ends_with_intent(
            "platform_binding::approve",
            &f,
            &[
                ("update", USERS),
                ("find", BINDING_REQUESTS),
                ("findAndModify", BOT_CONFIGS),
                ("find", BINDINGS),
                ("findAndModify", BINDING_REQUESTS),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
            13,
        );
        f.drop().await;
    }

    // 17. platform_binding::deny
    {
        let f = Fixture::new("mp_cost_pb_deny").await;
        let p = EventCase::PlatformBindingDeny.prepare(&f).await;
        f.reset_monitor();
        REQUEST
            .scope((), Box::pin(EventCase::PlatformBindingDeny.call(&f, &p)))
            .await
            .unwrap();
        check_single_transaction_ends_with_intent(
            "platform_binding::deny",
            &f,
            &[
                ("update", USERS),
                ("find", BINDING_REQUESTS),
                ("findAndModify", BOT_CONFIGS),
                ("find", BINDINGS),
                ("findAndModify", BINDING_REQUESTS),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
            13,
        );
        f.drop().await;
    }

    // 18. platform_binding::revoke
    {
        let f = Fixture::new("mp_cost_pb_revoke").await;
        let p = EventCase::PlatformBindingRevoke.prepare(&f).await;
        f.reset_monitor();
        REQUEST
            .scope((), Box::pin(EventCase::PlatformBindingRevoke.call(&f, &p)))
            .await
            .unwrap();
        check_single_transaction_ends_with_intent(
            "platform_binding::revoke",
            &f,
            &[
                ("update", USERS),
                ("find", BINDINGS),
                ("update", BINDINGS),
                ("update", BINDING_REQUESTS),
                ("update", crate::models::platform_setup::COLLECTION_NAME),
                ("insert", INTENTS),
                ("commitTransaction", ""),
            ],
            7,
        );
        f.drop().await;
    }
}

#[tokio::test]
async fn unchanged_hot_path_command_counts() {
    // 1. machine_access_service::authorize
    {
        let f = Fixture::new("mp_hot_authorize").await;
        let (chat, node) = setup_machine_env(&f).await;
        f.reset_monitor();
        REQUEST
            .scope(
                (),
                Box::pin(access::authorize(
                    &f.state.db,
                    &chat,
                    &node,
                    Operation::Exec,
                    &json!({}),
                )),
            )
            .await
            .unwrap();
        let MonitorSnapshot {
            commands,
            transaction_commands: tx_cmds,
        } = f.snapshot_monitor();
        println!("HOT_PATH machine_access::authorize cmds={commands:?}");
        assert!(tx_cmds.is_empty());
        assert!(!commands.iter().any(|(_, c)| c == INTENTS));
        assert_eq!(commands.len(), 2, "{commands:?}");
        f.drop().await;
    }

    // 2. machine_external_grant_service::evaluate_validity
    {
        let f = Fixture::new("mp_hot_ext_validity").await;
        ext_grants::create_indexes(&f.state.db).await.unwrap();
        let key = insert_key(&f).await;
        let node = test_node(&f.owner, true);
        f.state
            .db
            .collection::<Node>(NODES)
            .insert_one(&node)
            .await
            .unwrap();
        let grant = ext_grants::approve_api_key(
            &f.state.db,
            &f.owner,
            &key.id,
            key.state_version,
            &grant_selection(&node.id, true),
        )
        .await
        .unwrap();
        f.reset_monitor();
        let validity = REQUEST
            .scope(
                (),
                ext_grants::evaluate_validity(
                    &f.state.db,
                    &f.owner,
                    &ext_grants::SourceReference::ApiKey { api_key_id: key.id },
                    Some(&grant),
                ),
            )
            .await
            .unwrap();
        assert!(validity.combined);
        let MonitorSnapshot {
            commands,
            transaction_commands: _,
        } = f.snapshot_monitor();
        println!("HOT_PATH machine_external_grant::evaluate_validity cmds={commands:?}");
        assert!(!commands.iter().any(|(_, c)| c == INTENTS));
        assert!(!commands.iter().any(|(cmd, _)| matches!(
            cmd.as_str(),
            "insert" | "update" | "delete" | "commitTransaction"
        )));
        assert_eq!(
            commands,
            vec![
                ("find".into(), EXT_GRANTS.into()),
                ("find".into(), USERS.into()),
                ("find".into(), API_KEYS.into()),
                (
                    "find".into(),
                    crate::models::assistant_agent_credential::COLLECTION_NAME.into()
                ),
                (
                    "find".into(),
                    crate::models::assistant_conversation::COLLECTION_NAME.into()
                ),
                ("abortTransaction".into(), "".into()),
            ]
        );
        f.drop().await;
    }

    // 3. node_service::get_node_by_id
    {
        let f = Fixture::new("mp_hot_node_lookup").await;
        let node = test_node(&f.owner, true);
        f.state
            .db
            .collection::<Node>(NODES)
            .insert_one(&node)
            .await
            .unwrap();
        f.reset_monitor();
        let found = REQUEST
            .scope((), node_service::get_node_by_id(&f.state.db, &node.id))
            .await
            .unwrap();
        assert!(found.is_some());
        let MonitorSnapshot {
            commands,
            transaction_commands: tx_cmds,
        } = f.snapshot_monitor();
        println!("HOT_PATH node_service::get_node_by_id cmds={commands:?}");
        assert!(tx_cmds.is_empty());
        assert_eq!(commands, vec![("find".into(), NODES.into())]);
        f.drop().await;
    }

    // 4. platform_binding_service::preview
    {
        let f = Fixture::new("mp_hot_pb_preview").await;
        let profile = setup_platform_bot(&f).await;
        let (_, code) = platform_binding_service::begin(
            &f.state.db,
            f.state.auth_device_hmac_key.as_slice(),
            &profile,
            "700",
            "700",
            100,
        )
        .await
        .unwrap();
        f.reset_monitor();
        let row = REQUEST
            .scope(
                (),
                platform_binding_service::preview(
                    &f.state.db,
                    f.state.auth_device_hmac_key.as_slice(),
                    &code,
                ),
            )
            .await
            .unwrap();
        assert_eq!(row.platform_config_id, profile.id);
        let MonitorSnapshot {
            commands,
            transaction_commands: tx_cmds,
        } = f.snapshot_monitor();
        println!("HOT_PATH platform_binding::preview cmds={commands:?}");
        assert!(tx_cmds.is_empty());
        assert_eq!(
            commands,
            vec![
                ("find".into(), BINDING_REQUESTS.into()),
                ("find".into(), BOT_CONFIGS.into()),
            ]
        );
        f.drop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saved_login_delete_concurrent_loser_returns_404_with_no_audit_or_cleanup() {
    let f = Fixture::new("mp_race_sl_delete").await;
    let (chat, _) = setup_machine_env(&f).await;
    let login = saved_login_service::put(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        &f.owner,
        None,
        saved_login_input("race-login"),
    )
    .await
    .unwrap();
    f.state
        .db
        .collection::<Document>(AGENTS)
        .update_one(
            doc! {"_id": &chat.agent_id},
            doc! {"$set": {"saved_login_ids": [&login.id]}},
        )
        .await
        .unwrap();
    let ack_id = Uuid::new_v4().to_string();
    let now = bson::DateTime::now();
    f.state
        .db
        .collection::<Document>(ACKS)
        .insert_one(doc! {
            "_id": &ack_id,
            "user_id": &f.owner,
            "conversation_id": &chat.conversation_id,
            "kind": "saved_login",
            "service_id": &login.id,
            "status": "pending",
            "summary": "Use saved login",
            "decider": "owner",
            "created_at": now,
            "expires_at": bson::DateTime::from_chrono(Utc::now() + chrono::Duration::minutes(10)),
        })
        .await
        .unwrap();
    f.state
        .db
        .collection::<Document>(INTENTS)
        .delete_many(doc! {})
        .await
        .unwrap();

    let other_db = connect_transaction_test_database("mp_race_sl_winner").await;
    let winner_coll = other_db
        .client()
        .database(f.state.db.name())
        .collection::<Document>(SAVED_LOGINS);
    let login_id = login.id.clone();
    f.reset_monitor();
    f.monitor.lock().unwrap().before_write = Some(InterleavedWrite {
        command: "delete",
        collection: SAVED_LOGINS,
        action: Box::new(move || {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    winner_coll
                        .delete_one(doc! {"_id": &login_id})
                        .await
                        .unwrap();
                });
            });
        }),
    });

    let err = REQUEST
        .scope(
            (),
            saved_logins::delete(State(f.state.clone()), f.auth(), Path(login.id.clone())),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, AppError::NotFound(_)),
        "concurrent delete loser must get 404, got {err:?}"
    );
    assert!(
        f.rows(INTENTS).await.is_empty(),
        "concurrent delete loser must emit no audit intent"
    );
    let agent = f
        .state
        .db
        .collection::<Document>(AGENTS)
        .find_one(doc! {"_id": &chat.agent_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        agent.get_array("saved_login_ids").unwrap(),
        &vec![bson::Bson::String(login.id.clone())],
        "loser must not run agent saved_login_ids cleanup"
    );
    let ack = f
        .state
        .db
        .collection::<Document>(ACKS)
        .find_one(doc! {"_id": &ack_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ack.get_str("status"),
        Ok("pending"),
        "loser must not expire pending saved_login acknowledgements"
    );
    drop_test_database(&other_db).await;
    f.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn machine_settings_concurrent_delete_loser_returns_404_with_no_audit() {
    let f = Fixture::new("mp_race_settings").await;
    let node = test_node(&f.owner, true);
    f.state
        .db
        .collection::<Node>(NODES)
        .insert_one(&node)
        .await
        .unwrap();

    let other_db = connect_transaction_test_database("mp_race_settings_winner").await;
    let winner_coll = other_db
        .client()
        .database(f.state.db.name())
        .collection::<Document>(NODES);
    let node_id = node.id.clone();
    f.reset_monitor();
    f.monitor.lock().unwrap().before_write = Some(InterleavedWrite {
        command: "update",
        collection: NODES,
        action: Box::new(move || {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    winner_coll
                        .update_one(doc! {"_id": &node_id}, doc! {"$set": {"is_active": false}})
                        .await
                        .unwrap();
                });
            });
        }),
    });

    let body: node_admin::MachineSettingsRequest = serde_json::from_value(json!({
        "machine_confirm": "changes",
        "allow_single_user_saved_logins": true,
        "acknowledge_single_user_risk": true,
    }))
    .unwrap();
    let err = REQUEST
        .scope(
            (),
            node_admin::machine_settings(
                State(f.state.clone()),
                f.auth(),
                Path(node.id.clone()),
                Json(body),
            ),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, AppError::NodeNotFound(_)),
        "concurrent node delete loser must get 404 NodeNotFound, got {err:?}"
    );
    assert!(
        f.rows(INTENTS).await.is_empty(),
        "concurrent machine_settings loser must emit no audit intent"
    );
    let stored = f
        .state
        .db
        .collection::<Node>(NODES)
        .find_one(doc! {"_id": &node.id})
        .await
        .unwrap()
        .unwrap();
    assert!(!stored.is_active);
    assert!(!stored.allow_single_user_saved_logins);
    assert_eq!(
        stored.machine_confirm,
        nyxid_machine::Confirmation::default()
    );
    drop_test_database(&other_db).await;
    f.drop().await;
}

mod receipt_regression;
