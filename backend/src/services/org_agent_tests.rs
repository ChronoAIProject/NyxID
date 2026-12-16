use super::{
    assistant_acknowledgement_service as acks, assistant_nyxagent as engine,
    assistant_team_service as team, feature_flag_service as flags, org_agent_service as org_agents,
};
use crate::{
    models::{
        api_key::ApiKey,
        assistant_agent::{AgentGrants, AssistantAgent},
        assistant_conversation::AssistantConversation,
        org_membership::OrgRole,
        user::UserType,
    },
    test_utils::*,
};
use mongodb::bson::{self, doc};
use uuid::Uuid;

pub(crate) struct Fixture {
    pub(crate) readiness: tokio::task::JoinHandle<()>,
    pub(crate) state: crate::AppState,
    pub(crate) admin: String,
    pub(crate) member: String,
    pub(crate) viewer: String,
    pub(crate) outsider: String,
    pub(crate) org: String,
}

async fn assigned_thread(
    f: &Fixture,
    actor: &str,
    thread: &AssistantConversation,
) -> AssistantConversation {
    let nyxbot =
        super::assistant_authority_tests::new_orchestrator(&f.state, actor, "Coordinate").await;
    super::assistant_authority_tests::pin_assignment(
        &f.state.db,
        actor,
        &thread.id,
        Some(&nyxbot.id),
    )
    .await
}

#[tokio::test]
async fn org_agent_upload_drafts_keep_member_identity_privacy_and_live_access() {
    use super::assistant_upload_service::owner_scope;
    use crate::handlers::assistant_uploads::{self, Draft};
    use axum::{Json, extract::State};

    let f = Fixture::new("org_agent_upload_drafts").await;
    let (agent, _) = f.create().await;
    flags::set_platform_override(
        &f.state.db,
        flags::NYXAGENT_ENGINE_FLAG_KEY,
        &flags::FlagTarget::Global,
        true,
        &f.admin,
    )
    .await
    .unwrap();
    let mut threads = Vec::new();
    for actor in [&f.admin, &f.member] {
        let Json(response) = Box::pin(assistant_uploads::draft(
            State(f.state.clone()),
            test_auth_user(actor),
            Json(Draft {
                agent_id: Some(agent.id.clone()),
            }),
        ))
        .await
        .unwrap();
        let row = engine::get(&f.state.db, actor, response["id"].as_str().unwrap())
            .await
            .unwrap();
        assert_eq!(&row.user_id, actor);
        assert_eq!(row.agent_owner_id.as_deref(), Some(f.org.as_str()));
        let key = f.key(&row).await;
        assert_eq!(&key.user_id, actor);
        assert_eq!(
            key.assistant_agent_owner_id.as_deref(),
            Some(f.org.as_str())
        );
        owner_scope(&f.state.db, actor, &row.id).await.unwrap();
        threads.push(row.id);
    }
    assert_ne!(threads[0], threads[1]);
    assert!(
        owner_scope(&f.state.db, &f.member, &threads[0])
            .await
            .is_err()
    );
    assert!(
        owner_scope(&f.state.db, &f.admin, &threads[1])
            .await
            .is_err()
    );
    f.revoke(&f.member).await;
    assert!(
        owner_scope(&f.state.db, &f.member, &threads[1])
            .await
            .is_err()
    );
    for actor in [&f.member, &f.viewer, &f.outsider] {
        assert!(
            Box::pin(assistant_uploads::draft(
                State(f.state.clone()),
                test_auth_user(actor),
                Json(Draft {
                    agent_id: Some(agent.id.clone())
                }),
            ))
            .await
            .is_err()
        );
    }
    f.state.db.drop().await.unwrap();
}

