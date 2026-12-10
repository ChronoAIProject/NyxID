use crate::{
    AppState,
    errors::AppError,
    handlers::{machine_access, machine_update, saved_logins},
    models::{
        api_key::{ApiKey, COLLECTION_NAME as API_KEYS},
        assistant_agent::{AssistantAgent, COLLECTION_NAME as AGENTS},
        consent::{COLLECTION_NAME as CONSENTS, Consent},
        machine_access::{self as machine_model, Selection},
        machine_external_grant::COLLECTION_NAME as EXT_GRANTS,
        machine_setup::{COLLECTION_NAME as SETUPS, Choices as MachineSetupChoices, MachineSetup},
        machine_update::{
            ATTEMPTS_COLLECTION_NAME as UPDATE_ATTEMPTS, COLLECTION_NAME as UPDATES, MachineUpdate,
        },
        node::{COLLECTION_NAME as NODES, Node, NodeMetadata, NodeStatus},
        org_membership::{MemberScopeSource, OrgRole},
        platform_binding::{
            COLLECTION_NAME as BINDINGS, PlatformBinding, REQUESTS as BINDING_REQUESTS,
        },
        platform_bot_config::{
            COLLECTION_NAME as BOT_CONFIGS, PlatformBotConfig, PlatformExecutionProfile,
        },
        platform_bot_runtime_controls::{
            COLLECTION_NAME as RUNTIME_CONTROLS, PlatformBotRuntimeControls,
        },
        platform_entry_projection::{StoredEntryIdentity, StoredSenderIdentity},
        platform_manager_ingress::COLLECTION_NAME as MANAGER_INGRESS,
        platform_personal_binding::{
            COLLECTION_NAME as PERSONAL_BINDINGS, PersonalBindingState, PlatformPersonalBinding,
        },
        saved_login::{COLLECTION_NAME as SAVED_LOGINS, SavedLogin},
        user::{COLLECTION_NAME as USERS, User, UserType},
    },
    mw::auth::AuthUser,
    services::{
        admin_user_service, api_key_mutation_service,
        assistant_authority_tests::{chat_for_row, new_orchestrator},
        assistant_nyxagent,
        assistant_team_service::{self, CreateRequest, GrantTargets},
        audit_chain_service, audit_service, consent_service, feature_flag_service, key_service,
        machine_access_service as access, machine_external_grant_service as ext_grants,
        machine_oauth_consent_service, machine_update_service, node_service, nyxbot_watch_service,
        oauth_client_service, org_service, platform_binding_service,
        platform_bot_runtime_control_service, platform_link_intent_service,
        platform_manager_command_service,
        platform_manager_contract::{OriginalManagerCommand, TurnInput},
        platform_manager_dispatch_service, platform_manager_ingress_service,
        platform_manager_transport, platform_personal_binding_service, saved_login_service,
        security_effect_service, security_readiness_service,
    },
    test_utils::{
        connect_transaction_test_database, connect_transaction_test_database_with_command_handler,
        drop_test_database, init_test_audit_chain_hmac_key, test_app_state, test_auth_user,
        test_user,
    },
};
use axum::{
    Json,
    extract::{Path, Query, State},
};
use bson::{Document, doc};
use chrono::{Duration, Utc};
use futures::{FutureExt, TryStreamExt};
use mongodb::event::{EventHandler, command::CommandEvent};
use nyxid_machine::{
    MachineProfile, authority::Capabilities, context::Choice, update::Installation,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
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
    saw_abort: bool,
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

fn expect_err<T, E>(res: Result<T, E>) -> E {
    match res {
        Err(e) => e,
        Ok(_) => panic!("expected Err, got Ok"),
    }
}

fn assert_stopped<T>(res: Result<T, Box<dyn std::any::Any + Send>>) {
    let err = expect_err(res);
    assert!(
        err.is::<ProcessStopped>(),
        "process must stop right after commitTransaction majority ack"
    );
}

struct MonitorSnapshot {
    commands: Vec<(String, String)>,
    transaction_commands: Vec<(String, String, Document, i64)>,
    saw_abort: bool,
}

struct Fixture {
    state: AppState,
    owner: String,
    monitor: Arc<Mutex<Monitor>>,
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
                        if e.command_name == "abortTransaction" {
                            m.saw_abort = true;
                        }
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

    fn auth_for(&self, user_id: &str) -> AuthUser {
        let mut auth = test_auth_user(user_id);
        auth.ip_address = Some("192.0.2.77".into());
        auth.user_agent = Some("MachineFollowupsAudit/1.0".into());
        auth
    }

    fn auth(&self) -> AuthUser {
        self.auth_for(&self.owner)
    }

    async fn rows(&self, collection: &str) -> Vec<Document> {
        self.state
            .db
            .collection::<Document>(collection)
            .find(doc! {})
            .sort(doc! {"_id": 1})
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

    async fn clear_intents(&self) {
        self.state
            .db
            .collection::<Document>(INTENTS)
            .delete_many(doc! {})
            .await
            .unwrap();
    }

    fn reset_monitor(&self) {
        let mut m = self.monitor.lock().unwrap();
        m.commands.clear();
        m.transaction_commands.clear();
        m.saw_abort = false;
        m.stop_after_commit = false;
        m.stop_on_ack = None;
        m.before_write = None;
    }

    fn snapshot_monitor(&self) -> MonitorSnapshot {
        let m = self.monitor.lock().unwrap();
        MonitorSnapshot {
            commands: m.commands.clone(),
            transaction_commands: m.transaction_commands.clone(),
            saw_abort: m.saw_abort,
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

    async fn drop(self) {
        drop_test_database(&self.state.db).await;
    }
}

#[derive(Clone)]
enum ExpectedActor {
    Full(Box<AuthUser>),
    UserOnly(String),
    System,
}

struct ExpectedEvent {
    event_type: &'static str,
    actor: ExpectedActor,
    metadata: Value,
}

async fn relay_twice_and_assert_parity(
    f: &Fixture,
    intents: &[Document],
    expected: &[ExpectedEvent],
) {
    let db = &f.state.db;
    assert_eq!(
        intents.len(),
        expected.len(),
        "unexpected intent count: got {intents:?}"
    );
    let event_types: Vec<&str> = expected.iter().map(|e| e.event_type).collect();
    let prior_ids: std::collections::HashSet<String> = f
        .audit_rows_for(&event_types)
        .await
        .into_iter()
        .filter_map(|row| row.get_str("_id").ok().map(str::to_owned))
        .collect();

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

    let verify = audit_chain_service::verify_chain(
        db,
        f.state.audit_chain_hmac_key.as_slice(),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        verify.status,
        audit_chain_service::AuditChainStatus::Ok,
        "audit chain must remain valid: {verify:?}"
    );

    let mut remaining_actual: Vec<Document> = f
        .audit_rows_for(&event_types)
        .await
        .into_iter()
        .filter(|row| {
            row.get_str("_id")
                .ok()
                .is_none_or(|id| !prior_ids.contains(id))
        })
        .collect();
    assert_eq!(
        remaining_actual.len(),
        expected.len(),
        "replay must not create duplicate audit rows"
    );

    let mut remaining_intents = intents.to_vec();
    for exp in expected {
        let exp_meta_bson = bson::to_bson(&exp.metadata).unwrap();
        let intent_pos = remaining_intents
            .iter()
            .position(|row| {
                row.get_document("event").ok().is_some_and(|ev| {
                    ev.get_str("event_type") == Ok(exp.event_type)
                        && ev.get("event_data") == Some(&exp_meta_bson)
                })
            })
            .unwrap_or_else(|| {
                panic!(
                    "missing intent for {} metadata={}: remaining={remaining_intents:?}",
                    exp.event_type, exp.metadata
                )
            });
        let intent = remaining_intents.remove(intent_pos);

        let actual_pos = remaining_actual
            .iter()
            .position(|row| row.get_str("_id") == intent.get_str("_id"))
            .unwrap_or_else(|| {
                panic!(
                    "missing relayed audit row matching intent id {:?}",
                    intent.get_str("_id")
                )
            });
        let mut actual = remaining_actual.remove(actual_pos);
        assert!(actual.get_i64("seq").is_ok_and(|seq| seq >= 1));
        assert!(actual.get_str("entry_hash").is_ok());

        let written = match &exp.actor {
            ExpectedActor::Full(a) => {
                audit_service::notify_on_audit_write_for_user(exp.event_type, a.user_id.to_string())
            }
            ExpectedActor::UserOnly(u) => {
                audit_service::notify_on_audit_write_for_user(exp.event_type, u.clone())
            }
            ExpectedActor::System => audit_service::notify_on_audit_write(exp.event_type, None),
        };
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
            ExpectedActor::System => {
                audit_service::log_async(
                    db.clone(),
                    None,
                    exp.event_type.into(),
                    Some(exp.metadata.clone()),
                    None,
                    None,
                    None,
                    None,
                );
            }
        }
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

fn test_node(owner: &str, updater_ready: bool) -> Node {
    let now = Utc::now();
    Node {
        id: Uuid::new_v4().to_string(),
        user_id: owner.to_owned(),
        name: "followup-machine".into(),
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

async fn insert_user_key(f: &Fixture, owner: &str) -> ApiKey {
    let key: ApiKey = bson::from_document(doc! {
        "_id": Uuid::new_v4().to_string(),
        "user_id": owner,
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

async fn create_oauth_client(f: &Fixture, owner: &str) -> String {
    let (client, _) = oauth_client_service::create_client(
        &f.state.db,
        "Followup OAuth client",
        &["https://example.invalid/callback".into()],
        "public",
        owner,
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
    client.id
}

async fn prepare_oauth_machine_approval(
    f: &Fixture,
    user_id: &str,
    client_id: &str,
    node_id: &str,
    files: bool,
) -> machine_oauth_consent_service::MachineConsentApproval {
    let approval = machine_oauth_consent_service::MachineConsentApproval {
        request_id: Uuid::new_v4().to_string(),
        signed_request: format!("verified-test-consent-{}", Uuid::new_v4()),
    };
    machine_oauth_consent_service::prepare(
        &f.state.db,
        user_id,
        client_id,
        &approval.request_id,
        &approval.signed_request,
        &grant_selection(node_id, files),
    )
    .await
    .unwrap();
    approval
}

async fn setup_platform_bot(f: &Fixture, manager_bot_id: &str) -> PlatformBotConfig {
    let db = &f.state.db;
    platform_binding_service::ensure_indexes(db).await.unwrap();
    let now = Utc::now();
    let profile = PlatformBotConfig {
        id: Uuid::new_v4().to_string(),
        channel_bot_id: Uuid::new_v4().to_string(),
        manager_bot_id: manager_bot_id.to_owned(),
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

async fn approve_telegram_binding_request(
    f: &Fixture,
    profile: &PlatformBotConfig,
    user_id: &str,
    sender: &str,
    update_id: i64,
    replace_existing: bool,
) -> (String, String) {
    let (req, code) = platform_binding_service::begin(
        &f.state.db,
        f.state.auth_device_hmac_key.as_slice(),
        profile,
        sender,
        sender,
        update_id,
    )
    .await
    .unwrap();
    let actor = audit_service::AuditActor::from_auth_user(&f.auth_for(user_id));
    let decision = platform_binding_service::decide_for_actor(
        &f.state.db,
        f.state.auth_device_hmac_key.as_slice(),
        &actor,
        &code,
        &code,
        true,
        replace_existing,
    )
    .await
    .unwrap();
    (
        req.id,
        decision.confirmation_code.unwrap().as_str().to_owned(),
    )
}

async fn setup_org_with_two_admins(f: &Fixture) -> (String, String, String) {
    let db = &f.state.db;
    let org = org_service::create_org_user(db, "Followup Org", None, None)
        .await
        .unwrap();
    let backup_admin = Uuid::new_v4().to_string();
    db.collection::<User>(USERS)
        .insert_one(test_user(&backup_admin, UserType::Person))
        .await
        .unwrap();
    let actor_membership = org_service::create_membership(
        db,
        &org.id,
        &f.owner,
        OrgRole::Admin,
        MemberScopeSource::Inherit,
        None,
    )
    .await
    .unwrap();
    org_service::create_membership(
        db,
        &org.id,
        &backup_admin,
        OrgRole::Admin,
        MemberScopeSource::Inherit,
        None,
    )
    .await
    .unwrap();
    (org.id, actor_membership.id, backup_admin)
}

async fn enable_machine_flags(f: &Fixture) {
    let db = &f.state.db;
    security_readiness_service::ready_test_replica(db).await;
    assistant_nyxagent::ensure_indexes(db).await.unwrap();
    access::ensure_indexes(db).await.unwrap();
    for flag in [access::FLAG, access::CONTEXT_FLAG, "assistant:org-agents"] {
        feature_flag_service::set_platform_override(
            db,
            flag,
            &feature_flag_service::FlagTarget::Global,
            true,
            &f.owner,
        )
        .await
        .unwrap();
    }
}

async fn materialize_agent_policy(f: &Fixture, agent_id: &str, node_id: &str) {
    let policy = machine_model::Policy {
        version: 2,
        revision: 1,
        assignments: BTreeMap::from([(
            node_id.to_owned(),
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
    f.state
        .db
        .collection::<Document>(AGENTS)
        .update_one(
            doc! {"_id": agent_id},
            doc! {"$set": {"machine_access": bson::to_bson(&policy).unwrap(), "machine_node_ids": [node_id]}},
        )
        .await
        .unwrap();
}

// ============================================================================
// (a) External Machine grants: OAuth consent creation/re-approval + automatic
//     invalidations
// ============================================================================

#[tokio::test]
async fn external_grant_oauth_consent_death_replay_rollback_and_reapproval() {
    // 1. Fresh OAuth Machine grant: death on majority commit ack + replay twice + parity
    {
        let f = Fixture::new("mf_oauth_grant_death").await;
        ext_grants::create_indexes(&f.state.db).await.unwrap();
        let node = test_node(&f.owner, true);
        f.state
            .db
            .collection::<Node>(NODES)
            .insert_one(&node)
            .await
            .unwrap();
        let client_id = create_oauth_client(&f, &f.owner).await;
        let approval =
            prepare_oauth_machine_approval(&f, &f.owner, &client_id, &node.id, true).await;
        f.clear_intents().await;

        f.reset_monitor();
        f.monitor.lock().unwrap().stop_after_commit = true;
        let stopped = AssertUnwindSafe(REQUEST.scope(
            (),
            Box::pin(consent_service::grant_consent_with_machine(
                &f.state.db,
                &f.owner,
                &client_id,
                "openid proxy machine offline_access",
                false,
                Some(vec![]),
                Some(&approval),
            )),
        ))
        .catch_unwind()
        .await;
        assert!(
            stopped.unwrap_err().is::<ProcessStopped>(),
            "process must stop right after commitTransaction majority ack"
        );
        let snap = f.snapshot_monitor();
        let intent_inserts = snap
            .transaction_commands
            .iter()
            .filter(|(cmd, coll, _, _)| cmd == "insert" && coll == INTENTS)
            .count();
        assert_eq!(intent_inserts, 1);

        let grant = ext_grants::get_active_for_oauth(&f.state.db, &f.owner, &client_id)
            .await
            .unwrap()
            .expect("grant committed durably");
        assert!(
            f.audit_rows_for(&["machine_external_grant_changed"])
                .await
                .is_empty()
        );
        let intents = f.rows(INTENTS).await;
        relay_twice_and_assert_parity(
            &f,
            &intents,
            &[ExpectedEvent {
                event_type: "machine_external_grant_changed",
                actor: ExpectedActor::UserOnly(f.owner.clone()),
                metadata: json!({"grant_id": grant.id, "revision": grant.revision}),
            }],
        )
        .await;

        // 2. Re-approval via replace_incremental_consent_with_machine:
        //    consent_service invalidates the old OAuth grant ("consent_changed") and
        //    approve_oauth_in_session creates the replacement grant in the same majority tx.
        let consent = f
            .state
            .db
            .collection::<Consent>(CONSENTS)
            .find_one(doc! {"user_id": &f.owner, "client_id": &client_id})
            .await
            .unwrap()
            .unwrap();
        let approval2 =
            prepare_oauth_machine_approval(&f, &f.owner, &client_id, &node.id, false).await;
        f.clear_intents().await;
        f.reset_monitor();
        REQUEST
            .scope(
                (),
                Box::pin(consent_service::replace_incremental_consent_with_machine(
                    &f.state.db,
                    &consent,
                    "openid proxy machine offline_access profile",
                    vec![],
                    Some(&approval2),
                )),
            )
            .await
            .unwrap();
        let snap = f.snapshot_monitor();
        assert!(
            snap.transaction_commands.iter().all(|(_, _, sid, num)| {
                sid == &snap.transaction_commands[0].2 && num == &snap.transaction_commands[0].3
            }),
            "consent replacement and grant audit intents must share one transaction"
        );
        let new_grant = ext_grants::get_active_for_oauth(&f.state.db, &f.owner, &client_id)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(new_grant.id, grant.id);
        let intents = f.rows(INTENTS).await;
        relay_twice_and_assert_parity(
            &f,
            &intents,
            &[
                ExpectedEvent {
                    event_type: "machine_external_grant_invalidated",
                    actor: ExpectedActor::System,
                    metadata: json!({
                        "grant_id": grant.id,
                        "owner_user_id": f.owner,
                        "revision": grant.revision + 1,
                        "reason": "consent_changed",
                    }),
                },
                ExpectedEvent {
                    event_type: "machine_external_grant_changed",
                    actor: ExpectedActor::UserOnly(f.owner.clone()),
                    metadata: json!({"grant_id": new_grant.id, "revision": new_grant.revision}),
                },
            ],
        )
        .await;

        // 2b. Direct approve_oauth_in_session replacing an existing active OAuth grant batches
        //     both consent_reapproved invalidation and creation into ONE insert_many command.
        let mut consent2 = f
            .state
            .db
            .collection::<Consent>(CONSENTS)
            .find_one(doc! {"user_id": &f.owner, "client_id": &client_id})
            .await
            .unwrap()
            .unwrap();
        let next_rev = Uuid::new_v4().to_string();
        consent2.revision = Some(next_rev.clone());
        f.clear_intents().await;
        f.reset_monitor();
        let replaced_grant = REQUEST
            .scope((), async {
                let mut session = f.state.db.client().start_session().await.unwrap();
                session
                    .start_transaction()
                    .write_concern(mongodb::options::WriteConcern::majority())
                    .await
                    .unwrap();
                f.state
                    .db
                    .collection::<Document>(CONSENTS)
                    .update_one(
                        doc! {"_id": &consent2.id},
                        doc! {"$set": {"revision": &next_rev}},
                    )
                    .session(&mut session)
                    .await
                    .unwrap();
                let row = ext_grants::approve_oauth_in_session(
                    &f.state.db,
                    &f.owner,
                    &client_id,
                    &consent2,
                    &grant_selection(&node.id, true),
                    &mut session,
                )
                .await
                .unwrap();
                session.commit_transaction().await.unwrap();
                row
            })
            .await;
        let snap = f.snapshot_monitor();
        assert_eq!(
            snap.transaction_commands
                .iter()
                .filter(|(cmd, coll, _, _)| cmd == "insert" && coll == INTENTS)
                .count(),
            1,
            "approve_oauth_in_session must batch consent_reapproved invalidation + creation into one insert_many"
        );
        let intents = f.rows(INTENTS).await;
        relay_twice_and_assert_parity(
            &f,
            &intents,
            &[
                ExpectedEvent {
                    event_type: "machine_external_grant_invalidated",
                    actor: ExpectedActor::System,
                    metadata: json!({
                        "grant_id": new_grant.id,
                        "owner_user_id": f.owner,
                        "revision": new_grant.revision + 1,
                        "reason": "consent_reapproved",
                    }),
                },
                ExpectedEvent {
                    event_type: "machine_external_grant_changed",
                    actor: ExpectedActor::UserOnly(f.owner.clone()),
                    metadata: json!({"grant_id": replaced_grant.id, "revision": replaced_grant.revision}),
                },
            ],
        )
        .await;
        f.drop().await;
    }

    // 3. Rejected-intent validator rollback leaves consents & machine_external_grants unchanged
    {
        let f = Fixture::new("mf_oauth_grant_rb").await;
        ext_grants::create_indexes(&f.state.db).await.unwrap();
        let node = test_node(&f.owner, true);
        f.state
            .db
            .collection::<Node>(NODES)
            .insert_one(&node)
            .await
            .unwrap();
        let client_id = create_oauth_client(&f, &f.owner).await;
        let approval =
            prepare_oauth_machine_approval(&f, &f.owner, &client_id, &node.id, true).await;
        f.clear_intents().await;

        let consents_before = f.rows(CONSENTS).await;
        let grants_before = f.rows(EXT_GRANTS).await;
        f.reject_intents().await;
        let err = consent_service::grant_consent_with_machine(
            &f.state.db,
            &f.owner,
            &client_id,
            "openid proxy machine offline_access",
            false,
            Some(vec![]),
            Some(&approval),
        )
        .await;
        assert!(err.is_err());
        assert_eq!(f.rows(CONSENTS).await, consents_before);
        assert_eq!(f.rows(EXT_GRANTS).await, grants_before);
        assert!(f.rows(INTENTS).await.is_empty());
        f.drop().await;
    }
}

#[tokio::test]
async fn external_grant_api_key_expired_replacement_batches_invalidation_and_creation() {
    let f = Fixture::new("mf_apikey_expired_replace").await;
    ext_grants::create_indexes(&f.state.db).await.unwrap();
    let node = test_node(&f.owner, true);
    f.state
        .db
        .collection::<Node>(NODES)
        .insert_one(&node)
        .await
        .unwrap();
    let key = insert_user_key(&f, &f.owner).await;
    let old_grant = ext_grants::approve_api_key(
        &f.state.db,
        &f.owner,
        &key.id,
        key.state_version,
        &grant_selection(&node.id, true),
    )
    .await
    .unwrap();
    f.state
        .db
        .collection::<Document>(EXT_GRANTS)
        .update_one(
            doc! {"_id": &old_grant.id},
            doc! {"$set": {"expires_at": bson::DateTime::from_chrono(Utc::now() - Duration::minutes(5))}},
        )
        .await
        .unwrap();
    f.clear_intents().await;

    // Death test + single batched insert_many + replay parity
    let live_key = f
        .state
        .db
        .collection::<ApiKey>(API_KEYS)
        .find_one(doc! {"_id": &key.id})
        .await
        .unwrap()
        .unwrap();
    f.reset_monitor();
    f.monitor.lock().unwrap().stop_after_commit = true;
    let stopped = AssertUnwindSafe(REQUEST.scope(
        (),
        Box::pin(ext_grants::approve_api_key(
            &f.state.db,
            &f.owner,
            &live_key.id,
            live_key.state_version,
            &grant_selection(&node.id, false),
        )),
    ))
    .catch_unwind()
    .await;
    assert!(stopped.unwrap_err().is::<ProcessStopped>());
    let snap = f.snapshot_monitor();
    assert_eq!(
        snap.transaction_commands
            .iter()
            .filter(|(cmd, coll, _, _)| cmd == "insert" && coll == INTENTS)
            .count(),
        1,
        "expired replacement must batch invalidation and creation into one insert_many"
    );

    let new_grant = ext_grants::get_active_for_key(&f.state.db, &f.owner, &key.id)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(new_grant.id, old_grant.id);
    let intents = f.rows(INTENTS).await;
    relay_twice_and_assert_parity(
        &f,
        &intents,
        &[
            ExpectedEvent {
                event_type: "machine_external_grant_invalidated",
                actor: ExpectedActor::System,
                metadata: json!({
                    "grant_id": old_grant.id,
                    "owner_user_id": f.owner,
                    "revision": old_grant.revision + 1,
                    "reason": "grant_expired",
                }),
            },
            ExpectedEvent {
                event_type: "machine_external_grant_changed",
                actor: ExpectedActor::UserOnly(f.owner.clone()),
                metadata: json!({"grant_id": new_grant.id, "revision": new_grant.revision}),
            },
        ],
    )
    .await;
    f.drop().await;
}

#[tokio::test]
async fn external_grant_automatic_invalidations_death_replay_rollback_and_manual_revoke() {
    // (i) invalidate_api_key_in_session via key_service::delete_api_key, rotate_api_key, and
    //     api_key_mutation_service::update_one
    {
        let f = Fixture::new("mf_inv_apikey").await;
        ext_grants::create_indexes(&f.state.db).await.unwrap();
        let node = test_node(&f.owner, true);
        f.state
            .db
            .collection::<Node>(NODES)
            .insert_one(&node)
            .await
            .unwrap();

        // delete_api_key: death + replay + w: majority
        let key1 = insert_user_key(&f, &f.owner).await;
        let grant1 = ext_grants::approve_api_key(
            &f.state.db,
            &f.owner,
            &key1.id,
            key1.state_version,
            &grant_selection(&node.id, true),
        )
        .await
        .unwrap();
        f.clear_intents().await;
        f.reset_monitor();
        f.monitor.lock().unwrap().stop_after_commit = true;
        let stopped = AssertUnwindSafe(REQUEST.scope(
            (),
            Box::pin(key_service::delete_api_key(&f.state.db, &f.owner, &key1.id)),
        ))
        .catch_unwind()
        .await;
        assert_stopped(stopped);
        let intents = f.rows(INTENTS).await;
        relay_twice_and_assert_parity(
            &f,
            &intents,
            &[ExpectedEvent {
                event_type: "machine_external_grant_invalidated",
                actor: ExpectedActor::System,
                metadata: json!({
                    "grant_id": grant1.id,
                    "owner_user_id": f.owner,
                    "revision": grant1.revision + 1,
                    "reason": "api_key_security_changed",
                }),
            }],
        )
        .await;

        // rotate_api_key: w: majority + invalidation intent
        let key2 = insert_user_key(&f, &f.owner).await;
        let grant2 = ext_grants::approve_api_key(
            &f.state.db,
            &f.owner,
            &key2.id,
            key2.state_version,
            &grant_selection(&node.id, true),
        )
        .await
        .unwrap();
        f.clear_intents().await;
        f.reset_monitor();
        REQUEST
            .scope(
                (),
                Box::pin(key_service::rotate_api_key(
                    &f.state.db,
                    &f.state.encryption_keys,
                    &f.owner,
                    &key2.id,
                )),
            )
            .await
            .unwrap();
        let intents = f.rows(INTENTS).await;
        relay_twice_and_assert_parity(
            &f,
            &intents,
            &[ExpectedEvent {
                event_type: "machine_external_grant_invalidated",
                actor: ExpectedActor::System,
                metadata: json!({
                    "grant_id": grant2.id,
                    "owner_user_id": f.owner,
                    "revision": grant2.revision + 1,
                    "reason": "api_key_security_changed",
                }),
            }],
        )
        .await;

        // api_key_mutation_service::update_one: rollback when intents validator rejects
        let key3 = insert_user_key(&f, &f.owner).await;
        let _grant3 = ext_grants::approve_api_key(
            &f.state.db,
            &f.owner,
            &key3.id,
            key3.state_version,
            &grant_selection(&node.id, true),
        )
        .await
        .unwrap();
        f.clear_intents().await;
        let keys_before = f.rows(API_KEYS).await;
        let grants_before = f.rows(EXT_GRANTS).await;
        f.reject_intents().await;
        let err = api_key_mutation_service::update_one(
            &f.state.db,
            doc! {"_id": &key3.id, "user_id": &f.owner},
            doc! {"$set": {"allow_all_nodes": false}},
            None,
        )
        .await;
        assert!(err.is_err());
        assert_eq!(f.rows(API_KEYS).await, keys_before);
        assert_eq!(f.rows(EXT_GRANTS).await, grants_before);
        assert!(f.rows(INTENTS).await.is_empty());
        f.drop().await;
    }

    // (ii) invalidate_oauth_in_session via consent_service::revoke_consent_as (death + replay + rollback)
    {
        let f = Fixture::new("mf_inv_oauth").await;
        ext_grants::create_indexes(&f.state.db).await.unwrap();
        let node = test_node(&f.owner, true);
        f.state
            .db
            .collection::<Node>(NODES)
            .insert_one(&node)
            .await
            .unwrap();
        let client_id = create_oauth_client(&f, &f.owner).await;
        let approval =
            prepare_oauth_machine_approval(&f, &f.owner, &client_id, &node.id, true).await;
        consent_service::grant_consent_with_machine(
            &f.state.db,
            &f.owner,
            &client_id,
            "openid proxy machine offline_access",
            false,
            Some(vec![]),
            Some(&approval),
        )
        .await
        .unwrap();
        let grant = ext_grants::get_active_for_oauth(&f.state.db, &f.owner, &client_id)
            .await
            .unwrap()
            .unwrap();
        f.clear_intents().await;

        let actor = audit_service::AuditActor::from_auth_user(&f.auth());
        f.reset_monitor();
        f.monitor.lock().unwrap().stop_after_commit = true;
        let stopped = AssertUnwindSafe(REQUEST.scope(
            (),
            Box::pin(consent_service::revoke_consent_as(
                &f.state.db,
                &actor,
                &client_id,
            )),
        ))
        .catch_unwind()
        .await;
        assert_stopped(stopped);
        let intents = f.rows(INTENTS).await;
        let grant_intents: Vec<Document> = intents
            .into_iter()
            .filter(|doc| {
                doc.get_document("event")
                    .and_then(|ev| ev.get_str("event_type"))
                    == Ok("machine_external_grant_invalidated")
            })
            .collect();
        relay_twice_and_assert_parity(
            &f,
            &grant_intents,
            &[ExpectedEvent {
                event_type: "machine_external_grant_invalidated",
                actor: ExpectedActor::System,
                metadata: json!({
                    "grant_id": grant.id,
                    "owner_user_id": f.owner,
                    "revision": grant.revision + 1,
                    "reason": "consent_revoked",
                }),
            }],
        )
        .await;
        f.drop().await;
    }

    // (iii) invalidate_client_in_session via oauth_client_service::update_redirect_uris:
    //       multi-user batch in single insert_many + noop adds 0 intent commands
    {
        let f = Fixture::new("mf_inv_client").await;
        ext_grants::create_indexes(&f.state.db).await.unwrap();
        let user2 = Uuid::new_v4().to_string();
        f.state
            .db
            .collection::<User>(USERS)
            .insert_one(test_user(&user2, UserType::Person))
            .await
            .unwrap();
        let node1 = test_node(&f.owner, true);
        let node2 = test_node(&user2, true);
        f.state
            .db
            .collection::<Node>(NODES)
            .insert_many([&node1, &node2])
            .await
            .unwrap();
        let client_id = create_oauth_client(&f, &f.owner).await;
        for (uid, nid) in [(&f.owner, &node1.id), (&user2, &node2.id)] {
            let approval = prepare_oauth_machine_approval(&f, uid, &client_id, nid, true).await;
            consent_service::grant_consent_with_machine(
                &f.state.db,
                uid,
                &client_id,
                "openid proxy machine offline_access",
                false,
                Some(vec![]),
                Some(&approval),
            )
            .await
            .unwrap();
        }
        let g1 = ext_grants::get_active_for_oauth(&f.state.db, &f.owner, &client_id)
            .await
            .unwrap()
            .unwrap();
        let g2 = ext_grants::get_active_for_oauth(&f.state.db, &user2, &client_id)
            .await
            .unwrap()
            .unwrap();
        f.clear_intents().await;

        f.reset_monitor();
        f.monitor.lock().unwrap().stop_after_commit = true;
        let stopped = AssertUnwindSafe(REQUEST.scope(
            (),
            Box::pin(oauth_client_service::update_redirect_uris(
                &f.state.db,
                &client_id,
                &["https://example.invalid/callback2".into()],
            )),
        ))
        .catch_unwind()
        .await;
        assert_stopped(stopped);
        let snap = f.snapshot_monitor();
        assert_eq!(
            snap.transaction_commands
                .iter()
                .filter(|(cmd, coll, _, _)| cmd == "insert" && coll == INTENTS)
                .count(),
            1,
            "multi-grant client invalidation must batch into one insert_many"
        );
        let intents = f.rows(INTENTS).await;
        relay_twice_and_assert_parity(
            &f,
            &intents,
            &[
                ExpectedEvent {
                    event_type: "machine_external_grant_invalidated",
                    actor: ExpectedActor::System,
                    metadata: json!({
                        "grant_id": g1.id,
                        "owner_user_id": f.owner,
                        "revision": g1.revision + 1,
                        "reason": "oauth_client_security_changed",
                    }),
                },
                ExpectedEvent {
                    event_type: "machine_external_grant_invalidated",
                    actor: ExpectedActor::System,
                    metadata: json!({
                        "grant_id": g2.id,
                        "owner_user_id": user2,
                        "revision": g2.revision + 1,
                        "reason": "oauth_client_security_changed",
                    }),
                },
            ],
        )
        .await;

        // Second redirect update with 0 active grants -> 0 intent commands
        f.reset_monitor();
        REQUEST
            .scope(
                (),
                Box::pin(oauth_client_service::update_redirect_uris(
                    &f.state.db,
                    &client_id,
                    &["https://example.invalid/callback3".into()],
                )),
            )
            .await
            .unwrap();
        let snap = f.snapshot_monitor();
        assert!(
            !snap.commands.iter().any(|(_, coll)| coll == INTENTS),
            "0 matching grants must add zero security_effect_intents commands"
        );
        assert!(f.rows(INTENTS).await.is_empty());
        f.drop().await;
    }

    // (iv) invalidate_user_in_session via admin_user_service::set_user_active
    {
        let f = Fixture::new("mf_inv_user").await;
        ext_grants::create_indexes(&f.state.db).await.unwrap();
        let admin = Uuid::new_v4().to_string();
        f.state
            .db
            .collection::<User>(USERS)
            .insert_one(test_user(&admin, UserType::Person))
            .await
            .unwrap();
        let node = test_node(&f.owner, true);
        f.state
            .db
            .collection::<Node>(NODES)
            .insert_one(&node)
            .await
            .unwrap();
        let key = insert_user_key(&f, &f.owner).await;
        let api_grant = ext_grants::approve_api_key(
            &f.state.db,
            &f.owner,
            &key.id,
            key.state_version,
            &grant_selection(&node.id, true),
        )
        .await
        .unwrap();
        let client_id = create_oauth_client(&f, &f.owner).await;
        let approval =
            prepare_oauth_machine_approval(&f, &f.owner, &client_id, &node.id, true).await;
        consent_service::grant_consent_with_machine(
            &f.state.db,
            &f.owner,
            &client_id,
            "openid proxy machine offline_access",
            false,
            Some(vec![]),
            Some(&approval),
        )
        .await
        .unwrap();
        let oauth_grant = ext_grants::get_active_for_oauth(&f.state.db, &f.owner, &client_id)
            .await
            .unwrap()
            .unwrap();
        f.clear_intents().await;

        f.reset_monitor();
        f.monitor.lock().unwrap().stop_after_commit = true;
        let stopped = AssertUnwindSafe(REQUEST.scope(
            (),
            Box::pin(admin_user_service::set_user_active(
                &f.state.db,
                &admin,
                &f.owner,
                false,
            )),
        ))
        .catch_unwind()
        .await;
        assert_stopped(stopped);
        let snap = f.snapshot_monitor();
        assert_eq!(
            snap.transaction_commands
                .iter()
                .filter(|(cmd, coll, _, _)| cmd == "insert" && coll == INTENTS)
                .count(),
            1,
            "user disable must batch all grant invalidations into one insert_many"
        );
        let intents = f.rows(INTENTS).await;
        relay_twice_and_assert_parity(
            &f,
            &intents,
            &[
                ExpectedEvent {
                    event_type: "machine_external_grant_invalidated",
                    actor: ExpectedActor::System,
                    metadata: json!({
                        "grant_id": api_grant.id,
                        "owner_user_id": f.owner,
                        "revision": api_grant.revision + 1,
                        "reason": "user_disabled",
                    }),
                },
                ExpectedEvent {
                    event_type: "machine_external_grant_invalidated",
                    actor: ExpectedActor::System,
                    metadata: json!({
                        "grant_id": oauth_grant.id,
                        "owner_user_id": f.owner,
                        "revision": oauth_grant.revision + 1,
                        "reason": "user_disabled",
                    }),
                },
            ],
        )
        .await;
        f.drop().await;
    }

    // (v) sweep_invalid_sources (expired + source_invalid batch, death, replay, rollback, noop)
    //     + (vi) manual revoke emits ONLY machine_external_grant_revoked (no duplicate invalidated)
    {
        let f = Fixture::new("mf_inv_sweep").await;
        ext_grants::create_indexes(&f.state.db).await.unwrap();
        let node = test_node(&f.owner, true);
        f.state
            .db
            .collection::<Node>(NODES)
            .insert_one(&node)
            .await
            .unwrap();
        let k_exp = insert_user_key(&f, &f.owner).await;
        let g_exp = ext_grants::approve_api_key(
            &f.state.db,
            &f.owner,
            &k_exp.id,
            k_exp.state_version,
            &grant_selection(&node.id, true),
        )
        .await
        .unwrap();
        let k_src = insert_user_key(&f, &f.owner).await;
        let g_src = ext_grants::approve_api_key(
            &f.state.db,
            &f.owner,
            &k_src.id,
            k_src.state_version,
            &grant_selection(&node.id, true),
        )
        .await
        .unwrap();
        let k_manual = insert_user_key(&f, &f.owner).await;
        let g_manual = ext_grants::approve_api_key(
            &f.state.db,
            &f.owner,
            &k_manual.id,
            k_manual.state_version,
            &grant_selection(&node.id, true),
        )
        .await
        .unwrap();

        // Expire g_exp and deactivate k_src out-of-band so sweep_invalid_sources catches both
        f.state
            .db
            .collection::<Document>(EXT_GRANTS)
            .update_one(
                doc! {"_id": &g_exp.id},
                doc! {"$set": {"expires_at": bson::DateTime::from_chrono(Utc::now() - Duration::minutes(10))}},
            )
            .await
            .unwrap();
        f.state
            .db
            .collection::<Document>(API_KEYS)
            .update_one(doc! {"_id": &k_src.id}, doc! {"$set": {"is_active": false}})
            .await
            .unwrap();
        f.clear_intents().await;

        f.reset_monitor();
        f.monitor.lock().unwrap().stop_after_commit = true;
        let stopped = AssertUnwindSafe(REQUEST.scope(
            (),
            Box::pin(ext_grants::sweep_invalid_sources(&f.state.db, None, 100)),
        ))
        .catch_unwind()
        .await;
        assert_stopped(stopped);
        let snap = f.snapshot_monitor();
        assert_eq!(
            snap.transaction_commands
                .iter()
                .filter(|(cmd, coll, _, _)| cmd == "insert" && coll == INTENTS)
                .count(),
            1,
            "sweep_invalid_sources must batch all invalidated grants into one insert_many"
        );
        let intents = f.rows(INTENTS).await;
        relay_twice_and_assert_parity(
            &f,
            &intents,
            &[
                ExpectedEvent {
                    event_type: "machine_external_grant_invalidated",
                    actor: ExpectedActor::System,
                    metadata: json!({
                        "grant_id": g_exp.id,
                        "owner_user_id": f.owner,
                        "revision": g_exp.revision + 1,
                        "reason": "grant_expired",
                    }),
                },
                ExpectedEvent {
                    event_type: "machine_external_grant_invalidated",
                    actor: ExpectedActor::System,
                    metadata: json!({
                        "grant_id": g_src.id,
                        "owner_user_id": f.owner,
                        "revision": g_src.revision + 1,
                        "reason": "source_invalid",
                    }),
                },
            ],
        )
        .await;

        // No-op sweep (only healthy g_manual remains) -> 0 intent commands
        f.reset_monitor();
        REQUEST
            .scope(
                (),
                Box::pin(ext_grants::sweep_invalid_sources(&f.state.db, None, 100)),
            )
            .await
            .unwrap();
        let snap = f.snapshot_monitor();
        assert!(!snap.commands.iter().any(|(_, coll)| coll == INTENTS));
        assert!(f.rows(INTENTS).await.is_empty());

        // Manual revoke must emit ONLY machine_external_grant_revoked (no duplicate invalidated)
        ext_grants::revoke(&f.state.db, &f.owner, &g_manual.id, g_manual.revision)
            .await
            .unwrap();
        let intents = f.rows(INTENTS).await;
        assert_eq!(intents.len(), 1);
        assert_eq!(
            intents[0]
                .get_document("event")
                .unwrap()
                .get_str("event_type"),
            Ok("machine_external_grant_revoked")
        );

        // Rollback test on sweep_invalid_sources
        let k_rb = insert_user_key(&f, &f.owner).await;
        let g_rb = ext_grants::approve_api_key(
            &f.state.db,
            &f.owner,
            &k_rb.id,
            k_rb.state_version,
            &grant_selection(&node.id, true),
        )
        .await
        .unwrap();
        f.state
            .db
            .collection::<Document>(EXT_GRANTS)
            .update_one(
                doc! {"_id": &g_rb.id},
                doc! {"$set": {"expires_at": bson::DateTime::from_chrono(Utc::now() - Duration::minutes(10))}},
            )
            .await
            .unwrap();
        f.clear_intents().await;
        let grants_before = f.rows(EXT_GRANTS).await;
        f.reject_intents().await;
        assert!(
            ext_grants::sweep_invalid_sources(&f.state.db, None, 100)
                .await
                .is_err()
        );
        assert_eq!(f.rows(EXT_GRANTS).await, grants_before);
        assert!(f.rows(INTENTS).await.is_empty());
        f.drop().await;
    }
}

// ============================================================================
// (b) Telegram chat /confirm + /unlink and personal manager /unlink
// ============================================================================

#[tokio::test]
async fn telegram_chat_confirm_and_unlink_death_replay_rollback_and_noop() {
    let f = Fixture::new("mf_tg_chat_confirm_unlink").await;
    let profile = setup_platform_bot(&f, "100").await;
    let sender = "777001";

    // 1. Fresh confirm_from_chat: death + replay + parity + w: majority + no Telegram IDs leaked
    let (req1_id, conf1) =
        approve_telegram_binding_request(&f, &profile, &f.owner, sender, 1001, false).await;
    f.clear_intents().await;
    f.reset_monitor();
    f.monitor.lock().unwrap().stop_after_commit = true;
    let stopped = AssertUnwindSafe(REQUEST.scope(
        (),
        Box::pin(platform_binding_service::confirm_from_chat(
            &f.state.db,
            f.state.auth_device_hmac_key.as_slice(),
            &profile,
            sender,
            sender,
            &conf1,
        )),
    ))
    .catch_unwind()
    .await;
    assert!(stopped.unwrap_err().is::<ProcessStopped>());
    let binding1 = f
        .state
        .db
        .collection::<PlatformBinding>(BINDINGS)
        .find_one(doc! {"platform_config_id": &profile.id, "telegram_sender_id": sender})
        .await
        .unwrap()
        .unwrap();
    assert!(binding1.is_active);
    assert_eq!(binding1.generation, 1);

    let intents = f.rows(INTENTS).await;
    assert!(
        !format!("{intents:?}").contains(sender),
        "audit intent must never include external Telegram sender/chat IDs"
    );
    relay_twice_and_assert_parity(
        &f,
        &intents,
        &[ExpectedEvent {
            event_type: "platform_binding_confirmed",
            actor: ExpectedActor::UserOnly(f.owner.clone()),
            metadata: json!({
                "binding_id": binding1.id,
                "binding_request_id": req1_id,
                "platform_config_id": profile.id,
                "generation": 1,
                "replaced_previous_owner": false,
                "source": "telegram_chat",
            }),
        }],
    )
    .await;

    // 2. Replacing previous owner via confirm_from_chat -> replaced_previous_owner: true
    let owner2 = Uuid::new_v4().to_string();
    f.state
        .db
        .collection::<User>(USERS)
        .insert_one(test_user(&owner2, UserType::Person))
        .await
        .unwrap();
    let (req2_id, conf2) =
        approve_telegram_binding_request(&f, &profile, &owner2, sender, 1002, true).await;
    f.clear_intents().await;
    f.reset_monitor();
    let binding2 = REQUEST
        .scope(
            (),
            Box::pin(platform_binding_service::confirm_from_chat(
                &f.state.db,
                f.state.auth_device_hmac_key.as_slice(),
                &profile,
                sender,
                sender,
                &conf2,
            )),
        )
        .await
        .unwrap();
    assert_eq!(binding2.user_id, owner2);
    assert_eq!(binding2.generation, 2);
    let intents = f.rows(INTENTS).await;
    relay_twice_and_assert_parity(
        &f,
        &intents,
        &[ExpectedEvent {
            event_type: "platform_binding_confirmed",
            actor: ExpectedActor::UserOnly(owner2.clone()),
            metadata: json!({
                "binding_id": binding2.id,
                "binding_request_id": req2_id,
                "platform_config_id": profile.id,
                "generation": 2,
                "replaced_previous_owner": true,
                "source": "telegram_chat",
            }),
        }],
    )
    .await;

    // 3. unlink_sender on active binding: death + replay + parity + w: majority
    f.clear_intents().await;
    f.reset_monitor();
    f.monitor.lock().unwrap().stop_after_commit = true;
    let stopped = AssertUnwindSafe(REQUEST.scope(
        (),
        Box::pin(platform_binding_service::unlink_sender(
            &f.state.db,
            &profile,
            sender,
            sender,
        )),
    ))
    .catch_unwind()
    .await;
    assert!(stopped.unwrap_err().is::<ProcessStopped>());
    let unlinked = f
        .state
        .db
        .collection::<PlatformBinding>(BINDINGS)
        .find_one(doc! {"_id": &binding2.id})
        .await
        .unwrap()
        .unwrap();
    assert!(!unlinked.is_active);
    assert_eq!(unlinked.generation, 3);
    let intents = f.rows(INTENTS).await;
    assert!(!format!("{intents:?}").contains(sender));
    relay_twice_and_assert_parity(
        &f,
        &intents,
        &[ExpectedEvent {
            event_type: "platform_binding_revoked",
            actor: ExpectedActor::UserOnly(owner2.clone()),
            metadata: json!({
                "binding_id": binding2.id,
                "platform_config_id": profile.id,
                "generation": 3,
                "source": "telegram_chat",
            }),
        }],
    )
    .await;

    // 4. No-op unlink_sender (no active binding, only a pending request) -> 0 intents (+0 cmds)
    platform_binding_service::begin(
        &f.state.db,
        f.state.auth_device_hmac_key.as_slice(),
        &profile,
        sender,
        sender,
        1003,
    )
    .await
    .unwrap();
    f.clear_intents().await;
    f.reset_monitor();
    REQUEST
        .scope(
            (),
            Box::pin(platform_binding_service::unlink_sender(
                &f.state.db,
                &profile,
                sender,
                sender,
            )),
        )
        .await
        .unwrap();
    let snap = f.snapshot_monitor();
    assert!(!snap.commands.iter().any(|(_, coll)| coll == INTENTS));
    assert!(f.rows(INTENTS).await.is_empty());

    // 5. Validator rollback on confirm_from_chat and unlink_sender
    let sender_rb = "777002";
    let owner3 = Uuid::new_v4().to_string();
    f.state
        .db
        .collection::<User>(USERS)
        .insert_one(test_user(&owner3, UserType::Person))
        .await
        .unwrap();
    let (_, conf_rb) =
        approve_telegram_binding_request(&f, &profile, &owner3, sender_rb, 1004, true).await;
    f.clear_intents().await;
    let bindings_before = f.rows(BINDINGS).await;
    let requests_before = f.rows(BINDING_REQUESTS).await;
    f.reject_intents().await;
    assert!(
        platform_binding_service::confirm_from_chat(
            &f.state.db,
            f.state.auth_device_hmac_key.as_slice(),
            &profile,
            sender_rb,
            sender_rb,
            &conf_rb,
        )
        .await
        .is_err()
    );
    assert_eq!(f.rows(BINDINGS).await, bindings_before);
    assert_eq!(f.rows(BINDING_REQUESTS).await, requests_before);
    assert!(f.rows(INTENTS).await.is_empty());

    // Clear validator, confirm, then test rollback on unlink_sender
    f.state
        .db
        .run_command(doc! {"collMod": INTENTS, "validator": {}})
        .await
        .unwrap();
    platform_binding_service::confirm_from_chat(
        &f.state.db,
        f.state.auth_device_hmac_key.as_slice(),
        &profile,
        sender_rb,
        sender_rb,
        &conf_rb,
    )
    .await
    .unwrap();
    f.clear_intents().await;
    let bindings_before = f.rows(BINDINGS).await;
    f.reject_intents().await;
    assert!(
        platform_binding_service::unlink_sender(&f.state.db, &profile, sender_rb, sender_rb)
            .await
            .is_err()
    );
    assert_eq!(f.rows(BINDINGS).await, bindings_before);
    assert!(f.rows(INTENTS).await.is_empty());
    f.drop().await;
}

async fn setup_personal_manager_env(
    f: &Fixture,
    sender: i64,
    with_personal: bool,
    with_legacy: bool,
) -> (
    PlatformBotConfig,
    Option<PlatformPersonalBinding>,
    Option<PlatformBinding>,
    platform_personal_binding_service::LifecycleProducer,
) {
    let db = &f.state.db;
    platform_personal_binding_service::ensure_indexes(db)
        .await
        .unwrap();
    platform_link_intent_service::ensure_indexes(db)
        .await
        .unwrap();
    platform_bot_runtime_control_service::ensure_indexes(db)
        .await
        .unwrap();
    platform_manager_ingress_service::ensure_indexes(db)
        .await
        .unwrap();
    let profile = setup_platform_bot(f, "100").await;
    let now = Utc::now();
    db.collection::<Document>(crate::models::platform_credential::COLLECTION_NAME)
        .insert_one(doc! {
            "_id": Uuid::new_v4().to_string(),
            "provider": "telegram-new",
            "fields": {
                "manager_bot_id": "100",
                "webhook_ready": "true",
                "observation_id": &profile.observation_id,
            },
        })
        .await
        .unwrap();
    db.collection::<Document>(crate::models::channel_bot::COLLECTION_NAME)
        .insert_one(doc! {
            "_id": &profile.channel_bot_id,
            "platform_profile_id": &profile.id,
            "platform_bot_id": "100",
            "is_active": true,
        })
        .await
        .unwrap();
    db.collection::<PlatformBotRuntimeControls>(RUNTIME_CONTROLS)
        .insert_one(PlatformBotRuntimeControls {
            id: Uuid::new_v4().to_string(),
            contract_version: 1,
            platform_config_id: profile.id.clone(),
            manager_bot_id: "100".into(),
            entry: StoredEntryIdentity::TelegramV1 {
                telegram_bot_id: 100,
            },
            manager_authority_epoch: 1,
            personal_control_revision: 1,
            public_policy_revision: 1,
            personal_enabled: true,
            public_enabled: false,
            emergency_stopped: false,
            remembered_personal_enabled: None,
            remembered_public_enabled: None,
            retired: false,
            public_policy: None,
            effect_revision: 0,
            cleanup_pending: false,
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    let personal = if with_personal {
        let row = PlatformPersonalBinding {
            id: Uuid::new_v4().to_string(),
            platform_config_id: profile.id.clone(),
            manager_bot_id: "100".into(),
            entry: StoredEntryIdentity::TelegramV1 {
                telegram_bot_id: 100,
            },
            manager_authority_epoch: 1,
            sender: StoredSenderIdentity::TelegramV1 {
                telegram_sender_id: sender,
                telegram_chat_id: sender,
            },
            user_id: f.owner.clone(),
            generation: 2,
            state: PersonalBindingState::Active,
            revocation_reason: None,
            consent_version: 1,
            review_digest: "aa".repeat(32),
            reviewed_access_mode: "auto".into(),
            nyxbot_agent_id: None,
            conversation_id: None,
            active_turn: None,
            effect_revision: 0,
            created_at: now,
            consented_at: now,
            updated_at: now,
            revoked_at: None,
            logged_out_at: None,
        };
        db.collection::<PlatformPersonalBinding>(PERSONAL_BINDINGS)
            .insert_one(&row)
            .await
            .unwrap();
        Some(row)
    } else {
        None
    };
    let legacy = if with_legacy {
        let row = PlatformBinding {
            id: Uuid::new_v4().to_string(),
            platform_config_id: profile.id.clone(),
            manager_bot_id: "100".into(),
            profile_generation: profile.generation,
            telegram_sender_id: sender.to_string(),
            telegram_chat_id: sender.to_string(),
            user_id: f.owner.clone(),
            generation: 1,
            revocation_generation: 0,
            is_active: true,
            created_at: now,
            updated_at: now,
            expires_at: now + Duration::days(30),
        };
        db.collection::<PlatformBinding>(BINDINGS)
            .insert_one(&row)
            .await
            .unwrap();
        Some(row)
    } else {
        None
    };
    let producers = platform_manager_transport::compose(
        f.state.clone(),
        crate::handlers::assistant_team::owner_turn_settled_hook(f.state.clone()),
        crate::handlers::agent_skills::preload_context(f.state.clone()),
    );
    let lifecycle = platform_personal_binding_service::LifecycleProducer {
        personal: producers.personal.clone(),
        public: producers.public.clone(),
    };
    (profile, personal, legacy, lifecycle)
}

fn telegram_unlink_command(
    profile: &PlatformBotConfig,
    sender: i64,
    update_id: i64,
    text: &str,
) -> OriginalManagerCommand {
    let payload = json!({
        "update_id": update_id,
        "message": {
            "message_id": update_id,
            "date": Utc::now().timestamp(),
            "chat": {"id": sender, "type": "private"},
            "from": {"id": sender, "is_bot": false, "first_name": "Alice"},
            "text": text,
        }
    });
    let verified = platform_manager_dispatch_service::verified_message(
        &profile.id,
        "100",
        100,
        &profile.observation_id,
        &payload,
    )
    .unwrap();
    OriginalManagerCommand::from_verified(
        verified,
        TurnInput {
            channel_uploads: Vec::new(),
            text: text.into(),
        },
    )
    .unwrap()
}

#[tokio::test]
async fn personal_manager_unlink_death_replay_rollback_and_transition_matrix() {
    let sender = 888001_i64;

    // Case 1: Both personal + legacy Telegram binding active -> SINGLE batched insert_many with
    //         platform_personal_binding_revoked + platform_binding_revoked, death + replay + parity
    {
        let f = Fixture::new("mf_pm_unlink_both").await;
        let (profile, personal, legacy, lifecycle) =
            setup_personal_manager_env(&f, sender, true, true).await;
        let personal = personal.unwrap();
        let legacy = legacy.unwrap();
        let command = telegram_unlink_command(&profile, sender, 2001, "/unlink");
        f.clear_intents().await;

        f.reset_monitor();
        f.monitor.lock().unwrap().stop_after_commit = true;
        let stopped = AssertUnwindSafe(REQUEST.scope(
            (),
            Box::pin(platform_manager_command_service::execute(
                &f.state.db,
                f.state.auth_device_hmac_key.as_slice(),
                f.state.audit_chain_hmac_key.as_slice(),
                &command,
                platform_manager_command_service::PersonalCommandKind::Unlink,
                &lifecycle,
            )),
        ))
        .catch_unwind()
        .await;
        assert_stopped(stopped);
        let snap = f.snapshot_monitor();
        assert_eq!(
            snap.transaction_commands
                .iter()
                .filter(|(cmd, coll, _, _)| cmd == "insert" && coll == INTENTS)
                .count(),
            1,
            "personal + legacy unlink must batch both intents into one insert_many"
        );
        let intents = f.rows(INTENTS).await;
        assert!(!format!("{intents:?}").contains(&sender.to_string()));
        relay_twice_and_assert_parity(
            &f,
            &intents,
            &[
                ExpectedEvent {
                    event_type: "platform_personal_binding_revoked",
                    actor: ExpectedActor::UserOnly(f.owner.clone()),
                    metadata: json!({
                        "binding_id": personal.id,
                        "generation": personal.generation,
                        "source": "manager_chat",
                    }),
                },
                ExpectedEvent {
                    event_type: "platform_binding_revoked",
                    actor: ExpectedActor::UserOnly(f.owner.clone()),
                    metadata: json!({
                        "binding_id": legacy.id,
                        "platform_config_id": profile.id,
                        "generation": legacy.generation + 1,
                        "source": "telegram_chat",
                    }),
                },
            ],
        )
        .await;

        // Repeat /logout when both are already revoked -> 0 intents (+0 cmds)
        let command2 = telegram_unlink_command(&profile, sender, 2002, "/logout");
        f.reset_monitor();
        REQUEST
            .scope(
                (),
                Box::pin(platform_manager_command_service::execute(
                    &f.state.db,
                    f.state.auth_device_hmac_key.as_slice(),
                    f.state.audit_chain_hmac_key.as_slice(),
                    &command2,
                    platform_manager_command_service::PersonalCommandKind::Unlink,
                    &lifecycle,
                )),
            )
            .await
            .unwrap()
            .unwrap();
        let snap = f.snapshot_monitor();
        assert!(!snap.commands.iter().any(|(_, coll)| coll == INTENTS));
        assert!(f.rows(INTENTS).await.is_empty());
        f.drop().await;
    }

    // Case 2: Personal only active -> 1 platform_personal_binding_revoked
    {
        let f = Fixture::new("mf_pm_unlink_personal_only").await;
        let (profile, personal, _, lifecycle) =
            setup_personal_manager_env(&f, sender, true, false).await;
        let personal = personal.unwrap();
        let command = telegram_unlink_command(&profile, sender, 2003, "/logout");
        f.clear_intents().await;
        f.reset_monitor();
        REQUEST
            .scope(
                (),
                Box::pin(platform_manager_command_service::execute(
                    &f.state.db,
                    f.state.auth_device_hmac_key.as_slice(),
                    f.state.audit_chain_hmac_key.as_slice(),
                    &command,
                    platform_manager_command_service::PersonalCommandKind::Unlink,
                    &lifecycle,
                )),
            )
            .await
            .unwrap()
            .unwrap();
        let intents = f.rows(INTENTS).await;
        relay_twice_and_assert_parity(
            &f,
            &intents,
            &[ExpectedEvent {
                event_type: "platform_personal_binding_revoked",
                actor: ExpectedActor::UserOnly(f.owner.clone()),
                metadata: json!({
                    "binding_id": personal.id,
                    "generation": personal.generation,
                    "source": "manager_chat",
                }),
            }],
        )
        .await;
        f.drop().await;
    }

    // Case 3: Legacy only active -> 1 platform_binding_revoked
    {
        let f = Fixture::new("mf_pm_unlink_legacy_only").await;
        let (profile, _, legacy, lifecycle) =
            setup_personal_manager_env(&f, sender, false, true).await;
        let legacy = legacy.unwrap();
        let command = telegram_unlink_command(&profile, sender, 2004, "/unlink");
        f.clear_intents().await;
        f.reset_monitor();
        REQUEST
            .scope(
                (),
                Box::pin(platform_manager_command_service::execute(
                    &f.state.db,
                    f.state.auth_device_hmac_key.as_slice(),
                    f.state.audit_chain_hmac_key.as_slice(),
                    &command,
                    platform_manager_command_service::PersonalCommandKind::Unlink,
                    &lifecycle,
                )),
            )
            .await
            .unwrap()
            .unwrap();
        let intents = f.rows(INTENTS).await;
        relay_twice_and_assert_parity(
            &f,
            &intents,
            &[ExpectedEvent {
                event_type: "platform_binding_revoked",
                actor: ExpectedActor::UserOnly(f.owner.clone()),
                metadata: json!({
                    "binding_id": legacy.id,
                    "platform_config_id": profile.id,
                    "generation": legacy.generation + 1,
                    "source": "telegram_chat",
                }),
            }],
        )
        .await;
        f.drop().await;
    }

    // Case 4: Rejected-intent rollback leaves personal bindings, legacy bindings & ingress unchanged
    {
        let f = Fixture::new("mf_pm_unlink_rb").await;
        let (profile, _, _, lifecycle) = setup_personal_manager_env(&f, sender, true, true).await;
        let command = telegram_unlink_command(&profile, sender, 2005, "/unlink");
        f.clear_intents().await;
        let personal_before = f.rows(PERSONAL_BINDINGS).await;
        let legacy_before = f.rows(BINDINGS).await;
        let ingress_before = f.rows(MANAGER_INGRESS).await;
        f.reject_intents().await;
        assert!(
            platform_manager_command_service::execute(
                &f.state.db,
                f.state.auth_device_hmac_key.as_slice(),
                f.state.audit_chain_hmac_key.as_slice(),
                &command,
                platform_manager_command_service::PersonalCommandKind::Unlink,
                &lifecycle,
            )
            .await
            .is_err()
        );
        assert_eq!(f.rows(PERSONAL_BINDINGS).await, personal_before);
        assert_eq!(f.rows(BINDINGS).await, legacy_before);
        assert_eq!(f.rows(MANAGER_INGRESS).await, ingress_before);
        assert!(f.rows(INTENTS).await.is_empty());
        f.drop().await;
    }
}

// ============================================================================
// (c) & Addition B: Machine update policy toggle, no-ops, transfer cleanup,
//     seed_policy, and begin() atomic policy ensure
// ============================================================================

#[tokio::test]
async fn machine_update_policy_death_replay_rollback_noop_transfer_and_seed() {
    let f = Fixture::new("mf_update_policy").await;
    let node = test_node(&f.owner, true);
    f.state
        .db
        .collection::<Node>(NODES)
        .insert_one(&node)
        .await
        .unwrap();

    // 1. No existing row + automatic: false -> no-op, 0 intents (+0 intent cmds)
    f.reset_monitor();
    let _ = REQUEST
        .scope(
            (),
            machine_update::policy(
                State(f.state.clone()),
                f.auth(),
                Path(node.id.clone()),
                Json(serde_json::from_value(json!({"automatic": false})).unwrap()),
            ),
        )
        .await
        .unwrap();
    let snap = f.snapshot_monitor();
    assert!(!snap.commands.iter().any(|(_, coll)| coll == INTENTS));
    assert!(f.rows(INTENTS).await.is_empty());

    // 2. false -> true: death + replay + full actor parity + exact command count + w: majority
    f.reset_monitor();
    f.monitor.lock().unwrap().stop_after_commit = true;
    let auth = f.auth();
    let stopped = AssertUnwindSafe(REQUEST.scope(
        (),
        machine_update::policy(
            State(f.state.clone()),
            auth.clone(),
            Path(node.id.clone()),
            Json(serde_json::from_value(json!({"automatic": true})).unwrap()),
        ),
    ))
    .catch_unwind()
    .await;
    assert!(stopped.unwrap_err().is::<ProcessStopped>());
    let snap = f.snapshot_monitor();
    let actual_tx: Vec<(&str, &str)> = snap
        .transaction_commands
        .iter()
        .map(|(cmd, coll, _, _)| (cmd.as_str(), coll.as_str()))
        .collect();
    assert_eq!(
        actual_tx,
        vec![
            ("update", NODES),
            ("find", UPDATES),
            ("update", UPDATES),
            ("insert", INTENTS),
            ("commitTransaction", ""),
        ]
    );
    assert_eq!(snap.commands.len(), 8, "{:?}", snap.commands);
    let intents = f.rows(INTENTS).await;
    relay_twice_and_assert_parity(
        &f,
        &intents,
        &[ExpectedEvent {
            event_type: "machine_update_policy_changed",
            actor: ExpectedActor::Full(Box::new(auth.clone())),
            metadata: json!({"node_id": node.id, "automatic": true}),
        }],
    )
    .await;

    // 3. true -> true (unchanged): 0 intents
    f.reset_monitor();
    let _ = REQUEST
        .scope(
            (),
            machine_update::policy(
                State(f.state.clone()),
                auth.clone(),
                Path(node.id.clone()),
                Json(serde_json::from_value(json!({"automatic": true})).unwrap()),
            ),
        )
        .await
        .unwrap();
    let snap = f.snapshot_monitor();
    assert!(!snap.commands.iter().any(|(_, coll)| coll == INTENTS));
    assert!(f.rows(INTENTS).await.is_empty());

    // 4. true -> false: 1 intent
    f.reset_monitor();
    let _ = REQUEST
        .scope(
            (),
            machine_update::policy(
                State(f.state.clone()),
                auth.clone(),
                Path(node.id.clone()),
                Json(serde_json::from_value(json!({"automatic": false})).unwrap()),
            ),
        )
        .await
        .unwrap();
    let intents = f.rows(INTENTS).await;
    relay_twice_and_assert_parity(
        &f,
        &intents,
        &[ExpectedEvent {
            event_type: "machine_update_policy_changed",
            actor: ExpectedActor::Full(Box::new(auth.clone())),
            metadata: json!({"node_id": node.id, "automatic": false}),
        }],
    )
    .await;

    // 5. Previous-owner cleanup after transfer:
    //    Old owner had automatic=true + attempt_id. New owner setting automatic=false archives old
    //    row and writes 0 intents; another transfer where new owner sets automatic=true writes 1 intent.
    let _ = machine_update::policy(
        State(f.state.clone()),
        auth.clone(),
        Path(node.id.clone()),
        Json(serde_json::from_value(json!({"automatic": true})).unwrap()),
    )
    .await
    .unwrap();
    let old_attempt = Uuid::new_v4().to_string();
    f.state
        .db
        .collection::<Document>(UPDATES)
        .update_one(
            doc! {"_id": &node.id},
            doc! {"$set": {"attempt_id": &old_attempt, "phase": "connected"}},
        )
        .await
        .unwrap();
    let owner2 = Uuid::new_v4().to_string();
    f.state
        .db
        .collection::<User>(USERS)
        .insert_one(test_user(&owner2, UserType::Person))
        .await
        .unwrap();
    f.state
        .db
        .collection::<Document>(NODES)
        .update_one(doc! {"_id": &node.id}, doc! {"$set": {"user_id": &owner2}})
        .await
        .unwrap();
    f.clear_intents().await;

    let _ = machine_update::policy(
        State(f.state.clone()),
        f.auth_for(&owner2),
        Path(node.id.clone()),
        Json(serde_json::from_value(json!({"automatic": false})).unwrap()),
    )
    .await
    .unwrap();
    assert!(
        f.rows(INTENTS).await.is_empty(),
        "archiving previous owner's row alone with automatic=false must emit no policy-changed intent"
    );
    assert_eq!(f.rows(UPDATE_ATTEMPTS).await.len(), 1);

    // Transfer again to owner3; setting automatic=true emits 1 intent
    let owner3 = Uuid::new_v4().to_string();
    f.state
        .db
        .collection::<User>(USERS)
        .insert_one(test_user(&owner3, UserType::Person))
        .await
        .unwrap();
    f.state
        .db
        .collection::<Document>(NODES)
        .update_one(doc! {"_id": &node.id}, doc! {"$set": {"user_id": &owner3}})
        .await
        .unwrap();
    f.clear_intents().await;
    let auth3 = f.auth_for(&owner3);
    let _ = machine_update::policy(
        State(f.state.clone()),
        auth3.clone(),
        Path(node.id.clone()),
        Json(serde_json::from_value(json!({"automatic": true})).unwrap()),
    )
    .await
    .unwrap();
    let intents = f.rows(INTENTS).await;
    relay_twice_and_assert_parity(
        &f,
        &intents,
        &[ExpectedEvent {
            event_type: "machine_update_policy_changed",
            actor: ExpectedActor::Full(Box::new(auth3)),
            metadata: json!({"node_id": node.id, "automatic": true}),
        }],
    )
    .await;

    // 6. seed_policy writes 0 intents
    let seeded_node = test_node(&f.owner, true);
    f.state
        .db
        .collection::<Node>(NODES)
        .insert_one(&seeded_node)
        .await
        .unwrap();
    let now = Utc::now();
    f.state
        .db
        .collection::<MachineSetup>(SETUPS)
        .insert_one(MachineSetup {
            id: seeded_node.id.clone(),
            user_id: f.owner.clone(),
            code_hmac: Some("33".repeat(32)),
            device_hmac: None,
            hostname: Some("seeded".into()),
            os: Some("linux".into()),
            ip: Some("127.0.0.1".into()),
            conversation_id: None,
            last_poll_at: None,
            status: "approved".into(),
            choices: MachineSetupChoices {
                separation: None,
                legacy_warning_acknowledged: false,
                automatic_updates: Some(true),
                owner_id: None,
                name: "seeded".into(),
                location: "local".into(),
                capabilities: vec!["shell".into()],
                grant_to: None,
            },
            created_at: now,
            expires_at: now + Duration::minutes(10),
            purge_at: now + Duration::days(1),
        })
        .await
        .unwrap();
    f.clear_intents().await;
    machine_update_service::seed_policy(&f.state.db, &seeded_node.id)
        .await
        .unwrap();
    assert!(
        machine_update_service::get(&f.state.db, &seeded_node)
            .await
            .unwrap()
            .automatic
    );
    assert!(
        f.rows(INTENTS).await.is_empty(),
        "seed_policy must emit no audit intent"
    );

    // 7. Addition B: begin() after transfer archives previous owner's row inside begin's tx,
    //    emits ONLY machine_update_requested (never machine_update_policy_changed), and rolls
    //    back both machine_updates and machine_update_attempts when intents reject!
    let prev_node = test_node(&f.owner, true);
    f.state
        .db
        .collection::<Node>(NODES)
        .insert_one(&prev_node)
        .await
        .unwrap();
    let prev_attempt = Uuid::new_v4().to_string();
    let mut prev_row = MachineUpdate::new(&prev_node.id, &f.owner);
    prev_row.automatic = true;
    prev_row.attempt_id = Some(prev_attempt.clone());
    prev_row.phase = "connected".into();
    f.state
        .db
        .collection::<MachineUpdate>(UPDATES)
        .insert_one(&prev_row)
        .await
        .unwrap();
    f.state
        .db
        .collection::<Document>(NODES)
        .update_one(
            doc! {"_id": &prev_node.id},
            doc! {"$set": {"user_id": &owner2}},
        )
        .await
        .unwrap();
    let transferred_node = f
        .state
        .db
        .collection::<Node>(NODES)
        .find_one(doc! {"_id": &prev_node.id})
        .await
        .unwrap()
        .unwrap();

    // First test rollback of begin() after transfer
    f.clear_intents().await;
    let updates_before = f.rows(UPDATES).await;
    let attempts_before = f.rows(UPDATE_ATTEMPTS).await;
    f.reject_intents().await;
    assert!(
        machine_update_service::begin(
            &f.state.db,
            &transferred_node,
            &owner2,
            None,
            false,
            true,
            &nyxbot_watch_service::ReportProvenance::LEGACY,
        )
        .await
        .is_err()
    );
    assert_eq!(f.rows(UPDATES).await, updates_before);
    assert_eq!(f.rows(UPDATE_ATTEMPTS).await, attempts_before);
    assert!(f.rows(INTENTS).await.is_empty());

    // Now test rollback of policy_for_actor()
    assert!(
        machine_update::policy(
            State(f.state.clone()),
            f.auth_for(&owner2),
            Path(transferred_node.id.clone()),
            Json(serde_json::from_value(json!({"automatic": true})).unwrap()),
        )
        .await
        .is_err()
    );
    assert_eq!(f.rows(UPDATES).await, updates_before);
    assert_eq!(f.rows(UPDATE_ATTEMPTS).await, attempts_before);

    // Clear validator and verify begin() succeeds, archives prev_attempt, and emits ONLY
    // machine_update_requested
    f.state
        .db
        .run_command(doc! {"collMod": INTENTS, "validator": {}})
        .await
        .unwrap();
    let started = machine_update_service::begin(
        &f.state.db,
        &transferred_node,
        &owner2,
        None,
        false,
        true,
        &nyxbot_watch_service::ReportProvenance::LEGACY,
    )
    .await
    .unwrap();
    assert!(!started.automatic);
    assert_eq!(started.user_id, owner2);
    assert!(
        f.state
            .db
            .collection::<Document>(UPDATE_ATTEMPTS)
            .find_one(doc! {"_id": &prev_attempt})
            .await
            .unwrap()
            .is_some()
    );
    let intents = f.rows(INTENTS).await;
    assert_eq!(intents.len(), 1);
    assert_eq!(
        intents[0]
            .get_document("event")
            .unwrap()
            .get_str("event_type"),
        Ok("machine_update_requested")
    );
    f.drop().await;
}

// ============================================================================
// (d), Addition A, Addition B: Mid-transaction org-admin demotion & node
//     transfer concurrency races
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn org_admin_demotion_and_node_transfer_races_mid_transaction() {
    // Race 1 (d): machine_access::put, personal agent + org node, org-admin demoted mid-tx
    {
        let f = Fixture::new("mf_race_access_personal_orgnode").await;
        enable_machine_flags(&f).await;
        let (org_id, membership_id, _backup) = setup_org_with_two_admins(&f).await;
        let conversation = new_orchestrator(&f.state, &f.owner, "Org node access").await;
        let chat = chat_for_row(&f.state, &f.owner, &conversation).await;
        let node = test_node(&org_id, true);
        f.state
            .db
            .collection::<Node>(NODES)
            .insert_one(&node)
            .await
            .unwrap();
        materialize_agent_policy(&f, &chat.agent_id, &node.id).await;
        f.clear_intents().await;

        let agents_before = f.rows(AGENTS).await;
        let outbox_before = f.rows(machine_model::OUTBOX).await;
        let other_db = connect_transaction_test_database("mf_race_access_p_winner").await;
        let target_db = other_db.client().database(f.state.db.name());
        let mid = membership_id.clone();

        f.reset_monitor();
        f.monitor.lock().unwrap().before_write = Some(InterleavedWrite {
            command: "update",
            collection: NODES,
            action: Box::new(move || {
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(async {
                        org_service::update_membership(
                            &target_db,
                            &mid,
                            Some(OrgRole::Member),
                            None,
                            None,
                        )
                        .await
                        .unwrap();
                    });
                });
            }),
        });

        let err = expect_err(
            REQUEST
                .scope(
                    (),
                    Box::pin(machine_access::put(
                        State(f.state.clone()),
                        f.auth(),
                        Path((chat.agent_id.clone(), node.id.clone())),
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
                    )),
                )
                .await,
        );
        assert!(
            matches!(err, AppError::MachinePermissionRevoked),
            "demoted org admin must get MachinePermissionRevoked, got {err:?}"
        );
        assert!(
            f.snapshot_monitor().saw_abort,
            "mid-transaction demotion must trigger WriteConflict/abortTransaction"
        );
        assert_eq!(f.rows(AGENTS).await, agents_before);
        assert_eq!(f.rows(machine_model::OUTBOX).await, outbox_before);
        assert!(f.rows(INTENTS).await.iter().all(|row| {
            row.get_document("event").unwrap().get_str("event_type")
                != Ok("machine_capabilities_changed")
        }));
        drop_test_database(&other_db).await;
        f.drop().await;
    }

    // Race 2 (d): machine_access::put, org specialist (where actor stays an explicit specialist
    //             maintainer after demotion to Member) + org node -> fence_owner_write_in_session
    //             catches Admin demotion and refuses with MachinePermissionRevoked!
    {
        let f = Fixture::new("mf_race_access_specialist_orgnode").await;
        enable_machine_flags(&f).await;
        let (org_id, membership_id, _backup) = setup_org_with_two_admins(&f).await;
        let node = test_node(&org_id, true);
        f.state
            .db
            .collection::<Node>(NODES)
            .insert_one(&node)
            .await
            .unwrap();
        let (specialist, _) = assistant_team_service::create_specialist_for(
            &f.state.db,
            &f.state.encryption_keys,
            &f.owner,
            &org_id,
            CreateRequest {
                machines: Some(vec![node.id.clone()]),
                logins: None,
                name: "org-spec".into(),
                description: "Org specialist".into(),
                display_name: None,
                persona: None,
                voice_instructions: None,
                targets: GrantTargets::default(),
                account_read: false,
                specialty: None,
                created_by: "user",
            },
        )
        .await
        .unwrap()
        .unwrap();
        // Keep actor as an explicit specialist maintainer so fence_maintenance still passes as
        // Member; only fence_owner_write_in_session rejects the demoted org Admin.
        f.state
            .db
            .collection::<Document>(AGENTS)
            .update_one(
                doc! {"_id": &specialist.id},
                doc! {"$set": {"org_maintainer_user_ids": [&f.owner]}},
            )
            .await
            .unwrap();
        materialize_agent_policy(&f, &specialist.id, &node.id).await;
        f.clear_intents().await;

        let agents_before = f.rows(AGENTS).await;
        let outbox_before = f.rows(machine_model::OUTBOX).await;
        let other_db = connect_transaction_test_database("mf_race_access_s_winner").await;
        let target_db = other_db.client().database(f.state.db.name());
        let mid = membership_id.clone();

        f.reset_monitor();
        // Interleave AFTER configure_in_session's initial `find` on `assistant_agents` pinned the
        // snapshot and BEFORE fence_maintenance locks `users(org)` / `org_memberships`.
        f.monitor.lock().unwrap().before_write = Some(InterleavedWrite {
            command: "findAndModify",
            collection: AGENTS,
            action: Box::new(move || {
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(async {
                        org_service::update_membership(
                            &target_db,
                            &mid,
                            Some(OrgRole::Member),
                            None,
                            None,
                        )
                        .await
                        .unwrap();
                    });
                });
            }),
        });

        let err = expect_err(
            REQUEST
                .scope(
                    (),
                    Box::pin(machine_access::put(
                        State(f.state.clone()),
                        f.auth(),
                        Path((specialist.id.clone(), node.id.clone())),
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
                    )),
                )
                .await,
        );
        assert!(
            matches!(err, AppError::MachinePermissionRevoked),
            "demoted org admin (even if specialist maintainer) must get MachinePermissionRevoked, got {err:?}"
        );
        assert!(f.snapshot_monitor().saw_abort);
        assert_eq!(f.rows(AGENTS).await, agents_before);
        assert_eq!(f.rows(machine_model::OUTBOX).await, outbox_before);
        assert!(f.rows(INTENTS).await.iter().all(|row| {
            row.get_document("event").unwrap().get_str("event_type")
                != Ok("machine_capabilities_changed")
        }));
        drop_test_database(&other_db).await;
        f.drop().await;
    }

    // Race 3 (Addition A): machine_access::put, concurrent node_service::transfer_node_owner mid-tx
    {
        let f = Fixture::new("mf_race_access_transfer").await;
        enable_machine_flags(&f).await;
        let (org_id, _membership_id, backup_admin) = setup_org_with_two_admins(&f).await;
        let conversation = new_orchestrator(&f.state, &f.owner, "Transfer race").await;
        let chat = chat_for_row(&f.state, &f.owner, &conversation).await;
        let node = test_node(&org_id, true);
        f.state
            .db
            .collection::<Node>(NODES)
            .insert_one(&node)
            .await
            .unwrap();
        materialize_agent_policy(&f, &chat.agent_id, &node.id).await;
        f.clear_intents().await;

        let outbox_before = f.rows(machine_model::OUTBOX).await;
        let other_db = connect_transaction_test_database("mf_race_access_xfer_winner").await;
        let target_db = other_db.client().database(f.state.db.name());
        let enc_keys = f.state.encryption_keys.clone();
        let nid = node.id.clone();
        let xfer_actor = backup_admin.clone();

        f.reset_monitor();
        f.monitor.lock().unwrap().before_write = Some(InterleavedWrite {
            command: "update",
            collection: NODES,
            action: Box::new(move || {
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(async {
                        node_service::transfer_node_owner(
                            &target_db,
                            &enc_keys,
                            &xfer_actor,
                            &nid,
                            &xfer_actor,
                            10,
                        )
                        .await
                        .unwrap();
                    });
                });
            }),
        });

        let err = expect_err(
            REQUEST
                .scope(
                    (),
                    Box::pin(machine_access::put(
                        State(f.state.clone()),
                        f.auth(),
                        Path((chat.agent_id.clone(), node.id.clone())),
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
                    )),
                )
                .await,
        );
        assert!(
            matches!(err, AppError::MachinePermissionRevoked),
            "mid-tx node transfer must refuse configure with MachinePermissionRevoked, got {err:?}"
        );
        assert!(f.snapshot_monitor().saw_abort);
        let agent = f
            .state
            .db
            .collection::<AssistantAgent>(AGENTS)
            .find_one(doc! {"_id": &chat.agent_id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(agent.machine_access.unwrap().revision, 1);
        assert_eq!(f.rows(machine_model::OUTBOX).await, outbox_before);
        assert!(f.rows(INTENTS).await.iter().all(|row| {
            row.get_document("event").unwrap().get_str("event_type")
                != Ok("machine_capabilities_changed")
        }));
        drop_test_database(&other_db).await;
        f.drop().await;
    }

    // Race 4 (d): saved_logins::create, org-admin demoted mid-tx -> Forbidden, nothing committed
    {
        let f = Fixture::new("mf_race_sl_create").await;
        let (org_id, membership_id, _backup) = setup_org_with_two_admins(&f).await;
        f.clear_intents().await;

        let other_db = connect_transaction_test_database("mf_race_sl_create_winner").await;
        let target_db = other_db.client().database(f.state.db.name());
        let mid = membership_id.clone();

        f.reset_monitor();
        // Fires AFTER erasure_admission pinned the snapshot on personal_owner_write_fences.
        f.monitor.lock().unwrap().before_write = Some(InterleavedWrite {
            command: "update",
            collection: USERS,
            action: Box::new(move || {
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(async {
                        org_service::update_membership(
                            &target_db,
                            &mid,
                            Some(OrgRole::Member),
                            None,
                            None,
                        )
                        .await
                        .unwrap();
                    });
                });
            }),
        });

        let query: saved_logins::Owner =
            serde_json::from_value(json!({"owner_id": org_id})).unwrap();
        let err = expect_err(
            REQUEST
                .scope(
                    (),
                    Box::pin(saved_logins::create(
                        State(f.state.clone()),
                        f.auth(),
                        Query(query),
                        Json(saved_login_input("org-login")),
                    )),
                )
                .await,
        );
        assert!(matches!(err, AppError::Forbidden(_)), "got {err:?}");
        assert!(f.snapshot_monitor().saw_abort);
        assert!(f.rows(SAVED_LOGINS).await.is_empty());
        assert!(f.rows(INTENTS).await.iter().all(|row| {
            row.get_document("event").unwrap().get_str("event_type") != Ok("saved_login_created")
        }));
        drop_test_database(&other_db).await;
        f.drop().await;
    }

    // Race 5 (d): saved_logins::replace, org-admin demoted mid-tx -> Forbidden, login unchanged
    {
        let f = Fixture::new("mf_race_sl_replace").await;
        let (org_id, membership_id, _backup) = setup_org_with_two_admins(&f).await;
        let login = saved_login_service::put(
            &f.state.db,
            &f.state.encryption_keys,
            &f.owner,
            &org_id,
            None,
            saved_login_input("initial-label"),
        )
        .await
        .unwrap();
        f.clear_intents().await;

        let logins_before = f.rows(SAVED_LOGINS).await;
        let other_db = connect_transaction_test_database("mf_race_sl_replace_winner").await;
        let target_db = other_db.client().database(f.state.db.name());
        let mid = membership_id.clone();

        f.reset_monitor();
        f.monitor.lock().unwrap().before_write = Some(InterleavedWrite {
            command: "update",
            collection: USERS,
            action: Box::new(move || {
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(async {
                        org_service::update_membership(
                            &target_db,
                            &mid,
                            Some(OrgRole::Member),
                            None,
                            None,
                        )
                        .await
                        .unwrap();
                    });
                });
            }),
        });

        let err = expect_err(
            REQUEST
                .scope(
                    (),
                    Box::pin(saved_logins::replace(
                        State(f.state.clone()),
                        f.auth(),
                        Path(login.id.clone()),
                        Json(saved_login_input("updated-label")),
                    )),
                )
                .await,
        );
        assert!(matches!(err, AppError::Forbidden(_)), "got {err:?}");
        assert!(f.snapshot_monitor().saw_abort);
        assert_eq!(f.rows(SAVED_LOGINS).await, logins_before);
        assert!(f.rows(INTENTS).await.iter().all(|row| {
            row.get_document("event").unwrap().get_str("event_type") != Ok("saved_login_replaced")
        }));
        drop_test_database(&other_db).await;
        f.drop().await;
    }

    // Race 6 (d): saved_logins::delete, org-admin demoted mid-tx (AFTER delete_one ran in tx!)
    //             -> Forbidden, delete rolled back, login still exists!
    {
        let f = Fixture::new("mf_race_sl_delete").await;
        let (org_id, membership_id, _backup) = setup_org_with_two_admins(&f).await;
        let login = saved_login_service::put(
            &f.state.db,
            &f.state.encryption_keys,
            &f.owner,
            &org_id,
            None,
            saved_login_input("keep-me"),
        )
        .await
        .unwrap();
        f.clear_intents().await;

        let logins_before = f.rows(SAVED_LOGINS).await;
        let other_db = connect_transaction_test_database("mf_race_sl_delete_winner").await;
        let target_db = other_db.client().database(f.state.db.name());
        let mid = membership_id.clone();

        f.reset_monitor();
        f.monitor.lock().unwrap().before_write = Some(InterleavedWrite {
            command: "update",
            collection: USERS,
            action: Box::new(move || {
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(async {
                        org_service::update_membership(
                            &target_db,
                            &mid,
                            Some(OrgRole::Member),
                            None,
                            None,
                        )
                        .await
                        .unwrap();
                    });
                });
            }),
        });

        let err = REQUEST
            .scope(
                (),
                Box::pin(saved_logins::delete(
                    State(f.state.clone()),
                    f.auth(),
                    Path(login.id.clone()),
                )),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Forbidden(_)), "got {err:?}");
        assert!(f.snapshot_monitor().saw_abort);
        assert_eq!(f.rows(SAVED_LOGINS).await, logins_before);
        let still_exists = f
            .state
            .db
            .collection::<SavedLogin>(SAVED_LOGINS)
            .find_one(doc! {"_id": &login.id})
            .await
            .unwrap();
        assert!(still_exists.is_some());
        assert!(f.rows(INTENTS).await.iter().all(|row| {
            row.get_document("event").unwrap().get_str("event_type") != Ok("saved_login_deleted")
        }));
        drop_test_database(&other_db).await;
        f.drop().await;
    }

    // Race 7 (Addition B): machine_update::policy & machine_update::start, org-admin demoted mid-tx
    {
        for is_start in [false, true] {
            let f = Fixture::new(if is_start {
                "mf_race_upd_start_demote"
            } else {
                "mf_race_upd_policy_demote"
            })
            .await;
            let (org_id, membership_id, _backup) = setup_org_with_two_admins(&f).await;
            let node = test_node(&org_id, true);
            f.state
                .db
                .collection::<Node>(NODES)
                .insert_one(&node)
                .await
                .unwrap();
            f.clear_intents().await;

            let updates_before = f.rows(UPDATES).await;
            let other_db = connect_transaction_test_database(if is_start {
                "mf_race_upd_start_w"
            } else {
                "mf_race_upd_policy_w"
            })
            .await;
            let target_db = other_db.client().database(f.state.db.name());
            let mid = membership_id.clone();

            f.reset_monitor();
            // Fires AFTER `update` on `nodes` pinned the transaction snapshot!
            f.monitor.lock().unwrap().before_write = Some(InterleavedWrite {
                command: "update",
                collection: USERS,
                action: Box::new(move || {
                    tokio::task::block_in_place(|| {
                        tokio::runtime::Handle::current().block_on(async {
                            org_service::update_membership(
                                &target_db,
                                &mid,
                                Some(OrgRole::Member),
                                None,
                                None,
                            )
                            .await
                            .unwrap();
                        });
                    });
                }),
            });

            let err = if is_start {
                REQUEST
                    .scope(
                        (),
                        Box::pin(machine_update::start(
                            State(f.state.clone()),
                            f.auth(),
                            Path(node.id.clone()),
                        )),
                    )
                    .await
                    .unwrap_err()
            } else {
                REQUEST
                    .scope(
                        (),
                        Box::pin(machine_update::policy(
                            State(f.state.clone()),
                            f.auth(),
                            Path(node.id.clone()),
                            Json(serde_json::from_value(json!({"automatic": true})).unwrap()),
                        )),
                    )
                    .await
                    .unwrap_err()
            };
            assert!(
                matches!(err, AppError::MachineNotAllowed),
                "is_start={is_start}: expected MachineNotAllowed, got {err:?}"
            );
            assert!(f.snapshot_monitor().saw_abort);
            assert_eq!(f.rows(UPDATES).await, updates_before);
            assert!(f.rows(INTENTS).await.iter().all(|row| {
                let ev = row.get_document("event").unwrap().get_str("event_type");
                ev != Ok("machine_update_policy_changed") && ev != Ok("machine_update_requested")
            }));
            drop_test_database(&other_db).await;
            f.drop().await;
        }
    }

    // Race 8 (Addition B): machine_update::policy & machine_update::start, concurrent node transfer
    {
        for is_start in [false, true] {
            let f = Fixture::new(if is_start {
                "mf_race_upd_start_xfer"
            } else {
                "mf_race_upd_policy_xfer"
            })
            .await;
            let (org_id, _membership_id, backup_admin) = setup_org_with_two_admins(&f).await;
            let node = test_node(&org_id, true);
            f.state
                .db
                .collection::<Node>(NODES)
                .insert_one(&node)
                .await
                .unwrap();
            f.clear_intents().await;

            let updates_before = f.rows(UPDATES).await;
            let other_db = connect_transaction_test_database(if is_start {
                "mf_race_upd_start_xw"
            } else {
                "mf_race_upd_policy_xw"
            })
            .await;
            let target_db = other_db.client().database(f.state.db.name());
            let enc_keys = f.state.encryption_keys.clone();
            let nid = node.id.clone();
            let xfer_actor = backup_admin.clone();

            f.reset_monitor();
            f.monitor.lock().unwrap().before_write = Some(InterleavedWrite {
                command: "update",
                collection: NODES,
                action: Box::new(move || {
                    tokio::task::block_in_place(|| {
                        tokio::runtime::Handle::current().block_on(async {
                            node_service::transfer_node_owner(
                                &target_db,
                                &enc_keys,
                                &xfer_actor,
                                &nid,
                                &xfer_actor,
                                10,
                            )
                            .await
                            .unwrap();
                        });
                    });
                }),
            });

            let err = if is_start {
                REQUEST
                    .scope(
                        (),
                        Box::pin(machine_update::start(
                            State(f.state.clone()),
                            f.auth(),
                            Path(node.id.clone()),
                        )),
                    )
                    .await
                    .unwrap_err()
            } else {
                REQUEST
                    .scope(
                        (),
                        Box::pin(machine_update::policy(
                            State(f.state.clone()),
                            f.auth(),
                            Path(node.id.clone()),
                            Json(serde_json::from_value(json!({"automatic": true})).unwrap()),
                        )),
                    )
                    .await
                    .unwrap_err()
            };
            assert!(
                matches!(err, AppError::NodeNotFound(_)),
                "is_start={is_start}: expected NodeNotFound, got {err:?}"
            );
            assert_eq!(f.rows(UPDATES).await, updates_before);
            assert!(f.rows(INTENTS).await.is_empty());
            drop_test_database(&other_db).await;
            f.drop().await;
        }
    }
}

// ============================================================================
// Hot-path checks: zero added reads on platform binding & machine update reads
// ============================================================================

#[tokio::test]
async fn followup_hot_paths_add_zero_database_commands() {
    // 1. platform_binding_service::live_for_sender
    {
        let f = Fixture::new("mf_hot_live_sender").await;
        let profile = setup_platform_bot(&f, "100").await;
        let (_, conf) =
            approve_telegram_binding_request(&f, &profile, &f.owner, "99001", 3001, false).await;
        platform_binding_service::confirm_from_chat(
            &f.state.db,
            f.state.auth_device_hmac_key.as_slice(),
            &profile,
            "99001",
            "99001",
            &conf,
        )
        .await
        .unwrap();
        f.reset_monitor();
        let row = REQUEST
            .scope(
                (),
                platform_binding_service::live_for_sender(&f.state.db, &profile, "99001", "99001"),
            )
            .await
            .unwrap();
        assert!(row.is_some());
        let snap = f.snapshot_monitor();
        assert!(snap.transaction_commands.is_empty());
        assert_eq!(
            snap.commands,
            vec![
                ("find".into(), BINDINGS.into()),
                ("find".into(), USERS.into())
            ]
        );
        f.drop().await;
    }

    // 2. machine_update_service::get
    {
        let f = Fixture::new("mf_hot_update_get").await;
        let node = test_node(&f.owner, true);
        f.state
            .db
            .collection::<Node>(NODES)
            .insert_one(&node)
            .await
            .unwrap();
        f.reset_monitor();
        let row = REQUEST
            .scope((), machine_update_service::get(&f.state.db, &node))
            .await
            .unwrap();
        assert!(!row.automatic);
        let snap = f.snapshot_monitor();
        assert!(snap.transaction_commands.is_empty());
        assert_eq!(snap.commands, vec![("find".into(), UPDATES.into())]);
        f.drop().await;
    }
}