impl Fixture {
    pub(crate) async fn new(name: &str) -> Self {
        let db = connect_transaction_test_database(name).await;
        Self::with_db(db).await
    }
    pub(crate) async fn observed(
        name: &str,
    ) -> (
        Self,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use mongodb::event::{EventHandler, command::CommandEvent};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let memberships = Arc::new(AtomicUsize::new(0));
        let reads = Arc::new(AtomicUsize::new(0));
        let (member_count, read_count) = (memberships.clone(), reads.clone());
        let handler = EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event
                && let Ok(collection) = event.command.get_str("find")
            {
                read_count.fetch_add(1, Ordering::SeqCst);
                if collection == crate::models::org_membership::COLLECTION_NAME {
                    member_count.fetch_add(1, Ordering::SeqCst);
                }
            }
        });
        let db = connect_test_database_with_command_handler(name, handler)
            .await
            .unwrap();
        (Self::with_db(db).await, memberships, reads)
    }
    pub(crate) async fn with_db(db: mongodb::Database) -> Self {
        let readiness = super::security_readiness_service::controlled_ready_test_replica(&db).await;
        engine::ensure_indexes(&db).await.unwrap();
        let ids: Vec<_> = (0..5).map(|_| Uuid::new_v4().to_string()).collect();
        for (i, id) in ids.iter().enumerate() {
            let mut user = test_user(
                id,
                if i == 4 {
                    UserType::Org
                } else {
                    UserType::Person
                },
            );
            if i == 4 {
                user.slug = Some("org-agent-team".into());
                user.display_name = Some("Agent Team".into());
            }
            db.collection(crate::models::user::COLLECTION_NAME)
                .insert_one(user)
                .await
                .unwrap();
        }
        // Full access isolates organization ACL tests from owner confirmations.
        // Tests of owner cards select Auto explicitly; routed mode preserves
        // specialist request cards (production defaults to denied).
        for (i, id) in ids.iter().enumerate() {
            db.collection(crate::models::assistant_settings::COLLECTION_NAME)
                .insert_one(crate::models::assistant_settings::AssistantSettings {
                    access_mode: crate::models::assistant_settings::AccessMode::Autopilot,
                    specialist_access_requests: if i < 4 {
                        crate::models::assistant_settings::SpecialistAccessRequests::RoutedToNyxbot
                    } else {
                        crate::models::assistant_settings::SpecialistAccessRequests::Denied
                    },
                    ..crate::models::assistant_settings::AssistantSettings::defaults(id)
                })
                .await
                .unwrap();
        }
        for (i, role) in [OrgRole::Admin, OrgRole::Member, OrgRole::Viewer]
            .into_iter()
            .enumerate()
        {
            db.collection(crate::models::org_membership::COLLECTION_NAME)
                .insert_one(test_membership(&ids[4], &ids[i], role, None))
                .await
                .unwrap();
        }
        Self {
            readiness,
            state: test_app_state(db),
            admin: ids[0].clone(),
            member: ids[1].clone(),
            viewer: ids[2].clone(),
            outsider: ids[3].clone(),
            org: ids[4].clone(),
        }
    }
    async fn flag(&self, enabled: bool) {
        let result = flags::set_platform_override(
            &self.state.db,
            "assistant:org-agents",
            &flags::FlagTarget::Global,
            enabled,
            &self.admin,
        )
        .await;
        if matches!(
            result,
            Err(crate::errors::AppError::SecurityReadinessUnavailable)
        ) {
            let report = super::security_readiness_service::serving_report(
                &self.state.db,
                "assistant:org-agents",
            )
            .await
            .expect("assess org-agent fixture readiness");
            panic!(
                "org-agent flag readiness: enabled={enabled}, activated={}, live_generations={}, blockers={:?}",
                report.activated, report.live_generations, report.serving_blockers
            );
        }
        result.expect("configure org-agent fixture flag");
    }
    pub(crate) fn request(&self, name: &str) -> team::CreateRequest {
        team::CreateRequest {
            name: name.into(),
            description: "Organization specialist".into(),
            display_name: None,
            persona: None,
            voice_instructions: None,
            targets: Default::default(),
            account_read: false,
            machines: None,
            logins: None,
            specialty: None,
            created_by: "user",
        }
    }
    pub(crate) async fn create(&self) -> (AssistantAgent, AssistantConversation) {
        self.flag(true).await;
        team::create_specialist_for(
            &self.state.db,
            &self.state.encryption_keys,
            &self.admin,
            &self.org,
            self.request("researcher"),
        )
        .await
        .unwrap()
        .unwrap()
    }
    pub(crate) async fn service(&self, owner: &str, slug: &str) -> String {
        let endpoint = Uuid::new_v4().to_string();
        let id = Uuid::new_v4().to_string();
        self.state
            .db
            .collection(crate::models::user_endpoint::COLLECTION_NAME)
            .insert_one(test_user_endpoint(
                &endpoint,
                owner,
                slug,
                "https://example.invalid",
                None,
                None,
            ))
            .await
            .unwrap();
        self.state
            .db
            .collection(crate::models::user_service::COLLECTION_NAME)
            .insert_one(test_user_service(&id, owner, slug, &endpoint, None, None))
            .await
            .unwrap();
        id
    }
    pub(crate) async fn key(&self, row: &AssistantConversation) -> ApiKey {
        self.state
            .db
            .collection(crate::models::api_key::COLLECTION_NAME)
            .find_one(doc! {"_id": &row.credential_api_key_id})
            .await
            .unwrap()
            .unwrap()
    }
    pub(crate) async fn patch_member_role(
        &self,
        admin: &str,
        role: OrgRole,
    ) -> axum::http::StatusCode {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let (_, private) = crate::routes::build_router_with_state(self.state.clone());
        let router = private.with_state(self.state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let token = crate::crypto::jwt::generate_access_token(
            &self.state.jwt_keys,
            &self.state.config,
            &Uuid::parse_str(admin).unwrap(),
            "read write",
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let response = reqwest::Client::new()
            .patch(format!(
                "http://{address}/api/v1/orgs/{}/members/{}",
                self.org, self.member
            ))
            .bearer_auth(token)
            .json(&serde_json::json!({"role":role}))
            .send()
            .await
            .unwrap();
        server.abort();
        response.status()
    }

    pub(crate) async fn repromote_member(&self) {
        for role in [OrgRole::Viewer, OrgRole::Member] {
            assert_eq!(
                self.patch_member_role(&self.admin, role).await,
                axum::http::StatusCode::OK
            );
        }
    }

    pub(crate) async fn revoke(&self, person: &str) {
        self.state
            .db
            .collection::<bson::Document>(crate::models::org_membership::COLLECTION_NAME)
            .update_one(
                doc! {"org_user_id": &self.org, "member_user_id": person},
                doc! {"$set": {"revoked_at": bson::DateTime::now()}},
            )
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn org_agent_auth_resolves_access_once_and_reuses_only_within_request() {
    use std::sync::atomic::Ordering;
    let (f, memberships, _) = Fixture::observed("org_agent_request_snapshot").await;
    let (agent, row) = f.create().await;
    let upload = super::assistant_upload_service::upload(
        &f.state.db,
        &f.state.encryption_keys,
        &f.admin,
        &row.id,
        "report.txt",
        b"Member attachment".to_vec(),
    )
    .await
    .unwrap();
    let private = engine::begin_turn(
        &f.state.db,
        &f.admin,
        &engine::TurnRequest {
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: vec![upload.id.clone()],
            conversation_id: Some(row.id.clone()),
            agent_id: None,
            text: "Read attachment".into(),
            model: None,
            access_mode: None,
        },
        &f.state.encryption_keys,
    )
    .await
    .unwrap();
    // A member's private thread of an organization agent: the member's own
    // message never reports to NyxBot and no group membership applies.
    assert_eq!(private.agent_owner_id.as_deref(), Some(f.org.as_str()));
    assert_eq!(private.active_turn.as_ref().unwrap().report_to, None);
    assert!(!private.active_turn.as_ref().unwrap().with_nyxbot);
    let service = f.service(&f.org, "allowed").await;
    team::set_grants(
        &f.state.db,
        &f.admin,
        &agent.id,
        team::GrantChange::Add(AgentGrants {
            service_ids: vec![service.clone()],
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    let key = f.key(&row).await;
    memberships.store(0, Ordering::SeqCst);
    let auth = crate::mw::auth::api_key_auth_user(&f.state.db, &key, None, None, None)
        .await
        .unwrap();
    assert_eq!(auth.allowed_service_ids, vec![service.clone()]);
    let chat = acks::for_key_with_access(
        &f.state.db,
        &f.admin,
        Some(&key.id),
        auth.org_agent_access.as_ref(),
    )
    .await
    .unwrap()
    .unwrap();
    org_agents::chat_agent(&f.state.db, &chat).await.unwrap();
    super::machine_service::visible_nodes(&f.state.db, &chat)
        .await
        .unwrap();
    assert!(
        acks::service_gate(&f.state.db, &chat, &service, "allowed", "Allowed", false)
            .await
            .unwrap()
            .is_none()
    );
    org_agents::authorize_execution(&f.state.db, &auth, Some(&service))
        .await
        .unwrap();
    let attachment = super::assistant_upload_service::read(
        &f.state.db,
        &f.state.encryption_keys,
        &chat,
        &serde_json::json!({"attachment_id": upload.id}),
    )
    .await
    .unwrap();
    assert_eq!(attachment["text"], "Member attachment");
    assert_eq!(
        memberships.load(Ordering::SeqCst),
        1,
        "auth, chat, grants, attachments and final execution share one access resolution"
    );

    f.revoke(&f.admin).await;
    org_agents::authorize_execution(&f.state.db, &auth, Some(&service))
        .await
        .unwrap();
    assert_eq!(
        memberships.load(Ordering::SeqCst),
        1,
        "an admitted request retains its snapshot"
    );
    assert!(
        crate::mw::auth::api_key_auth_user(&f.state.db, &key, None, None, None)
            .await
            .is_err()
    );
    assert_eq!(
        memberships.load(Ordering::SeqCst),
        2,
        "a new authentication rechecks membership"
    );

    let mut missing = auth.clone();
    missing.org_agent_access = None;
    assert!(
        org_agents::authorize_execution(&f.state.db, &missing, Some(&service))
            .await
            .is_err()
    );
    let mut foreign_actor = auth.clone();
    foreign_actor.user_id = Uuid::parse_str(&f.outsider).unwrap();
    assert!(
        org_agents::authorize_execution(&f.state.db, &foreign_actor, Some(&service))
            .await
            .is_err()
    );
    let mut foreign_owner = auth.clone();
    foreign_owner.assistant_agent_owner_id = Some(Uuid::new_v4().to_string());
    assert!(
        org_agents::authorize_execution(&f.state.db, &foreign_owner, Some(&service))
            .await
            .is_err()
    );
    for owner in [None, Some(f.admin.clone())] {
        let mut unbound = auth.clone();
        unbound.assistant_agent_owner_id = owner;
        assert!(
            org_agents::authorize_execution(&f.state.db, &unbound, Some(&service))
                .await
                .is_err()
        );
    }
    assert_eq!(memberships.load(Ordering::SeqCst), 2);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_ordinary_key_auth_keeps_no_read_fast_path() {
    use std::sync::atomic::Ordering;
    let (f, memberships, reads) = Fixture::observed("org_agent_ordinary_fast_path").await;
    let (_, row) = f.create().await;
    let mut key = f.key(&row).await;
    key.assistant_agent_owner_id = None;
    key.allow_auto_connected_services = false;
    memberships.store(0, Ordering::SeqCst);
    reads.store(0, Ordering::SeqCst);
    let auth = crate::mw::auth::api_key_auth_user(&f.state.db, &key, None, None, None)
        .await
        .unwrap();
    assert!(auth.org_agent_access.is_none());
    org_agents::authorize_execution(&f.state.db, &auth, None)
        .await
        .unwrap();
    assert_eq!(memberships.load(Ordering::SeqCst), 0);
    assert_eq!(
        reads.load(Ordering::SeqCst),
        1,
        "only the existing active-person read; no org, service or node reads"
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_creation_gate_and_role_matrix() {
    let f = Fixture::new("org_agent_roles").await;
    assert!(
        team::create_specialist_for(
            &f.state.db,
            &f.state.encryption_keys,
            &f.admin,
            &f.org,
            f.request("disabled")
        )
        .await
        .is_err()
    );
    f.flag(true).await;
    for actor in [&f.admin, &f.member] {
        let (agent, row) = team::create_specialist_for(
            &f.state.db,
            &f.state.encryption_keys,
            actor,
            &f.org,
            f.request(if actor == &f.admin {
                "admin-agent"
            } else {
                "member-agent"
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(agent.user_id, f.org);
        assert_eq!(row.user_id, *actor);
        assert!(agent.home_conversation_id.is_none());
        assert!(
            org_agents::require_use(&f.state.db, &f.member, &agent)
                .await
                .is_ok()
        );
        assert!(
            org_agents::require_maintain(&f.state.db, &f.member, &agent)
                .await
                .is_ok()
        );
        assert!(team::agent(&f.state.db, &f.viewer, &agent.id).await.is_ok());
        assert!(
            org_agents::require_use(&f.state.db, &f.viewer, &agent)
                .await
                .is_err()
        );
        assert!(
            team::maintained_agent(&f.state.db, &f.viewer, &agent.id)
                .await
                .is_err()
        );
        assert!(
            team::agent(&f.state.db, &f.outsider, &agent.id)
                .await
                .is_err()
        );
    }
    for actor in [&f.viewer, &f.outsider] {
        assert!(
            team::create_specialist_for(
                &f.state.db,
                &f.state.encryption_keys,
                actor,
                &f.org,
                f.request("denied")
            )
            .await
            .is_err()
        );
    }
    assert!(team::ensure_nyxbot(&f.state.db, &f.org).await.is_err());
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_threads_are_private_and_memory_is_shared() {
    let f = Fixture::new("org_agent_privacy").await;
    let (agent, first) = f.create().await;
    let second = team::home_thread_for(&f.state.db, &f.state.encryption_keys, &f.member, &agent)
        .await
        .unwrap();
    assert_ne!(first.id, second.id);
    assert_eq!(second.user_id, f.member);
    assert!(
        engine::get(&f.state.db, &f.member, &first.id)
            .await
            .is_err()
    );
    assert!(
        engine::get(&f.state.db, &f.admin, &second.id)
            .await
            .is_err()
    );
    for (person, row) in [(&f.admin, &first), (&f.member, &second)] {
        let rows = team::threads_for(&f.state.db, person, &agent, 100)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, row.id);
        let summary = team::summaries(&f.state.db, person, false, false, 0)
            .await
            .unwrap();
        assert_eq!(
            summary[0].home_conversation_id.as_deref(),
            Some(row.id.as_str())
        );
    }
    let note = team::remember(
        &f.state.db,
        &f.member,
        &agent.id,
        "Public team convention",
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        team::agent(&f.state.db, &f.admin, &agent.id)
            .await
            .unwrap()
            .memory[0]
            .id,
        note.id
    );
    assert!(
        team::remember(&f.state.db, &f.viewer, &agent.id, "denied", None)
            .await
            .is_err()
    );
    team::forget(&f.state.db, &f.admin, &agent.id, &note.id)
        .await
        .unwrap();
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_revocation_refuses_key_tool_turn_and_queued_work() {
    let f = Fixture::new("org_agent_revoke").await;
    let (agent, _) = f.create().await;
    let row = team::home_thread_for(&f.state.db, &f.state.encryption_keys, &f.member, &agent)
        .await
        .unwrap();
    let key = f.key(&row).await;
    let auth = crate::mw::auth::api_key_auth_user(&f.state.db, &key, None, None, None)
        .await
        .unwrap();
    assert_eq!(auth.user_id.to_string(), f.member);
    assert_eq!(
        auth.assistant_agent_owner_id.as_deref(),
        Some(f.org.as_str())
    );
    f.flag(false).await; // creation flag never disables membership enforcement
    f.revoke(&f.member).await;
    assert!(
        crate::mw::auth::api_key_auth_user(&f.state.db, &key, None, None, None)
            .await
            .is_err()
    );
    assert!(
        acks::for_key(&f.state.db, &f.member, Some(&key.id))
            .await
            .is_err()
    );
    assert!(
        engine::begin_turn(
            &f.state.db,
            &f.member,
            &engine::TurnRequest {
                acknowledgement_id: None,
                retry_of: None,
                attachment_ids: Vec::new(),
                conversation_id: Some(row.id.clone()),
                agent_id: None,
                text: "Next request".into(),
                model: None,
                access_mode: None
            },
            &f.state.encryption_keys
        )
        .await
        .is_err()
    );
    assert!(
        engine::begin_turn(
            &f.state.db,
            &f.member,
            &engine::TurnRequest {
                acknowledgement_id: None,
                retry_of: None,
                attachment_ids: Vec::new(),
                conversation_id: None,
                agent_id: Some(agent.id),
                text: "New request".into(),
                model: None,
                access_mode: None
            },
            &f.state.encryption_keys
        )
        .await
        .is_err()
    );
    assert!(engine::get(&f.state.db, &f.member, &row.id).await.is_err());
    assert!(
        engine::rename(&f.state.db, &f.member, &row.id, "Forbidden")
            .await
            .is_err()
    );
    assert!(
        engine::list(&f.state.db, &f.member, 100, None, None)
            .await
            .unwrap()
            .is_empty()
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_demotion_and_inactive_owner_revoke_existing_keys() {
    let f = Fixture::new("org_agent_demote").await;
    let (agent, row) = f.create().await;
    let key = f.key(&row).await;
    f.state
        .db
        .collection::<bson::Document>(crate::models::assistant_message::COLLECTION_NAME)
        .insert_one(doc! {
            "_id": Uuid::new_v4().to_string(), "user_id": &f.admin,
            "conversation_id": &row.id, "turn_id": Uuid::new_v4().to_string(),
            "seq": 1_i64, "role": "user",
            "status": "completed", "text": "Private member context",
            "created_at": bson::DateTime::now(),
        })
        .await
        .unwrap();
    assert!(
        team::direct_chats_note(
            &f.state.db,
            &f.admin,
            chrono::Utc::now() - chrono::Duration::minutes(1)
        )
        .await
        .unwrap()
        .contains("Private member context")
    );
    f.state
        .db
        .collection::<bson::Document>(crate::models::org_membership::COLLECTION_NAME)
        .update_one(
            doc! {"org_user_id": &f.org, "member_user_id": &f.admin},
            doc! {"$set": {"role": "viewer"}},
        )
        .await
        .unwrap();
    assert!(
        crate::mw::auth::api_key_auth_user(&f.state.db, &key, None, None, None)
            .await
            .is_err()
    );
    assert!(
        team::threads_for(&f.state.db, &f.admin, &agent, 100)
            .await
            .is_err()
    );
    assert!(
        team::direct_chats_note(
            &f.state.db,
            &f.admin,
            chrono::Utc::now() - chrono::Duration::minutes(1)
        )
        .await
        .unwrap()
        .is_empty()
    );
    assert!(
        team::update_agent(
            &f.state.db,
            &f.admin,
            &agent.id,
            None,
            Some("No"),
            Default::default()
        )
        .await
        .is_err()
    );
    f.state
        .db
        .collection::<bson::Document>(crate::models::user::COLLECTION_NAME)
        .update_one(doc! {"_id": &f.org}, doc! {"$set": {"is_active": false}})
        .await
        .unwrap();
    assert!(
        team::agent(&f.state.db, &f.member, &agent.id)
            .await
            .is_err()
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_grants_refuse_personal_cross_org_and_account_resources() {
    let f = Fixture::new("org_agent_grants").await;
    let (agent, _) = f.create().await;
    let other_org = Uuid::new_v4().to_string();
    f.state
        .db
        .collection(crate::models::user::COLLECTION_NAME)
        .insert_one(test_user(&other_org, UserType::Org))
        .await
        .unwrap();
    f.state
        .db
        .collection(crate::models::org_membership::COLLECTION_NAME)
        .insert_one(test_membership(&other_org, &f.member, OrgRole::Admin, None))
        .await
        .unwrap();
    for owner in [&f.admin, &f.member, &f.outsider, &other_org] {
        let id = f.service(owner, "personal").await;
        assert!(
            team::set_grants(
                &f.state.db,
                &f.member,
                &agent.id,
                team::GrantChange::Add(AgentGrants {
                    service_ids: vec![id],
                    ..Default::default()
                })
            )
            .await
            .is_err()
        );
    }
    assert!(
        team::set_grants(
            &f.state.db,
            &f.admin,
            &agent.id,
            team::GrantChange::Add(AgentGrants {
                account_read: true,
                ..Default::default()
            })
        )
        .await
        .is_err()
    );
    let id = f.service(&f.org, "org-service").await;
    team::set_grants(
        &f.state.db,
        &f.member,
        &agent.id,
        team::GrantChange::Add(AgentGrants {
            service_ids: vec![id],
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_grants_scopes_sync_across_person_owned_keys() {
    let f = Fixture::new("org_agent_sync").await;
    let (agent, first) = f.create().await;
    let second = team::home_thread_for(&f.state.db, &f.state.encryption_keys, &f.member, &agent)
        .await
        .unwrap();
    let service = f.service(&f.org, "org-service").await;
    team::set_grants(
        &f.state.db,
        &f.member,
        &agent.id,
        team::GrantChange::Add(AgentGrants {
            service_ids: vec![service.clone()],
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    set_agent_operation_scopes_enabled(&f.state.db, &f.admin, true).await;
    let selection = crate::models::agent_operation_scope::OperationSelection {
        expected_revision: 0,
        all_operations: false,
        endpoint_ids: vec![],
        contract_digest: None,
        inputs: Default::default(),
        rules: vec![],
    };
    super::agent_operation_scope_service::set(
        &f.state.db,
        &f.member,
        &agent.id,
        &service,
        &selection,
        false,
    )
    .await
    .unwrap();
    for row in [&first, &second] {
        let key = f.key(row).await;
        assert_eq!(key.user_id, row.user_id);
        assert_eq!(key.allowed_service_ids, vec![service.clone()]);
        assert!(
            key.assistant_operation_scopes[&service]
                .operations
                .is_empty()
        );
    }
    team::destroy(&f.state.db, &f.member, &agent.id)
        .await
        .unwrap();
    for row in [&first, &second] {
        assert!(!f.key(row).await.is_active);
    }
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_live_service_intersection_and_final_routing_guard() {
    let f = Fixture::new("org_agent_intersection").await;
    let (agent, first) = f.create().await;
    let allowed = f.service(&f.org, "allowed").await;
    let denied = f.service(&f.org, "denied").await;
    let personal = f.service(&f.admin, "personal").await;
    team::set_grants(
        &f.state.db,
        &f.admin,
        &agent.id,
        team::GrantChange::Add(AgentGrants {
            service_ids: vec![allowed.clone(), denied.clone()],
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    f.state
        .db
        .collection::<bson::Document>(crate::models::org_membership::COLLECTION_NAME)
        .update_one(
            doc! {"org_user_id": &f.org, "member_user_id": &f.admin},
            doc! {"$set": {"allowed_service_ids": [&allowed]}},
        )
        .await
        .unwrap();
    let key = f.key(&first).await;
    let auth = crate::mw::auth::api_key_auth_user(&f.state.db, &key, None, None, None)
        .await
        .unwrap();
    assert_eq!(auth.allowed_service_ids, vec![allowed.clone()]);
    assert!(
        org_agents::authorize_execution(&f.state.db, &auth, Some(&allowed))
            .await
            .is_ok()
    );
    for id in [Some(denied.as_str()), Some(personal.as_str()), None] {
        assert!(
            org_agents::authorize_execution(&f.state.db, &auth, id)
                .await
                .is_err()
        );
    }
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_nyxbot_explicit_org_resolution_and_specialist_refusal() {
    let f = Fixture::new("org_agent_tools").await;
    let (agent, _) = f.create().await;
    for selector in [&f.org, "org-agent-team", "Agent Team"] {
        let args = serde_json::json!({"org": selector, "agent": "researcher"});
        let resolved = org_agents::tool_arguments(&f.state.db, &f.member, true, &args)
            .await
            .unwrap();
        assert_eq!(resolved["agent"], agent.id);
        assert_eq!(resolved["org"], f.org);
        assert!(
            org_agents::tool_arguments(&f.state.db, &f.viewer, true, &args)
                .await
                .is_err()
        );
        assert!(
            org_agents::tool_arguments(&f.state.db, &f.outsider, true, &args)
                .await
                .is_err()
        );
        assert!(
            org_agents::tool_arguments(&f.state.db, &f.member, false, &args)
                .await
                .is_err()
        );
    }
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn nyxbot_delegates_to_usable_org_agents_with_qualified_names() {
    let f = Fixture::new("org_agent_nyxbot_delegation").await;
    let (agent, _) = f.create().await;

    // ID, qualified name and the unique bare name all resolve for a Member.
    assert_eq!(
        team::delegable_specialist(&f.state.db, &f.member, &agent.id)
            .await
            .unwrap()
            .id,
        agent.id
    );
    assert_eq!(
        team::delegable_specialist(&f.state.db, &f.member, "org-agent-team/researcher")
            .await
            .unwrap()
            .id,
        agent.id
    );
    assert_eq!(
        team::delegable_specialist(&f.state.db, &f.member, "researcher")
            .await
            .unwrap()
            .id,
        agent.id
    );
    let member_thread =
        team::home_thread_for(&f.state.db, &f.state.encryption_keys, &f.member, &agent)
            .await
            .unwrap();
    assert_eq!(member_thread.user_id, f.member);
    assert_eq!(
        member_thread.agent_owner_id.as_deref(),
        Some(f.org.as_str())
    );
    assert_eq!(f.key(&member_thread).await.user_id, f.member);
    let member_thread = assigned_thread(&f, &f.member, &member_thread).await;
    let access = org_agents::resolve_key_access(&f.state.db, &f.member, Some(&f.org))
        .await
        .unwrap();
    let chat = acks::for_key_with_access(
        &f.state.db,
        &f.member,
        Some(&member_thread.credential_api_key_id),
        access.as_ref(),
    )
    .await
    .unwrap()
    .unwrap();
    let (value, card) = acks::service_gate(
        &f.state.db,
        &chat,
        "missing-service",
        "missing-service",
        "Missing service",
        false,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(value["error"], "acknowledgement_required");
    assert_eq!(card.unwrap().decider, "orchestrator");
    assert!(
        team::delegable_specialist(&f.state.db, &f.viewer, &agent.id)
            .await
            .is_err()
    );

    // A second usable organization makes a bare name ambiguous, while the
    // qualified selector remains deterministic.
    let second_org = Uuid::new_v4().to_string();
    let mut org = test_user(&second_org, UserType::Org);
    org.slug = Some("second-agent-team".into());
    org.display_name = Some("Second Agent Team".into());
    f.state
        .db
        .collection(crate::models::user::COLLECTION_NAME)
        .insert_one(org)
        .await
        .unwrap();
    f.state
        .db
        .collection(crate::models::org_membership::COLLECTION_NAME)
        .insert_one(test_membership(
            &second_org,
            &f.member,
            OrgRole::Member,
            None,
        ))
        .await
        .unwrap();
    let (second, _) = team::create_specialist_for(
        &f.state.db,
        &f.state.encryption_keys,
        &f.member,
        &second_org,
        f.request("researcher"),
    )
    .await
    .unwrap()
    .unwrap();
    let error = team::delegable_specialist(&f.state.db, &f.member, "researcher")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("org-agent-team/researcher"));
    assert!(error.to_string().contains("second-agent-team/researcher"));
    assert_eq!(
        team::delegable_specialist(&f.state.db, &f.member, "second-agent-team/researcher")
            .await
            .unwrap()
            .id,
        second.id
    );

    // Personal specialists retain precedence over every organization match.
    let (personal, _) = team::create_specialist(
        &f.state.db,
        &f.state.encryption_keys,
        &f.member,
        f.request("researcher"),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        team::delegable_specialist(&f.state.db, &f.member, "researcher")
            .await
            .unwrap()
            .id,
        personal.id
    );

    let roster = team::roster_note(&f.state.db, &f.member).await.unwrap();
    assert!(roster.contains("org-agent-team/researcher"));
    assert!(roster.contains("second-agent-team/researcher"));
    let viewer_roster = team::roster_note(&f.state.db, &f.viewer).await.unwrap();
    assert!(!viewer_roster.contains("org-agent-team/researcher"));
    f.revoke(&f.member).await;
    assert!(
        team::home_thread_for(&f.state.db, &f.state.encryption_keys, &f.member, &agent)
            .await
            .is_err()
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_roster_skips_flag_resolution_without_org_rows() {
    use std::sync::atomic::Ordering;
    let (f, memberships, reads) = Fixture::observed("org_agent_personal_roster_reads").await;
    team::create_specialist(
        &f.state.db,
        &f.state.encryption_keys,
        &f.member,
        f.request("personal"),
    )
    .await
    .unwrap()
    .unwrap();
    team::ensure_nyxbot(&f.state.db, &f.member).await.unwrap();
    memberships.store(0, Ordering::SeqCst);
    reads.store(0, Ordering::SeqCst);
    let baseline = team::summaries(&f.state.db, &f.member, false, false, 0)
        .await
        .unwrap();
    assert_eq!(baseline.len(), 1);
    let baseline_memberships = memberships.load(Ordering::SeqCst);
    let baseline_reads = reads.load(Ordering::SeqCst);
    memberships.store(0, Ordering::SeqCst);
    reads.store(0, Ordering::SeqCst);
    assert!(
        team::roster_note(&f.state.db, &f.member)
            .await
            .unwrap()
            .contains("personal")
    );
    assert_eq!(memberships.load(Ordering::SeqCst), baseline_memberships);
    assert_eq!(reads.load(Ordering::SeqCst), baseline_reads);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_delegation_discovery_rechecks_flag_membership_and_owner() {
    let f = Fixture::new("org_agent_delegation_discovery").await;
    let (agent, _) = f.create().await;
    for actor in [&f.admin, &f.member] {
        let rows = team::delegation_summaries(&f.state.db, actor, false, 0)
            .await
            .unwrap();
        let row = rows.iter().find(|row| row.id == agent.id).unwrap();
        assert_eq!(row.owner_name.as_deref(), Some("Agent Team"));
        assert_eq!(row.delegation_name(), "org-agent-team/researcher");
    }
    for actor in [&f.viewer, &f.outsider] {
        assert!(
            team::delegation_summaries(&f.state.db, actor, false, 0)
                .await
                .unwrap()
                .is_empty()
        );
    }
    let (personal, _) = team::create_specialist(
        &f.state.db,
        &f.state.encryption_keys,
        &f.member,
        f.request("personal"),
    )
    .await
    .unwrap()
    .unwrap();
    f.flag(false).await;
    let rows = team::delegation_summaries(&f.state.db, &f.member, false, 0)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, personal.id);
    for selector in [agent.id.as_str(), "org-agent-team/researcher", "researcher"] {
        assert!(
            team::delegable_specialist(&f.state.db, &f.member, selector)
                .await
                .is_err()
        );
    }
    assert_eq!(
        team::delegable_specialist(&f.state.db, &f.member, "personal")
            .await
            .unwrap()
            .id,
        personal.id
    );
    f.flag(true).await;
    f.revoke(&f.member).await;
    let rows = team::delegation_summaries(&f.state.db, &f.member, false, 0)
        .await
        .unwrap();
    assert!(rows.iter().all(|row| row.id != agent.id));
    f.state
        .db
        .collection::<bson::Document>(crate::models::user::COLLECTION_NAME)
        .update_one(doc! {"_id": &f.org}, doc! {"$set": {"is_active": false}})
        .await
        .unwrap();
    assert!(
        team::delegation_summaries(&f.state.db, &f.admin, false, 0)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        team::delegable_specialist(&f.state.db, &f.admin, &agent.id)
            .await
            .is_err()
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_maintainer_requests_keep_cards_and_sync_every_member_key() {
    use crate::models::assistant_acknowledgement::{
        AssistantAcknowledgement, COLLECTION_NAME as ACKS,
    };
    use std::sync::atomic::Ordering;
    let (f, memberships, _) = Fixture::observed("org_agent_maintainer_permission_cards").await;
    let (agent, admin_thread) = f.create().await;
    let member_thread =
        team::home_thread_for(&f.state.db, &f.state.encryption_keys, &f.member, &agent)
            .await
            .unwrap();
    let service = f.service(&f.org, "requested-service").await;
    let admin_thread = assigned_thread(&f, &f.admin, &admin_thread).await;
    let chat = acks::for_key(
        &f.state.db,
        &f.admin,
        Some(&admin_thread.credential_api_key_id),
    )
    .await
    .unwrap()
    .unwrap();
    memberships.store(0, Ordering::SeqCst);
    let (value, card) = acks::service_gate(
        &f.state.db,
        &chat,
        &service,
        "requested-service",
        "Requested service",
        false,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(value["error"], "acknowledgement_required");
    let card = card.expect("maintainers retain their permission cards");
    assert_eq!(card.decider, "orchestrator");
    assert_eq!(
        memberships.load(Ordering::SeqCst),
        1,
        "resolve once without a request snapshot"
    );
    let decided = Box::pin(acks::decide_as(
        &f.state.db,
        &f.admin,
        None,
        &card.id,
        true,
        acks::Decider::Nyxbot,
        None,
    ))
    .await
    .unwrap();
    assert_eq!(decided.status, "allowed");
    assert!(
        team::agent(&f.state.db, &f.admin, &agent.id)
            .await
            .unwrap()
            .grants
            .service_ids
            .contains(&service)
    );
    for thread in [&admin_thread, &member_thread] {
        assert!(f.key(thread).await.allowed_service_ids.contains(&service));
    }

    let access = org_agents::resolve_key_access(&f.state.db, &f.admin, Some(&f.org))
        .await
        .unwrap();
    let chat = acks::for_key_with_access(
        &f.state.db,
        &f.admin,
        Some(&admin_thread.credential_api_key_id),
        access.as_ref(),
    )
    .await
    .unwrap()
    .unwrap();
    memberships.store(0, Ordering::SeqCst);
    assert!(
        acks::service_gate(
            &f.state.db,
            &chat,
            &service,
            "requested-service",
            "Requested service",
            false,
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(
        memberships.load(Ordering::SeqCst),
        0,
        "granted calls reuse auth access"
    );
    let (_, account_card) = acks::account_gate(&f.state.db, &chat)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(account_card.unwrap().decider, "orchestrator");
    assert_eq!(
        memberships.load(Ordering::SeqCst),
        0,
        "ungranted requests reuse auth access"
    );

    let (value, is_error) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &chat,
        "nyxid__request_agent_skills",
        &serde_json::json!({"agent": agent.id, "skill": "org-guidance", "version": "1.0"}),
    ))
    .await;
    assert!(is_error);
    assert_eq!(value["error"], "acknowledgement_required");
    let skills = f
        .state
        .db
        .collection::<AssistantAcknowledgement>(ACKS)
        .find_one(doc! {"conversation_id": &admin_thread.id, "kind": "skills"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(skills.decider, "orchestrator");
    assert_eq!(skills.status, "pending");

    // A card created while maintaining the org never preserves that authority
    // after membership is revoked, even when the caller retained its snapshot.
    f.revoke(&f.admin).await;
    assert!(
        Box::pin(acks::decide_as(
            &f.state.db,
            &f.admin,
            None,
            &skills.id,
            true,
            acks::Decider::Nyxbot,
            None,
        ))
        .await
        .is_err()
    );
    assert_eq!(
        f.state
            .db
            .collection::<AssistantAcknowledgement>(ACKS)
            .find_one(doc! {"_id": &skills.id})
            .await
            .unwrap()
            .unwrap()
            .status,
        "pending"
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_member_keeps_maintenance_cards_but_revocation_blocks_new_and_legacy_requests() {
    use crate::models::assistant_acknowledgement::{
        AssistantAcknowledgement, COLLECTION_NAME as ACKS,
    };
    let f = Fixture::new("org_agent_permission_deciders").await;
    let (agent, admin_thread) = f.create().await;
    let thread = team::home_thread_for(&f.state.db, &f.state.encryption_keys, &f.member, &agent)
        .await
        .unwrap();
    let thread = assigned_thread(&f, &f.member, &thread).await;
    // The shipped agent-maintenance ACL includes Members, independently of
    // write authority on other org resources. Keep that behavior unchanged.
    // Internal callers without an auth snapshot must resolve live authority.
    let chat = acks::for_key(&f.state.db, &f.member, Some(&thread.credential_api_key_id))
        .await
        .unwrap()
        .unwrap();
    assert!(chat.org_agent_access.is_none());
    let service = f.service(&f.org, "member-requested").await;
    let (value, card) = acks::service_gate(
        &f.state.db,
        &chat,
        &service,
        "member-requested",
        "Requested service",
        false,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(value["error"], "acknowledgement_required");
    let card = card.unwrap();
    assert_eq!(card.decider, "orchestrator");
    let decided = Box::pin(acks::decide_as(
        &f.state.db,
        &f.member,
        None,
        &card.id,
        true,
        acks::Decider::Nyxbot,
        None,
    ))
    .await
    .unwrap();
    assert_eq!(decided.status, "allowed");
    for row in [&admin_thread, &thread] {
        assert!(f.key(row).await.allowed_service_ids.contains(&service));
    }
    let (_, account) = acks::account_gate(&f.state.db, &chat)
        .await
        .unwrap()
        .unwrap();
    let account = account.unwrap();
    assert_eq!(account.decider, "orchestrator");
    // A card never overrides the existing ban on personal account grants.
    assert!(
        Box::pin(acks::decide_as(
            &f.state.db,
            &f.member,
            None,
            &account.id,
            true,
            acks::Decider::Nyxbot,
            None,
        ))
        .await
        .is_err()
    );

    for kind in ["machine", "saved_login", "skills"] {
        let card = Box::pin(acks::request(
            &f.state.db,
            &chat,
            acks::Request {
                kind,
                service: None,
                tool: None,
                arguments: None,
                summary: "Request permission",
                platform: false,
            },
        ))
        .await
        .unwrap();
        assert_eq!(card.decider, "orchestrator");
    }
    // Ordinary action confirmations still belong to the acting person.
    let action = Box::pin(acks::request(
        &f.state.db,
        &chat,
        acks::Request {
            kind: "action",
            service: None,
            tool: Some("test_action"),
            arguments: Some(&serde_json::json!({"id": "selected"})),
            summary: "Change the selected object",
            platform: false,
        },
    ))
    .await
    .unwrap();
    assert_eq!(action.decider, "user");
    assert_eq!(
        Box::pin(acks::decide_as(
            &f.state.db,
            &f.member,
            Some(&thread.id),
            &action.id,
            true,
            acks::Decider::User,
            None,
        ))
        .await
        .unwrap()
        .status,
        "allowed"
    );
    assert_eq!(f.key(&thread).await.scopes, "proxy");

    // A legacy pending card must not preserve maintenance authority following
    // a demotion. Both NyxBot decision modes check live ACL inside the transaction.
    let mut legacy = card;
    legacy.id = Uuid::new_v4().to_string();
    legacy.status = "pending".into();
    f.state
        .db
        .collection::<AssistantAcknowledgement>(ACKS)
        .insert_one(&legacy)
        .await
        .unwrap();
    f.state
        .db
        .collection::<bson::Document>(crate::models::org_membership::COLLECTION_NAME)
        .update_one(
            doc! {"org_user_id": &f.org, "member_user_id": &f.member},
            doc! {"$set": {"role": "viewer"}},
        )
        .await
        .unwrap();
    let before = f
        .state
        .db
        .collection::<AssistantAcknowledgement>(ACKS)
        .count_documents(doc! {"conversation_id": &thread.id})
        .await
        .unwrap();
    assert!(
        acks::service_gate(
            &f.state.db,
            &chat,
            "missing",
            "missing",
            "Missing service",
            false,
        )
        .await
        .is_err()
    );
    assert!(acks::account_gate(&f.state.db, &chat).await.is_err());
    for kind in ["service", "account", "machine", "saved_login", "skills"] {
        assert!(
            Box::pin(acks::request(
                &f.state.db,
                &chat,
                acks::Request {
                    kind,
                    service: None,
                    tool: None,
                    arguments: None,
                    summary: "Request permission",
                    platform: false,
                },
            ))
            .await
            .is_err()
        );
    }
    for (tool, args) in [
        (
            "nyxid__request_agent_skills",
            serde_json::json!({
                "agent": agent.id, "skill": "org-guidance", "version": "1.0"
            }),
        ),
        (
            "nyxid__request_agent_operations",
            serde_json::json!({
                "subagent": agent.id, "service_id": service,
                "selection": {"expected_revision": 0, "all_operations": true}
            }),
        ),
    ] {
        let (value, is_error) = Box::pin(crate::handlers::assistant_team::execute_tool(
            &f.state, &chat, tool, &args,
        ))
        .await;
        assert!(is_error);
        assert_ne!(value["error"], "acknowledgement_required");
    }
    for decider in [acks::Decider::Nyxbot, acks::Decider::NyxbotOwnerConfirmed] {
        assert!(
            Box::pin(acks::decide_as(
                &f.state.db,
                &f.member,
                None,
                &legacy.id,
                true,
                decider,
                None,
            ))
            .await
            .is_err()
        );
    }
    assert_eq!(
        f.state
            .db
            .collection::<AssistantAcknowledgement>(ACKS)
            .find_one(doc! {"_id": &legacy.id})
            .await
            .unwrap()
            .unwrap()
            .status,
        "pending"
    );
    assert_eq!(
        f.state
            .db
            .collection::<AssistantAcknowledgement>(ACKS)
            .count_documents(doc! {"conversation_id": &thread.id})
            .await
            .unwrap(),
        before
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_member_key_cannot_escape_agent_grants() {
    let f = Fixture::new("org_agent_key_edits").await;
    let (_, row) = f.create().await;
    assert!(
        super::key_service::update_api_key_scope_with_expected_state_version(
            &f.state.db,
            &f.admin,
            Some(&f.admin),
            &row.credential_api_key_id,
            None,
            None,
            None,
            None,
            None,
            Some(true),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .is_err()
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_platform_billing_uses_acting_person() {
    let f = Fixture::new("org_agent_billing").await;
    let (agent, _) = f.create().await;
    let row = team::home_thread_for(&f.state.db, &f.state.encryption_keys, &f.member, &agent)
        .await
        .unwrap();
    let key = f.key(&row).await;
    let auth = crate::mw::auth::api_key_auth_user(&f.state.db, &key, None, None, None)
        .await
        .unwrap();
    let payer = super::billing::owner_resolver::BillingOwnerResolver::new(f.state.db.clone())
        .resolve_for_ordinary_execution(
            &auth.user_id.to_string(),
            &f.org,
            crate::models::usage_meter::CredentialClass::NyxidManagedMaster,
        )
        .await
        .unwrap();
    assert_eq!(payer.owner_id, f.member);
    f.state.db.drop().await.unwrap();
}

struct NoOrnn;
#[async_trait::async_trait]
impl super::agent_skill_service::OrnnReader for NoOrnn {
    async fn get(&self, _: &str) -> crate::errors::AppResult<Vec<u8>> {
        panic!("removing an existing pin must not fetch external content")
    }
}

#[tokio::test]
async fn org_agent_skills_removal_acl_and_mandatory_add_card() {
    let f = Fixture::new("org_agent_skills").await;
    let (agent, _) = f.create().await;
    let reference = crate::models::catalog_skill_revision::SkillReference {
        source: "ornn".into(),
        skill_id: Uuid::new_v4().to_string(),
        name: "Team guide".into(),
        version: "1.0".into(),
        sha256: "a".repeat(64),
        dependencies: vec![],
        disabled: false,
    };
    let selection = super::agent_skill_service::Selection {
        expected_revision: 0,
        skills: vec![reference.clone()],
    };
    // Addition cannot bypass the one-use human card even for a maintainer.
    assert!(
        super::agent_skill_service::set(
            &f.state.db,
            &NoOrnn,
            &f.member,
            &agent.id,
            &selection,
            false
        )
        .await
        .is_err()
    );
    f.state
        .db
        .collection::<bson::Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &agent.id},
            doc! {"$set": {"skills": bson::to_bson(&vec![reference]).unwrap()}},
        )
        .await
        .unwrap();
    let removal = super::agent_skill_service::Selection {
        expected_revision: 0,
        skills: vec![],
    };
    assert!(
        super::agent_skill_service::set(
            &f.state.db,
            &NoOrnn,
            &f.viewer,
            &agent.id,
            &removal,
            false
        )
        .await
        .is_err()
    );
    let result = super::agent_skill_service::set(
        &f.state.db,
        &NoOrnn,
        &f.member,
        &agent.id,
        &removal,
        false,
    )
    .await
    .unwrap();
    assert!(result.skills.is_empty());
    assert_eq!(result.revision, 1);
    f.revoke(&f.member).await;
    assert!(
        super::agent_skill_service::set(
            &f.state.db,
            &NoOrnn,
            &f.member,
            &agent.id,
            &removal,
            false
        )
        .await
        .is_err()
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_guest_refusal_and_legacy_personal_compatibility() {
    let f = Fixture::new("org_agent_legacy").await;
    let (org_agent, row) = f.create().await;
    f.state
        .db
        .collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .update_one(doc! {"_id": &row.id}, doc! {"$set": {"guest_turn": true}})
        .await
        .unwrap();
    assert!(
        acks::for_key(&f.state.db, &f.admin, Some(&row.credential_api_key_id))
            .await
            .is_err()
    );
    let (personal, thread) = team::create_specialist_for(
        &f.state.db,
        &f.state.encryption_keys,
        &f.admin,
        &f.admin,
        f.request("personal"),
    )
    .await
    .unwrap()
    .unwrap();
    let mut legacy = bson::to_document(&personal).unwrap();
    for field in [
        "skills",
        "skills_revision",
        "skill_metadata",
        "operation_scopes",
        "operation_scope_revisions",
    ] {
        legacy.remove(field);
    }
    let restored: AssistantAgent = bson::from_document(legacy).unwrap();
    assert!(restored.skills.is_empty());
    assert!(restored.operation_scopes.is_empty());
    assert!(
        team::agent(&f.state.db, &f.member, &personal.id)
            .await
            .is_err()
    );
    f.revoke(&f.admin).await;
    let key = f.key(&thread).await;
    assert!(
        crate::mw::auth::api_key_auth_user(&f.state.db, &key, None, None, None)
            .await
            .is_ok()
    );
    assert!(
        team::agent(&f.state.db, &f.admin, &org_agent.id)
            .await
            .is_err()
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_machine_gateway_checks_member_and_node_owner_live() {
    use crate::models::node::{Node, NodeStatus};
    use std::sync::atomic::Ordering;
    let (f, memberships, _) = Fixture::observed("org_agent_machine").await;
    let (agent, _) = f.create().await;
    let row = team::home_thread_for(&f.state.db, &f.state.encryption_keys, &f.member, &agent)
        .await
        .unwrap();
    let (_, token, _) = super::node_service::create_registration_token_for_actor(
        &f.state.db,
        &f.admin,
        &f.org,
        "org-machine",
        100,
        300,
    )
    .await
    .unwrap();
    let (mut node, _, _) =
        super::node_service::register_node(&f.state.db, &f.state.encryption_keys, &token, None)
            .await
            .unwrap();
    node.status = NodeStatus::Online;
    node.machine = Some(nyxid_machine::MachineProfile {
        version: 1,
        runtime_id: Uuid::new_v4().to_string(),
        shell: true,
        ..Default::default()
    });
    f.state
        .db
        .collection::<Node>(crate::models::node::COLLECTION_NAME)
        .replace_one(doc! {"_id": &node.id}, &node)
        .await
        .unwrap();
    team::set_grants(
        &f.state.db,
        &f.member,
        &agent.id,
        team::GrantChange::Machine {
            base: Box::new(team::GrantChange::Add(Default::default())),
            machines: Some(vec![node.id.clone()]),
            logins: None,
            mode: team::MachineGrantMode::Add,
        },
    )
    .await
    .unwrap();
    // This fixture represents an existing shared v1 assignment after cutover.
    f.state.db.collection::<bson::Document>(crate::models::assistant_agent::COLLECTION_NAME).update_one(doc! {"_id": &agent.id},doc! {"$set": {format!("machine_access.assignments.{}",node.id): bson::to_bson(&crate::models::machine_access::Assignment { capabilities: nyxid_machine::authority::Capabilities {shell:true,..Default::default()},legacy:true,..Default::default()}).unwrap()}}).await.unwrap();
    let row = engine::begin_turn(
        &f.state.db,
        &f.member,
        &engine::TurnRequest {
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: Vec::new(),
            conversation_id: Some(row.id.clone()),
            agent_id: None,
            text: "Use the organization machine".into(),
            model: None,
            access_mode: None,
        },
        &f.state.encryption_keys,
    )
    .await
    .unwrap();
    let chat = acks::for_key(&f.state.db, &f.member, Some(&row.credential_api_key_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        super::machine_service::visible_nodes(&f.state.db, &chat)
            .await
            .unwrap()
            .len(),
        1
    );
    let job = super::machine_service::issue_job(&f.state.db, &chat, &node, 120, vec![])
        .await
        .unwrap();
    memberships.store(0, Ordering::SeqCst);
    let auth = crate::handlers::machine_gateway::job_auth(&f.state, &job)
        .await
        .unwrap();
    assert_eq!(
        memberships.load(Ordering::SeqCst),
        1,
        "machine gateway authentication shares its access resolution"
    );
    assert_eq!(auth.user_id.to_string(), f.member);
    assert_eq!(
        auth.assistant_agent_owner_id.as_deref(),
        Some(f.org.as_str())
    );
    f.state
        .db
        .collection::<Node>(crate::models::node::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &node.id},
            doc! {"$set": {"user_id": &f.member}},
        )
        .await
        .unwrap();
    assert!(
        crate::handlers::machine_gateway::job_auth(&f.state, &job)
            .await
            .is_err()
    );
    f.state
        .db
        .collection::<Node>(crate::models::node::COLLECTION_NAME)
        .update_one(doc! {"_id": &node.id}, doc! {"$set": {"user_id": &f.org}})
        .await
        .unwrap();
    f.revoke(&f.member).await;
    assert!(
        crate::handlers::machine_gateway::job_auth(&f.state, &job)
            .await
            .is_err()
    );
    assert!(
        super::machine_service::visible_nodes(&f.state.db, &chat)
            .await
            .is_err()
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_nyxbot_widening_card_belongs_to_requesting_member() {
    use serde_json::json;
    let f = Fixture::new("org_agent_cards").await;
    let (agent, _) = f.create().await;
    let service = f.service(&f.org, "allowed").await;
    team::set_grants(
        &f.state.db,
        &f.member,
        &agent.id,
        team::GrantChange::Add(AgentGrants {
            service_ids: vec![service.clone()],
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    set_agent_operation_scopes_enabled(&f.state.db, &f.admin, true).await;
    super::agent_operation_scope_service::set(
        &f.state.db,
        &f.member,
        &agent.id,
        &service,
        &crate::models::agent_operation_scope::OperationSelection {
            expected_revision: 0,
            all_operations: false,
            endpoint_ids: vec![],
            contract_digest: None,
            inputs: Default::default(),
            rules: vec![],
        },
        false,
    )
    .await
    .unwrap();
    super::assistant_settings_service::update(
        &f.state.db,
        &f.member,
        super::assistant_settings_service::Update {
            access_mode: Some(crate::models::assistant_settings::AccessMode::Nyxmode),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let nyxbot = team::ensure_nyxbot(&f.state.db, &f.member).await.unwrap();
    let home = team::home_thread(&f.state.db, &f.state.encryption_keys, &nyxbot)
        .await
        .unwrap();
    let chat = acks::for_key(&f.state.db, &f.member, Some(&home.credential_api_key_id))
        .await
        .unwrap()
        .unwrap();
    let mut args = json!({"org": "org-agent-team", "subagent": agent.id, "service_id": service, "selection": {"expected_revision": 1, "all_operations": true}});
    let (card, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &chat,
        "nyxid__set_agent_operations",
        &args,
    ))
    .await;
    assert!(error);
    assert_eq!(card["decider"], "user");
    // The card binds the compiled contract; its original arguments no longer apply.
    let original = args.clone();
    args = card["retry_arguments"].clone();
    assert!(args["selection"]["contract_digest"].is_string());
    let id = card["acknowledgement_id"].as_str().unwrap();
    assert!(
        acks::decide(&f.state.db, &f.admin, &home.id, id, true)
            .await
            .is_err()
    );
    acks::decide(&f.state.db, &f.member, &home.id, id, true)
        .await
        .unwrap();
    let mut without_digest = original;
    without_digest["acknowledgement_id"] = json!(id);
    let (_, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &chat,
        "nyxid__set_agent_operations",
        &without_digest,
    ))
    .await;
    assert!(error, "a confirmed retry must carry the reviewed contract");
    args["acknowledgement_id"] = json!(id);
    let (_, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &chat,
        "nyxid__set_agent_operations",
        &args,
    ))
    .await;
    assert!(!error);
    let (_, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &chat,
        "nyxid__set_agent_operations",
        &args,
    ))
    .await;
    assert!(error);
    f.revoke(&f.member).await;
    let (_, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &chat,
        "nyxid__list_subagents",
        &json!({"org": f.org}),
    ))
    .await;
    assert!(error);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_skills_card_pin_read_and_live_access() {
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::io::{Cursor, Write};
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path, query_param},
    };
    let f = Fixture::new("org_agent_skill_native").await;
    let (agent, row) = f.create().await;
    let upstream = MockServer::start().await;
    let mut catalog = test_auto_connected_catalog_service();
    catalog.slug = "ornn-api".into();
    catalog.base_url = upstream.uri();
    catalog.identity_propagation_mode = "jwt".into();
    f.state
        .db
        .collection::<crate::models::downstream_service::DownstreamService>(
            crate::models::downstream_service::COLLECTION_NAME,
        )
        .insert_one(&catalog)
        .await
        .unwrap();
    // Isolate skill pinning/organization authority from the separate generic
    // service-approval policy. Native Ornn reads still traverse the real proxy.
    for actor in [&f.member, &f.admin] {
        super::approval_service::set_service_approval_config(
            &f.state.db,
            actor,
            &catalog.id,
            &catalog.name,
            Some(false),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    }
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("SKILL.md", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"Pinned team guidance").unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    let id = Uuid::new_v4().to_string();
    let pin = crate::models::catalog_skill_revision::SkillReference {
        source: "ornn".into(),
        skill_id: id.clone(),
        name: "team-guide".into(),
        version: "1.0".into(),
        sha256: hex::encode(Sha256::digest(&bytes)),
        dependencies: vec![],
        disabled: false,
    };
    Mock::given(method("GET")).and(path(format!("/api/v1/skills/{id}"))).and(query_param("version","1.0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":{"guid":id,"name":pin.name,"version":"1.0","description":"Team guidance","skillHash":pin.sha256}}))).mount(&upstream).await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/skills/{id}/closure")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":{"items":[]}})))
        .mount(&upstream)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/skills/{id}/versions/1.0/download")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
        .mount(&upstream)
        .await;
    let nyxbot = team::ensure_nyxbot(&f.state.db, &f.member).await.unwrap();
    let home = team::home_thread(&f.state.db, &f.state.encryption_keys, &nyxbot)
        .await
        .unwrap();
    let managing = acks::for_key(&f.state.db, &f.member, Some(&home.credential_api_key_id))
        .await
        .unwrap()
        .unwrap();
    super::assistant_settings_service::update(
        &f.state.db,
        &f.member,
        super::assistant_settings_service::Update {
            access_mode: Some(crate::models::assistant_settings::AccessMode::Nyxmode),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut args = json!({"org": f.org, "agent": agent.id, "selection": {"expected_revision": 0, "skills": [pin]}});
    let (card, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &managing,
        "nyxid__set_agent_skills",
        &args,
    ))
    .await;
    assert!(error);
    assert_eq!(card["decider"], "user");
    let ack = card["acknowledgement_id"].as_str().unwrap();
    assert!(
        acks::decide(&f.state.db, &f.admin, &home.id, ack, true)
            .await
            .is_err()
    );
    acks::decide(&f.state.db, &f.member, &home.id, ack, true)
        .await
        .unwrap();
    args["acknowledgement_id"] = json!(ack);
    let (_, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &managing,
        "nyxid__set_agent_skills",
        &args,
    ))
    .await;
    assert!(!error);
    let (_, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &managing,
        "nyxid__set_agent_skills",
        &args,
    ))
    .await;
    assert!(error);
    // The same signed pin must work through an ungranted concrete organization
    // connection, with a real live thread/key and current organization access.
    let endpoint = Uuid::new_v4().to_string();
    let connection = Uuid::new_v4().to_string();
    f.state
        .db
        .collection(crate::models::user_endpoint::COLLECTION_NAME)
        .insert_one(test_user_endpoint(
            &endpoint,
            &f.org,
            "Ornn",
            &upstream.uri(),
            None,
            Some(&catalog.id),
        ))
        .await
        .unwrap();
    let mut service = test_user_service(
        &connection,
        &f.org,
        "org-ornn",
        &endpoint,
        Some(&catalog.id),
        None,
    );
    service.identity_propagation_mode = "jwt".into();
    f.state
        .db
        .collection(crate::models::user_service::COLLECTION_NAME)
        .insert_one(service)
        .await
        .unwrap();
    let row = engine::begin_turn(
        &f.state.db,
        &f.admin,
        &engine::TurnRequest {
            conversation_id: Some(row.id.clone()),
            text: "Read the attached guide".into(),
            agent_id: None,
            model: None,
            access_mode: None,
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: Vec::new(),
        },
        &f.state.encryption_keys,
    )
    .await
    .unwrap();
    let chat = acks::for_key(&f.state.db, &f.admin, Some(&row.credential_api_key_id))
        .await
        .unwrap()
        .unwrap();
    for (tool, arguments) in [
        ("nyxid__get_agent_skills", json!({"agent": agent.name})),
        (
            "nyxid__get_agent_operations",
            json!({"subagent": agent.name}),
        ),
    ] {
        let (_, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
            &f.state, &chat, tool, &arguments,
        ))
        .await;
        assert!(!error, "a specialist can read its own settings by name");
    }
    let (content, error) = Box::pin(crate::handlers::agent_skills::dispatch(
        &f.state,
        &chat,
        "skill_read",
        &json!({"skill": id}),
    ))
    .await
    .unwrap();
    assert!(!error);
    assert_eq!(content["content"], "Pinned team guidance");
    assert!(content["untrusted_guidance"].as_bool().unwrap());
    let chat = acks::for_key(&f.state.db, &f.admin, Some(&row.credential_api_key_id))
        .await
        .unwrap()
        .unwrap();
    assert!(chat.turn_live);
    assert!(!f.key(&row).await.allowed_service_ids.contains(&connection));
    let before = upstream.received_requests().await.unwrap().len();
    let (content, error) = Box::pin(crate::handlers::agent_skills::dispatch(
        &f.state,
        &chat,
        "skill_read",
        &json!({"skill": id}),
    ))
    .await
    .unwrap();
    assert!(!error);
    assert_eq!(content["content"], "Pinned team guidance");
    assert_eq!(
        upstream.received_requests().await.unwrap().len(),
        before + 1
    );
    let mut outsider = chat.clone();
    outsider.user_id = f.outsider.clone();
    assert!(
        Box::pin(crate::handlers::agent_skills::dispatch(
            &f.state,
            &outsider,
            "skill_read",
            &json!({"skill": id}),
        ))
        .await
        .is_err()
    );
    assert_eq!(
        upstream.received_requests().await.unwrap().len(),
        before + 1
    );
    assert!(
        Box::pin(crate::handlers::agent_skills::dispatch(
            &f.state,
            &managing,
            "skill_read",
            &json!({"skill": id})
        ))
        .await
        .is_err()
    );
    let (_, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &chat,
        "nyxid__set_agent_skills",
        &args,
    ))
    .await;
    assert!(error);
    f.state
        .db
        .collection::<bson::Document>(crate::models::org_membership::COLLECTION_NAME)
        .update_one(
            doc! {"org_user_id": &f.org, "member_user_id": &f.admin},
            doc! {"$set": {"role": "viewer"}},
        )
        .await
        .unwrap();
    assert!(
        Box::pin(crate::handlers::agent_skills::dispatch(
            &f.state,
            &chat,
            "skill_read",
            &json!({"skill": id})
        ))
        .await
        .is_err()
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_rotation_preserves_binding_and_live_revocation() {
    let f = Fixture::new("org_agent_rotation").await;
    let (agent, _) = f.create().await;
    let row = team::home_thread_for(&f.state.db, &f.state.encryption_keys, &f.member, &agent)
        .await
        .unwrap();
    let rotated = super::key_service::rotate_api_key(
        &f.state.db,
        &f.state.encryption_keys,
        &f.member,
        &row.credential_api_key_id,
    )
    .await
    .unwrap();
    let key = f
        .state
        .db
        .collection::<ApiKey>(crate::models::api_key::COLLECTION_NAME)
        .find_one(doc! {"_id": &rotated.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        key.assistant_agent_owner_id.as_deref(),
        Some(f.org.as_str())
    );
    assert_eq!(key.user_id, f.member);
    assert!(
        acks::for_key(&f.state.db, &f.member, Some(&key.id))
            .await
            .unwrap()
            .is_some()
    );
    f.revoke(&f.member).await;
    assert!(
        crate::mw::auth::api_key_auth_user(&f.state.db, &key, None, None, None)
            .await
            .is_err()
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn voice_confirmation_refuses_revoked_org_access_without_a_continuation() {
    Box::pin(async {
        use super::assistant_voice as voice;
        let f = Fixture::new("voice_confirmation_org_revoked").await;
        let (agent, _) = f.create().await;
        let db = &f.state.db;
        voice::ensure_indexes(db).await.unwrap();
        flags::set_platform_override(
            db,
            flags::ASSISTANT_VOICE_FLAG_KEY,
            &flags::FlagTarget::Global,
            true,
            &f.admin,
        )
        .await
        .unwrap();
        let thread = team::home_thread_for(db, &f.state.encryption_keys, &f.member, &agent)
            .await
            .unwrap();
        let request = voice::enqueue(
            db,
            &f.member,
            &thread.id,
            &Uuid::new_v4().to_string(),
            "org-action",
            "Delete the selected object",
        )
        .await
        .unwrap();
        let active = Box::pin(engine::begin_turn_with_voice(
            db,
            &f.member,
            &engine::TurnRequest {
                acknowledgement_id: None,
                retry_of: None,
                conversation_id: Some(thread.id.clone()),
                text: "Delete the selected object".into(),
                attachment_ids: Vec::new(),
                agent_id: None,
                model: None,
                access_mode: None,
            },
            &f.state.encryption_keys,
            Some(&request.id),
        ))
        .await
        .unwrap();
        // A voice turn on the member's private org-agent thread is the
        // member's own work: no report target, no NyxBot group involvement.
        let voice_turn = active.active_turn.as_ref().unwrap();
        assert_eq!(
            voice_turn.voice_request_id.as_deref(),
            Some(request.id.as_str())
        );
        assert_eq!(voice_turn.report_to, None);
        assert!(!voice_turn.with_nyxbot);
        assert_eq!(active.agent_owner_id.as_deref(), Some(f.org.as_str()));
        let mut chat = acks::for_key(db, &f.member, Some(&active.credential_api_key_id))
            .await
            .unwrap()
            .unwrap();
        assert!(!chat.involved());
        // Seed a legacy owner card: revocation must still fence its decision,
        // although new Voice work no longer creates approval requests.
        chat.execution_voice_task = false;
        let card = Box::pin(acks::request(
            db,
            &chat,
            acks::Request {
                kind: "action",
                service: None,
                tool: Some("test_action"),
                arguments: Some(&serde_json::json!({"id":"x"})),
                summary: "Delete the selected object",
                platform: false,
            },
        ))
        .await
        .unwrap();
        assert_eq!(card.voice_request_id.as_deref(), Some(request.id.as_str()));
        f.revoke(&f.member).await;
        // Exercise the transaction directly, beyond the HTTP/preflight org check.
        assert!(
            Box::pin(acks::decide_as(
                db,
                &f.member,
                Some(&thread.id),
                &card.id,
                true,
                acks::Decider::User,
                None,
            ))
            .await
            .is_err()
        );
        let unchanged = db
            .collection::<crate::models::assistant_acknowledgement::AssistantAcknowledgement>(
                crate::models::assistant_acknowledgement::COLLECTION_NAME,
            )
            .find_one(doc! {"_id":&card.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.status, "pending");
        assert!(unchanged.continuation_receipt_id.is_none());
        assert_eq!(
            db.collection::<bson::Document>(crate::models::assistant_voice::REQUESTS)
                .count_documents(doc! {"acknowledgement_id":&card.id})
                .await
                .unwrap(),
            0
        );
        db.drop().await.unwrap();
    })
    .await;
}

/// An organization's specialist is sandboxed like a personal one: under the
/// default (denied) policy its request is refused and audited without a card,
/// whoever's thread it runs in; routed mode then raises NyxBot's card.
#[tokio::test]
async fn org_specialist_access_request_is_denied_by_default_and_routed_when_allowed() {
    use crate::models::assistant_settings::SpecialistAccessRequests;
    let f = Fixture::new("org_specialist_strict_denial").await;
    let (agent, _) = f.create().await;
    let set = |mode: SpecialistAccessRequests| {
        super::assistant_settings_service::update(
            &f.state.db,
            &f.member,
            super::assistant_settings_service::Update {
                specialist_access_requests: Some(mode),
                ..Default::default()
            },
        )
    };
    set(SpecialistAccessRequests::Denied).await.unwrap();
    let thread = team::home_thread_for(&f.state.db, &f.state.encryption_keys, &f.member, &agent)
        .await
        .unwrap();
    // The member's NyxBot assigned this work (issue #1883): only then is a
    // missing grant a NyxBot-routed request rather than a plain report.
    let nyxbot =
        super::assistant_authority_tests::new_orchestrator(&f.state, &f.member, "Coordinate").await;
    let thread = super::assistant_authority_tests::pin_assignment(
        &f.state.db,
        &f.member,
        &thread.id,
        Some(&nyxbot.id),
    )
    .await;
    let access = org_agents::resolve_key_access(&f.state.db, &f.member, Some(&f.org))
        .await
        .unwrap();
    let chat = acks::for_key_with_access(
        &f.state.db,
        &f.member,
        Some(&thread.credential_api_key_id),
        access.as_ref(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(chat.involved());
    let service = f.service(&f.org, "org-wiki").await;
    let (value, card) = acks::service_gate(&f.state.db, &chat, &service, "org-wiki", "Wiki", false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(value, acks::access_request_denied());
    assert!(card.is_none());
    let cards = f
        .state
        .db
        .collection::<bson::Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME);
    assert_eq!(
        cards
            .count_documents(doc! {"conversation_id": &thread.id})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        f.state
            .db
            .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
            .count_documents(doc! {
                "event_type": "mcp_tool_call",
                "event_data.service_id": &service,
            })
            .await
            .unwrap(),
        0,
        "a service-gate refusal must not reach upstream execution or MCP audit"
    );
    let audit = f
        .state
        .db
        .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
        .find_one(
            doc! {"event_type": "assistant_access_request_denied", "event_data.target": &service},
        )
        .await
        .unwrap()
        .expect("org denial audit");
    let data = audit.get_document("event_data").unwrap();
    assert_eq!(data.get_str("requester_agent").unwrap(), agent.id);
    assert_eq!(audit.get_str("user_id").unwrap(), f.member);
    set(SpecialistAccessRequests::RoutedToNyxbot).await.unwrap();
    let (value, card) = acks::service_gate(&f.state.db, &chat, &service, "org-wiki", "Wiki", false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(value["error"], "acknowledgement_required");
    assert_eq!(card.unwrap().decider, "orchestrator");
}

#[tokio::test]
async fn delegation_bare_names_filter_use_acl_before_ambiguity() {
    use crate::errors::AppError;
    let f = Fixture::new("org_delegation_admission").await;
    let (first, _) = f.create().await;
    let second_org = Uuid::new_v4().to_string();
    let mut org = test_user(&second_org, UserType::Org);
    org.slug = Some("second-team".into());
    f.state
        .db
        .collection(crate::models::user::COLLECTION_NAME)
        .insert_one(org)
        .await
        .unwrap();
    f.state
        .db
        .collection(crate::models::org_membership::COLLECTION_NAME)
        .insert_one(test_membership(
            &second_org,
            &f.member,
            OrgRole::Member,
            None,
        ))
        .await
        .unwrap();
    let (second, _) = team::create_specialist_for(
        &f.state.db,
        &f.state.encryption_keys,
        &f.member,
        &second_org,
        f.request("researcher"),
    )
    .await
    .unwrap()
    .unwrap();
    let memberships = f
        .state
        .db
        .collection::<bson::Document>(crate::models::org_membership::COLLECTION_NAME);
    assert!(matches!(
        team::delegable_specialist(&f.state.db, &f.member, "researcher").await,
        Err(AppError::ValidationError(ref message))
            if message == "Agent name is ambiguous; use one of: org-agent-team/researcher, second-team/researcher"
    ));
    memberships
        .update_one(
            doc! {"org_user_id": &second_org, "member_user_id": &f.member},
            doc! {"$set": {"role": "viewer"}},
        )
        .await
        .unwrap();
    assert_eq!(
        team::delegable_specialist(&f.state.db, &f.member, "researcher")
            .await
            .unwrap()
            .id,
        first.id
    );
    // Read admission includes both readable profiles, even though one is unusable.
    assert!(
        team::names_readable_organization_specialist(&f.state.db, &f.member, "researcher")
            .await
            .unwrap()
    );
    // With only the Viewer candidate left, delegation must conceal its existence.
    f.state
        .db
        .collection::<bson::Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .delete_one(doc! {"_id": &first.id})
        .await
        .unwrap();
    assert!(
        matches!(team::delegable_specialist(&f.state.db, &f.member, "researcher").await,
        Err(AppError::NotFound(ref message)) if message == "Agent not found")
    );
    assert!(
        team::names_readable_organization_specialist(&f.state.db, &f.member, "researcher")
            .await
            .unwrap()
    );
    // Read admission rechecks membership and excludes unreadable names and IDs.
    memberships
        .update_one(
            doc! {"org_user_id": &second_org, "member_user_id": &f.member},
            doc! {"$set": {"revoked_at": bson::DateTime::now()}},
        )
        .await
        .unwrap();
    for selector in [second.id.as_str(), "researcher", "second-team/researcher"] {
        assert!(matches!(
            team::delegable_specialist(&f.state.db, &f.member, selector).await,
            Err(AppError::NotFound(_))
        ));
    }
    for selector in ["researcher", "second-team/researcher"] {
        assert!(
            !team::names_readable_organization_specialist(&f.state.db, &f.member, selector)
                .await
                .unwrap()
        );
    }
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn delegation_qualified_flag_error_precedes_org_selector_resolution() {
    use crate::errors::AppError;
    let f = Fixture::new("org_delegation_flag_order").await;
    f.flag(false).await;
    for selector in ["org-agent-team/researcher", "invisible-org/researcher"] {
        assert!(
            matches!(team::delegable_specialist(&f.state.db, &f.member, selector).await,
            Err(AppError::ValidationError(ref message)) if message == "Organization agents are not enabled yet")
        );
    }
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn org_specialist_independent_rights_governance_memory_and_old_keys() {
    use crate::handlers::assistant_team;
    use axum::{
        Json,
        extract::{Path, State},
    };
    let f = Fixture::new("org_specialist_independent_rights").await;
    let db = &f.state.db;
    let (agent, thread) = f.create().await;
    let old_key = f.key(&thread).await;
    let agents = db.collection::<bson::Document>(crate::models::assistant_agent::COLLECTION_NAME);
    team::remember(db, &f.admin, &agent.id, "Organization playbook", None)
        .await
        .unwrap();
    let before = org_agents::governed_agent(db, &f.admin, &agent.id)
        .await
        .unwrap();
    assert_eq!(
        (
            before.org_maintainer_user_ids,
            before.org_user_ids,
            before.org_access_revision
        ),
        (None, None, 0)
    );

    agents.update_one(doc! {"_id":&agent.id},doc! {"$set":{"org_maintainer_user_ids":[&f.admin],"org_user_ids":[&f.member],"org_use_revision":1_i64,"org_maintain_revision":1_i64,"org_access_revision":1_i64}}).await.unwrap();
    let current = team::agent(db, &f.member, &agent.id).await.unwrap();
    assert!(
        org_agents::require_use(db, &f.admin, &current)
            .await
            .is_err()
    );
    assert!(
        org_agents::require_maintain(db, &f.admin, &current)
            .await
            .is_ok()
    );
    assert!(
        team::remember(db, &f.member, &agent.id, "private", None)
            .await
            .is_err()
    );
    assert!(
        org_agents::governed_agent(db, &f.member, &agent.id)
            .await
            .is_err()
    );
    assert!(engine::get(db, &f.admin, &thread.id).await.is_err());
    assert!(
        engine::rename(db, &f.admin, &thread.id, "Renamed")
            .await
            .is_err()
    );
    assert!(
        org_agents::resolve_credential_access(db, &old_key)
            .await
            .is_err()
    );
    let member_thread = team::home_thread_for(db, &f.state.encryption_keys, &f.member, &current)
        .await
        .unwrap();
    let model_agent = team::agent_for_conversation(db, &member_thread)
        .await
        .unwrap();
    assert!(
        model_agent
            .memory
            .iter()
            .any(|note| note.text == "Organization playbook")
    );
    let summaries = team::summaries_for_agents(db, &f.member, vec![current.clone()], 0, None)
        .await
        .unwrap();
    assert!(summaries[0].can_use);
    assert!(!summaries[0].can_maintain && !summaries[0].can_govern);
    assert_eq!(summaries[0].memory_count, 0);
    for role in [OrgRole::Admin, OrgRole::Member, OrgRole::Viewer] {
        let rights = org_agents::member_rights(&f.outsider, &current, role);
        assert!(!rights.can_use && !rights.can_maintain);
        assert_eq!(rights.can_govern, role == OrgRole::Admin);
    }

    agents.update_one(doc! {"_id":&agent.id},doc! {"$set":{"org_maintainer_user_ids":[],"org_user_ids":[&f.member,&f.admin],"org_maintain_revision":2_i64,"org_access_revision":2_i64}}).await.unwrap();
    flags::set_platform_override(
        db,
        flags::NYXAGENT_ENGINE_FLAG_KEY,
        &flags::FlagTarget::Global,
        true,
        &f.admin,
    )
    .await
    .unwrap();
    flags::set_platform_override(
        db,
        flags::NYXAGENT_ENGINE_FLAG_KEY,
        &flags::FlagTarget::User(f.admin.clone()),
        false,
        &f.admin,
    )
    .await
    .unwrap();
    assert!(matches!(
        assistant_team::get_org_access(
            State(f.state.clone()),
            test_auth_user(&f.admin),
            Path(agent.id.clone())
        )
        .await,
        Err(crate::errors::AppError::NotFound(_))
    ));
    flags::set_platform_override(
        db,
        flags::NYXAGENT_ENGINE_FLAG_KEY,
        &flags::FlagTarget::User(f.admin.clone()),
        true,
        &f.admin,
    )
    .await
    .unwrap();
    let Json(policy) = assistant_team::get_org_access(
        State(f.state.clone()),
        test_auth_user(&f.admin),
        Path(agent.id.clone()),
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::to_value(policy).unwrap(),
        serde_json::json!({"maintainers":[],"users":[&f.member,&f.admin],"revision":2,"authoring_available":false})
    );
    assert!(
        assistant_team::get_org_access(
            State(f.state.clone()),
            test_auth_user(&f.viewer),
            Path(agent.id.clone())
        )
        .await
        .is_err()
    );
    assert!(
        org_agents::resolve_credential_access(db, &old_key)
            .await
            .is_err()
    );
    let resumed = engine::begin_turn(
        db,
        &f.admin,
        &engine::TurnRequest {
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: vec![],
            conversation_id: Some(thread.id.clone()),
            agent_id: None,
            text: "Resume".into(),
            model: None,
            access_mode: None,
        },
        &f.state.encryption_keys,
    )
    .await
    .unwrap();
    assert_ne!(resumed.credential_api_key_id, old_key.id);
    assert!(
        org_agents::resolve_credential_access(db, &f.key(&resumed).await)
            .await
            .is_ok()
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_demotion_prunes_only_explicit_selections_and_invalidates_pending_work() {
    let f = Fixture::new("org_agent_demotion_prunes").await;
    let db = &f.state.db;
    let (a, _) = f.create().await;
    let agents = db.collection::<AssistantAgent>(crate::models::assistant_agent::COLLECTION_NAME);
    agents.update_one(doc! {"_id":&a.id}, doc! {"$set":{"org_user_ids":[&f.member,&f.admin],"org_use_revision":4_i64,"org_access_revision":7_i64}}).await.unwrap();
    let membership = super::org_service::get_active_membership(db, &f.org, &f.member)
        .await
        .unwrap()
        .unwrap();
    let mut event = team::event("subagent_settled", "Queued result".into(), Some(&a.id));
    event.source_owner_id = Some(f.org.clone());
    event.source_org_use_revision = 4;
    let mut tx = db.client().start_session().await.unwrap();
    tx.start_transaction().await.unwrap();
    assert!(
        org_agents::event_source_is_live(db, &mut tx, &f.member, &event)
            .await
            .unwrap()
    );
    tx.commit_transaction().await.unwrap();
    super::org_service::update_membership(db, &membership.id, Some(OrgRole::Viewer), None, None)
        .await
        .unwrap();
    let pruned = agents.find_one(doc! {"_id":&a.id}).await.unwrap().unwrap();
    assert_eq!(pruned.org_user_ids, Some(vec![f.admin.clone()]));
    assert_eq!(pruned.org_maintainer_user_ids, None);
    assert_eq!(
        (
            pruned.org_access_revision,
            pruned.org_use_revision,
            pruned.org_maintain_revision
        ),
        (8, 5, 0)
    );
    super::org_service::update_membership(db, &membership.id, Some(OrgRole::Member), None, None)
        .await
        .unwrap();
    assert!(
        org_agents::require_use(db, &f.member, &pruned)
            .await
            .is_err()
    );
    agents
        .update_one(
            doc! {"_id":&a.id},
            doc! {"$addToSet":{"org_user_ids":&f.member}},
        )
        .await
        .unwrap();
    tx.start_transaction().await.unwrap();
    assert!(
        !org_agents::event_source_is_live(db, &mut tx, &f.member, &event)
            .await
            .unwrap()
    );
    tx.commit_transaction().await.unwrap();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_page_batches_memberships_and_stale_maintenance_cannot_commit() {
    use std::sync::atomic::Ordering;
    let (f, members, reads) = Fixture::observed("org_agent_batch_and_fence").await;
    let db = &f.state.db;
    let (a, _) = f.create().await;
    let mut b = a.clone();
    b.id = Uuid::new_v4().to_string();
    b.name = "second-specialist".into();
    b.org_maintainer_user_ids = Some(vec![]);
    let agents = db.collection::<AssistantAgent>(crate::models::assistant_agent::COLLECTION_NAME);
    agents.insert_one(&b).await.unwrap();
    members.store(0, Ordering::SeqCst);
    let both = team::summaries_for_agents(db, &f.member, vec![a.clone(), b.clone()], 0, None)
        .await
        .unwrap();
    assert_eq!(members.load(Ordering::SeqCst), 1);
    assert!(both[0].can_maintain && !both[1].can_maintain && both[1].can_use);
    reads.store(0, Ordering::SeqCst);
    org_agents::owners_for_page(
        db,
        &f.member,
        std::collections::HashSet::from([f.member.as_str()]),
    )
    .await
    .unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 0);

    // The actor fetched a writable profile before a concurrent policy edit committed.
    let stale = team::maintained_agent(db, &f.member, &a.id).await.unwrap();
    agents
        .update_one(
            doc! {"_id":&a.id},
            doc! {"$set":{"org_maintainer_user_ids":[]}, "$inc":{"org_maintain_revision":1_i64}},
        )
        .await
        .unwrap();
    assert!(
        org_agents::update_maintained(
            db,
            &f.member,
            &stale,
            doc! {"_id":&a.id},
            doc! {"$set":{"description":"stale write"}}
        )
        .await
        .is_err()
    );
    assert_eq!(
        agents
            .find_one(doc! {"_id":&a.id})
            .await
            .unwrap()
            .unwrap()
            .description,
        a.description
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_concurrent_member_admissions_avoid_shared_document_writes() {
    use mongodb::event::{EventHandler, command::CommandEvent};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    const MEMBERS: usize = 6;
    let attempts = Arc::new(AtomicUsize::new(0));
    let settlements = Arc::new(AtomicUsize::new(0));
    let settlement_attempts = settlements.clone();
    let observed = attempts.clone();
    let handler = EventHandler::callback(move |event| {
        let CommandEvent::Started(event) = event else {
            return;
        };
        if event.command.get_bool("startTransaction") == Ok(true)
            && event.command.get_str("find")
                == Ok(crate::models::assistant_message::COLLECTION_NAME)
        {
            settlement_attempts.fetch_add(1, Ordering::SeqCst);
        }
        // Each admission attempt reads the owner row with the cleanup exclusion.
        if event.command.get_str("find") == Ok("assistant_conversations")
            && event
                .command
                .get_document("filter")
                .and_then(|filter| filter.get_document("platform_cleanup_pending"))
                .is_ok_and(|condition| condition.get_bool("$ne") == Ok(true))
        {
            observed.fetch_add(1, Ordering::SeqCst);
        }
    });
    let db = connect_test_database_with_command_handler("org_acl_contention", handler)
        .await
        .unwrap();
    let f = Fixture::with_db(db.clone()).await;
    let (one, warmup) = f.create().await;
    let (two, _) = team::create_specialist_for(
        &db,
        &f.state.encryption_keys,
        &f.admin,
        &f.org,
        f.request("second"),
    )
    .await
    .unwrap()
    .unwrap();
    // The first turn creates several collections in an empty test database.
    // Finish that catalog work before measuring concurrent member admissions.
    let admit = |thread: AssistantConversation| {
        let db = db.clone();
        let keys = f.state.encryption_keys.clone();
        async move {
            engine::begin_turn(
                &db,
                &thread.user_id,
                &engine::TurnRequest {
                    conversation_id: Some(thread.id),
                    agent_id: None,
                    text: "Start".into(),
                    attachment_ids: vec![],
                    model: None,
                    access_mode: None,
                    acknowledgement_id: None,
                    retry_of: None,
                },
                &keys,
            )
            .await
        }
    };
    let settle = |row: AssistantConversation| {
        let state = f.state.clone();
        async move {
            let result = engine::TurnResult {
                text: "Finished".into(),
                session_id: None,
                response_id: None,
                error: None,
            };
            let error = engine::finish_turn(
                &state.db,
                &row,
                &row.credential_api_key_id,
                &Uuid::new_v4().to_string(),
                &result,
            )
            .await
            .unwrap();
            assert!(error.is_none());
            crate::handlers::assistant_team::after_turn_boxed(state, row, result.text, error).await;
        }
    };
    settle(admit(warmup).await.unwrap()).await;
    for split in [false, true] {
        let mut threads = Vec::new();
        for n in 0..MEMBERS {
            let person = Uuid::new_v4().to_string();
            db.collection(crate::models::user::COLLECTION_NAME)
                .insert_one(test_user(&person, UserType::Person))
                .await
                .unwrap();
            db.collection(crate::models::org_membership::COLLECTION_NAME)
                .insert_one(test_membership(&f.org, &person, OrgRole::Member, None))
                .await
                .unwrap();
            let agent = if split && n % 2 == 1 { &two } else { &one };
            threads.push(
                team::home_thread_for(&db, &f.state.encryption_keys, &person, agent)
                    .await
                    .unwrap(),
            );
        }
        let read_fence = |collection, id: String, field| {
            let db = db.clone();
            async move {
                db.collection::<bson::Document>(collection)
                    .find_one(doc! {"_id":id})
                    .await
                    .unwrap()
                    .unwrap()
                    .get(field)
                    .cloned()
            }
        };
        let before = [
            read_fence("users", f.org.clone(), "org_channel_fence").await,
            read_fence("assistant_agents", one.id.clone(), "thread_fence").await,
            read_fence("assistant_agents", two.id.clone(), "thread_fence").await,
        ];
        attempts.store(0, Ordering::SeqCst);
        let results = futures::future::join_all(threads.into_iter().map(admit)).await;
        let admitted: Vec<_> = results.into_iter().map(Result::unwrap).collect();
        assert!(admitted.iter().all(|row| row.active_turn.is_some()));
        let total = attempts.load(Ordering::SeqCst);
        assert!(
            (MEMBERS..=MEMBERS + 1).contains(&total),
            "{total} attempts for {MEMBERS} admissions, split={split}"
        );
        settlements.store(0, Ordering::SeqCst);
        futures::future::join_all(admitted.into_iter().map(settle)).await;
        let total = settlements.load(Ordering::SeqCst);
        assert!(
            (MEMBERS..=MEMBERS + 1).contains(&total),
            "{total} attempts for {MEMBERS} settlements, split={split}"
        );
        assert_eq!(
            before,
            [
                read_fence("users", f.org.clone(), "org_channel_fence").await,
                read_fence("assistant_agents", one.id.clone(), "thread_fence").await,
                read_fence("assistant_agents", two.id.clone(), "thread_fence").await,
            ]
        );
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_settled_hook_reaches_queue_after_read_failures() {
    use mongodb::event::{EventHandler, command::CommandEvent};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let queue_scans = Arc::new(AtomicUsize::new(0));
    let observed = queue_scans.clone();
    let handler = EventHandler::callback(move |event| {
        if let CommandEvent::Started(event) = event
            && event.command.get_str("find") == Ok("assistant_conversations")
            && event
                .command
                .get_document("filter")
                .is_ok_and(|f| f.contains_key("pending_events.created_at"))
        {
            observed.fetch_add(1, Ordering::SeqCst);
        }
    });
    let db = connect_test_database_with_command_handler("org_hook_queue", handler)
        .await
        .unwrap();
    let f = Fixture::with_db(db.clone()).await;
    let (agent, thread) = f.create().await;
    let row = engine::begin_turn(
        &db,
        &f.admin,
        &engine::TurnRequest {
            conversation_id: Some(thread.id),
            agent_id: None,
            text: "Start".into(),
            attachment_ids: vec![],
            model: None,
            access_mode: None,
            acknowledgement_id: None,
            retry_of: None,
        },
        &f.state.encryption_keys,
    )
    .await
    .unwrap();
    let result = engine::TurnResult {
        text: "Finished".into(),
        session_id: None,
        response_id: None,
        error: None,
    };
    let reply_id = Uuid::new_v4().to_string();
    let error = engine::finish_turn(&db, &row, &row.credential_api_key_id, &reply_id, &result)
        .await
        .unwrap();
    assert!(error.is_none());
    let agents = db.collection::<bson::Document>("assistant_agents");
    agents
        .update_one(doc! {"_id":&agent.id}, doc! {"$set":{"name":false}})
        .await
        .unwrap();
    queue_scans.store(0, Ordering::SeqCst);
    crate::handlers::assistant_team::after_turn_boxed(
        f.state.clone(),
        row.clone(),
        result.text.clone(),
        None,
    )
    .await;
    assert_eq!(queue_scans.load(Ordering::SeqCst), 1);

    // A failure reading the saved report must also leave the independent wakes reachable.
    agents
        .update_one(doc! {"_id":&agent.id}, doc! {"$set":{"name":&agent.name}})
        .await
        .unwrap();
    db.collection::<bson::Document>(crate::models::assistant_message::COLLECTION_NAME)
        .update_one(doc! {"_id":reply_id}, doc! {"$set":{"text":false}})
        .await
        .unwrap();
    queue_scans.store(0, Ordering::SeqCst);
    crate::handlers::assistant_team::after_turn_boxed(f.state.clone(), row, result.text, None)
        .await;
    assert_eq!(queue_scans.load(Ordering::SeqCst), 1);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn org_agent_settlement_retries_ordinary_report_and_consumes_with_live_authority() {
    let f = Fixture::new("org_acl_report_replay").await;
    let db = &f.state.db;
    let (agent, thread) = f.create().await;
    let source = assigned_thread(&f, &f.admin, &thread).await;
    let turn = source.active_turn.as_ref().unwrap();
    let target = turn.report_to.as_deref().unwrap();
    let conversations = db.collection::<bson::Document>("assistant_conversations");
    let result = engine::TurnResult {
        text: "Completed".into(),
        session_id: None,
        response_id: None,
        error: None,
    };
    let reply = Uuid::new_v4().to_string();
    // A recipient read fails after the source has been admitted.
    conversations
        .update_one(doc! {"_id":target}, doc! {"$set":{"title":false}})
        .await
        .unwrap();
    assert!(
        engine::finish_turn(db, &source, &source.credential_api_key_id, &reply, &result)
            .await
            .is_err()
    );
    assert!(
        conversations
            .find_one(doc! {"_id":&source.id,"active_turn.turn_id":&turn.turn_id})
            .await
            .unwrap()
            .is_some()
    );
    conversations
        .update_one(doc! {"_id":target}, doc! {"$set":{"title":"NyxBot"}})
        .await
        .unwrap();
    engine::finish_turn(db, &source, &source.credential_api_key_id, &reply, &result)
        .await
        .unwrap();
    let target_row = db
        .collection::<AssistantConversation>("assistant_conversations")
        .find_one(doc! {"_id":target})
        .await
        .unwrap()
        .unwrap();
    let reports: Vec<_> = target_row
        .pending_events
        .iter()
        .filter(|e| e.id == turn.turn_id && e.kind == "subagent_settled")
        .collect();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].source_owner_id.as_deref(), Some(f.org.as_str()));
    db.collection::<bson::Document>("assistant_agents")
        .update_one(
            doc! {"_id":&agent.id},
            doc! {"$inc":{"org_use_revision":1_i64}},
        )
        .await
        .unwrap();
    let mut session = db.client().start_session().await.unwrap();
    session.start_transaction().await.unwrap();
    assert!(
        !org_agents::event_source_is_live(db, &mut session, &f.admin, reports[0])
            .await
            .unwrap()
    );
    session.abort_transaction().await.unwrap();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn eligibility_revision_rotates_member_key_and_discards_legacy_events() {
    let f = Fixture::new("eligibility_member_thread").await;
    let db = &f.state.db;
    let (agent, _) = f.create().await;
    let member = super::org_service::get_active_membership(db, &f.org, &f.member)
        .await
        .unwrap()
        .unwrap();
    db.collection::<bson::Document>("org_memberships")
        .update_one(
            doc! {"_id":&member.id},
            doc! {"$unset":{"eligibility_revision":""}},
        )
        .await
        .unwrap();
    let row = team::home_thread_for(db, &f.state.encryption_keys, &f.member, &agent)
        .await
        .unwrap();
    let old_key = f.key(&row).await;
    let event = team::event("notice", "Pending".into(), Some(&agent.id));
    db.collection::<bson::Document>("assistant_conversations").update_one(doc!{"_id":&row.id},
        doc!{"$unset":{"eligibility_revision":""},"$push":{"pending_events":bson::to_bson(&event).unwrap()}}).await.unwrap();
    for role in [OrgRole::Admin, OrgRole::Member, OrgRole::Member] {
        assert!(f.patch_member_role(&f.admin, role).await.is_success());
    }
    assert!(
        org_agents::resolve_credential_access(db, &old_key)
            .await
            .is_ok()
    );
    f.repromote_member().await;
    let restored = super::org_service::get_active_membership(db, &f.org, &f.member)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(restored.id, member.id);
    assert_eq!(restored.created_at, member.created_at);
    assert_eq!(restored.eligibility_revision, 1);
    assert!(
        org_agents::resolve_credential_access(db, &old_key)
            .await
            .is_err()
    );
    let next = engine::begin_turn(
        db,
        &f.member,
        &engine::TurnRequest {
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: vec![],
            conversation_id: Some(row.id.clone()),
            agent_id: None,
            text: "New request".into(),
            model: None,
            access_mode: None,
        },
        &f.state.encryption_keys,
    )
    .await
    .unwrap();
    assert_ne!(old_key.id, next.credential_api_key_id);
    assert_eq!(next.member_use.eligibility_revision, 1);
    assert!(
        next.active_turn
            .as_ref()
            .unwrap()
            .events
            .iter()
            .all(|e| e.id != event.id)
    );
    assert!(
        org_agents::resolve_credential_access(db, &f.key(&next).await)
            .await
            .is_ok()
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn eligibility_revision_counts_only_committed_demotions_from_two_admins() {
    let f = Fixture::new("eligibility_admin_race").await;
    let db = &f.state.db;
    db.collection::<crate::models::org_membership::OrgMembership>("org_memberships")
        .insert_one(test_membership(&f.org, &f.outsider, OrgRole::Admin, None))
        .await
        .unwrap();
    let (loss, gain) = tokio::join!(
        f.patch_member_role(&f.admin, OrgRole::Viewer),
        f.patch_member_role(&f.outsider, OrgRole::Admin)
    );
    for status in [loss, gain] {
        assert!(status.is_success() || status == axum::http::StatusCode::CONFLICT);
    }
    let current = super::org_service::get_active_membership(db, &f.org, &f.member)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.eligibility_revision, i64::from(loss.is_success()));
    if !loss.is_success() {
        assert!(
            f.patch_member_role(&f.admin, OrgRole::Viewer)
                .await
                .is_success()
        );
    }
    assert!(
        f.patch_member_role(&f.outsider, OrgRole::Member)
            .await
            .is_success()
    );
    f.repromote_member().await;
    let current = super::org_service::get_active_membership(db, &f.org, &f.member)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.eligibility_revision, 2);
    db.drop().await.unwrap();
}

#[path = "org_member_revision_tests.rs"]
mod delayed;
