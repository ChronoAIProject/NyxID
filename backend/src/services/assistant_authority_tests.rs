use super::{
    assistant_account_tools as tools, assistant_acknowledgement_service as acks,
    assistant_nyxagent as engine, key_service,
};
use crate::{
    models::{
        assistant_acknowledgement::{AssistantAcknowledgement, COLLECTION_NAME as ACKS},
        assistant_conversation::{AssistantConversation, TurnOrigin},
        user::UserType,
    },
    mw::auth::{ASSISTANT_ACCOUNT_SCOPE, AuthMethod, AuthUser},
    test_utils::{
        connect_transaction_test_database, test_app_state, test_auth_user, test_user,
        test_user_endpoint, test_user_service,
    },
};
use chrono::{Duration, Utc};
use mongodb::{
    Database,
    bson::{self, doc},
};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) struct Fixture {
    pub state: crate::AppState,
    pub owner: String,
    pub row: AssistantConversation,
    pub chat: acks::ChatAuthority,
    pub auth: AuthUser,
    /// The owner's NyxBot thread (the fixture's own row for NyxBot fixtures).
    pub nyxbot_thread: String,
}
impl Fixture {
    pub fn tools(&self) -> tools::AccountTools<'_> {
        tools::AccountTools {
            db: &self.state.db,
            keys: &self.state.encryption_keys,
            http: &self.state.http_client,
            config: &self.state.config,
            jwt_keys: &self.state.jwt_keys,
            token_exchange_cache: &self.state.token_exchange_cache,
            node_dispatch: &self.state.node_dispatch,
        }
    }
    pub(crate) async fn finish_turn(&self, row: &AssistantConversation) {
        engine::finish_turn(
            &self.state.db,
            row,
            &row.credential_api_key_id,
            &Uuid::new_v4().to_string(),
            &engine::TurnResult {
                text: "Done".into(),
                session_id: None,
                response_id: None,
                error: None,
            },
        )
        .await
        .unwrap();
    }

    pub(crate) async fn begin_turn(&self, origin: TurnOrigin, text: &str) -> AssistantConversation {
        let request: engine::TurnRequest = serde_json::from_value(json!({
            "conversation_id": &self.row.id, "text": text
        }))
        .unwrap();
        let mut start = engine::TurnStart::from(&request);
        start.origin = origin;
        engine::begin_turn(
            &self.state.db,
            &self.owner,
            start,
            &self.state.encryption_keys,
        )
        .await
        .unwrap()
    }

    pub async fn allow_account(&self) {
        let refusal = account_gate(&self.state.db, &self.chat)
            .await
            .unwrap()
            .unwrap();
        acks::decide(
            &self.state.db,
            &self.owner,
            &self.row.id,
            refusal["acknowledgement_id"].as_str().unwrap(),
            true,
        )
        .await
        .unwrap();
    }
}

/// Gate helpers returning only the model-visible refusal.
pub(crate) async fn service_gate(
    db: &Database,
    chat: &acks::ChatAuthority,
    id: &str,
    slug: &str,
    name: &str,
    platform: bool,
) -> crate::errors::AppResult<Option<Value>> {
    Ok(acks::service_gate(db, chat, id, slug, name, platform)
        .await?
        .map(|(value, _)| value))
}
pub(crate) async fn account_gate(
    db: &Database,
    chat: &acks::ChatAuthority,
) -> crate::errors::AppResult<Option<Value>> {
    Ok(acks::account_gate(db, chat).await?.map(|(value, _)| value))
}

async fn base(name: &str) -> (crate::AppState, String) {
    let db = connect_transaction_test_database(name).await;
    super::security_readiness_service::ready_test_replica(&db).await;
    engine::ensure_indexes(&db).await.unwrap();
    let owner = Uuid::new_v4().to_string();
    db.collection(crate::models::user::COLLECTION_NAME)
        .insert_one(test_user(&owner, UserType::Person))
        .await
        .unwrap();
    // These fixtures isolate assistant consent and execution authority from the
    // independent generic service approval. Explicit per-service required
    // policies still take precedence. The real no-settings proxy control
    // removes this preference before exercising the production default.
    let channel = super::notification_service::get_or_create_channel(&db, &owner)
        .await
        .unwrap();
    db.collection::<bson::Document>(crate::models::notification_channel::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &channel.id},
            doc! {"$set": {"approval_required": false}},
        )
        .await
        .unwrap();
    (test_app_state(db), owner)
}

async fn chat_fixture(
    state: crate::AppState,
    owner: String,
    row: AssistantConversation,
    nyxbot_thread: String,
) -> Fixture {
    let chat = acks::for_key(&state.db, &owner, Some(&row.credential_api_key_id))
        .await
        .unwrap()
        .unwrap();
    let mut auth = test_auth_user(&owner);
    auth.auth_method = AuthMethod::ApiKey;
    auth.scope = "proxy".into();
    auth.api_key_id = Some(row.credential_api_key_id.clone());
    auth.allow_all_services = false;
    auth.allow_all_nodes = true;
    Fixture {
        state,
        owner,
        row,
        chat,
        auth,
        nyxbot_thread,
    }
}

pub(crate) async fn new_orchestrator(
    state: &crate::AppState,
    owner: &str,
    text: &str,
) -> AssistantConversation {
    engine::begin_turn(
        &state.db,
        owner,
        &engine::TurnRequest {
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: Vec::new(),
            agent_id: None,
            conversation_id: None,
            text: text.into(),
            model: None,
            access_mode: None,
        },
        &state.encryption_keys,
    )
    .await
    .unwrap()
}

/// An orchestrator chat: Full access, never gated by consent cards.
pub(crate) async fn orchestrator_fixture(name: &str) -> Fixture {
    let (state, owner) = base(name).await;
    let row = new_orchestrator(&state, &owner, "Please manage my account").await;
    let thread = row.id.clone();
    chat_fixture(state, owner, row, thread).await
}

/// A specialist agent with no grants, in a live turn in its home thread that
/// NyxBot assigned from the fixture's NyxBot thread (`nyxbot_thread`): every
/// service and account tool is gated and requests go to that NyxBot thread.
/// The assignment is pinned onto the live turn's report snapshot exactly as
/// `begin_turn` writes it for an Orchestrator start (issue #1883), so the
/// gated flows observe involved semantics without a model round trip. Use
/// [`direct_fixture`] for the owner's direct chat with the specialist.
pub(crate) async fn fixture(name: &str) -> Fixture {
    specialist_fixture(name, true).await
}

/// A specialist agent with no grants, in a live *direct* owner turn in its
/// home thread: NyxBot did not assign this work and is not in the room, so
/// a missing grant is reported to the owner without any request card.
pub(crate) async fn direct_fixture(name: &str) -> Fixture {
    specialist_fixture(name, false).await
}

async fn specialist_fixture(name: &str, assigned: bool) -> Fixture {
    let (state, owner) = base(name).await;
    let orchestrator = new_orchestrator(&state, &owner, "Coordinate my work").await;
    let (_, home) = super::assistant_team_service::create_specialist(
        &state.db,
        &state.encryption_keys,
        &owner,
        super::assistant_team_service::CreateRequest {
            machines: None,
            logins: None,
            name: "worker".into(),
            description: "Help with the user's account".into(),
            display_name: None,
            persona: None,
            voice_instructions: None,
            targets: Default::default(),
            account_read: false,
            specialty: None,
            created_by: "nyxbot",
        },
    )
    .await
    .unwrap()
    .unwrap();
    let row = engine::begin_turn(
        &state.db,
        &owner,
        &engine::TurnRequest {
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: Vec::new(),
            agent_id: None,
            conversation_id: Some(home.id.clone()),
            text: "Please manage my account".into(),
            model: None,
            access_mode: None,
        },
        &state.encryption_keys,
    )
    .await
    .unwrap();
    let row = if assigned {
        pin_assignment(&state.db, &owner, &row.id, Some(&orchestrator.id)).await
    } else {
        row
    };
    let fixture = chat_fixture(state, owner, row, orchestrator.id).await;
    // Legacy specialist-flow fixtures explicitly opt into routed compatibility;
    // production defaults remain denied.
    fixture
        .state
        .db
        .collection::<mongodb::bson::Document>(crate::models::assistant_settings::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &fixture.owner},
            doc! {"$set": {"specialist_access_requests": "routed_to_nyxbot", "updated_at": bson::DateTime::now()}},
        )
        .upsert(true)
        .await
        .unwrap();
    fixture
}

/// Pin the report snapshot of a thread's live turn (issue #1883): `Some`
/// marks the turn as work assigned from that NyxBot thread, `None` makes it
/// direct work again. A thread without a live turn starts with its assignment
/// recorded as the initiating input. Returns the refreshed row; refresh the
/// chat with [`chat_for_row`].
pub(crate) async fn pin_assignment(
    db: &Database,
    owner: &str,
    conversation_id: &str,
    report_to: Option<&str>,
) -> AssistantConversation {
    let conversations =
        db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME);
    let live = conversations
        .find_one(doc! {"_id": conversation_id, "user_id": owner,
        "active_turn.turn_id": {"$type": "string"}})
        .await
        .unwrap()
        .is_some();
    if !live {
        let request: engine::TurnRequest = serde_json::from_value(json!({
            "conversation_id": conversation_id, "text": "Carry out the assignment"
        }))
        .unwrap();
        let mut start = engine::TurnStart::from(&request);
        start.origin = TurnOrigin::Orchestrator;
        start.report_to = report_to.map(str::to_owned);
        return engine::begin_turn(
            db,
            owner,
            start,
            &std::sync::Arc::new(crate::test_utils::test_encryption_keys()),
        )
        .await
        .unwrap();
    }
    conversations
        .update_one(
            doc! {"_id": conversation_id, "user_id": owner},
            doc! {"$set": {"active_turn.report_to": report_to, "active_turn.with_nyxbot": false}},
        )
        .await
        .unwrap();
    engine::get(db, owner, conversation_id).await.unwrap()
}

/// Mark a thread's live turn as running in `group_id`, a personal group the
/// owner's NyxBot is a member of (`with_nyxbot`).
pub(crate) async fn pin_group_with_nyxbot(
    db: &Database,
    owner: &str,
    conversation_id: &str,
    group_id: &str,
) -> AssistantConversation {
    let row = pin_assignment(db, owner, conversation_id, None).await;
    db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &row.id, "user_id": owner},
            doc! {"$set": {"group_id": group_id, "active_turn.with_nyxbot": true}},
        )
        .await
        .unwrap();
    engine::get(db, owner, conversation_id).await.unwrap()
}

/// The chat authority of a thread's credential, as a tool call sees it now.
pub(crate) async fn chat_for_row(
    state: &crate::AppState,
    owner: &str,
    row: &AssistantConversation,
) -> acks::ChatAuthority {
    acks::for_key(&state.db, owner, Some(&row.credential_api_key_id))
        .await
        .unwrap()
        .unwrap()
}

fn orchestrator_chat() -> acks::ChatAuthority {
    acks::ChatAuthority {
        guild: None,
        key_version: 0,
        turn_usage: None,
        voice_parent_conversation_id: None,
        channel_guest: None,
        platform_model_context: None,
        automation_work: None,
        execution_group_id: None,
        execution_unsupported: false,
        execution_voice_task: false,
        execution_task: None,
        execution_permission: None,
        business_system_success: false,
        collaboration_thread: false,
        channel_adapter_origin: None,
        invocation_controlled: false,
        invocation_id: None,
        platform_thread: false,
        platform_origin: None,
        org_agent_access: None,
        turn_id: None,
        turn_stopped: false,
        turn_live: true,
        machine_node_ids: Vec::new(),
        saved_login_ids: Vec::new(),
        confirmation_policy: None,
        conversation_id: "nyxa-00000000000000000000000000000000".into(),
        user_id: "owner".into(),
        api_key_id: "key".into(),
        role: crate::models::assistant_conversation::AgentRole::Orchestrator,
        agent_id: "agent".into(),
        agent_name: "NyxBot".into(),
        guest: false,
        report_to: None,
        with_nyxbot: false,
    }
}

pub(crate) async fn connected(db: &Database, owner: &str, slug: &str, url: &str) -> String {
    let endpoint = Uuid::new_v4().to_string();
    let service = Uuid::new_v4().to_string();
    db.collection(crate::models::user_endpoint::COLLECTION_NAME)
        .insert_one(test_user_endpoint(
            &endpoint, owner, "GitHub", url, None, None,
        ))
        .await
        .unwrap();
    db.collection(crate::models::user_service::COLLECTION_NAME)
        .insert_one(test_user_service(
            &service, owner, slug, &endpoint, None, None,
        ))
        .await
        .unwrap();
    service
}

#[test]
fn digest_is_canonical_and_excludes_only_the_top_level_acknowledgement_id() {
    let a: Value = serde_json::from_str(r#"{"z":[{"b":2,"a":1}],"a":true}"#).unwrap();
    let b = json!({"acknowledgement_id": "ignored", "a": true, "z": [{"a": 1, "b": 2}]});
    assert_eq!(acks::arguments_digest(&a), acks::arguments_digest(&b));
    assert_ne!(
        acks::arguments_digest(&a),
        acks::arguments_digest(&json!({"a": false}))
    );
    assert_ne!(
        acks::arguments_digest(&json!({"nested": {"acknowledgement_id": "a"}})),
        acks::arguments_digest(&json!({"nested": {"acknowledgement_id": "b"}}))
    );
}

#[tokio::test]
async fn acknowledgement_service_allow_is_atomic_scoped_and_versions_the_key() {
    let f = fixture("ack_service_allow").await;
    let db = &f.state.db;
    let service = connected(db, &f.owner, "github", "https://api.github.com").await;
    let (a, b) = tokio::join!(
        service_gate(db, &f.chat, &service, "github", "GitHub", false),
        service_gate(db, &f.chat, &service, "github", "GitHub", false),
    );
    let a = a.unwrap().unwrap();
    assert_eq!(a, b.unwrap().unwrap());
    assert_eq!(a["error"], "acknowledgement_required");
    assert_eq!(a["kind"], "service");
    assert_eq!(a["decider"], "orchestrator");
    assert!(
        a["instructions"]
            .as_str()
            .unwrap()
            .starts_with("This pending request is for your orchestrator to decide.")
    );
    let id = a["acknowledgement_id"].as_str().unwrap();
    for (user, conversation) in [
        ("other", f.row.id.as_str()),
        (&f.owner, "nyxa-00000000000000000000000000000000"),
    ] {
        assert!(matches!(
            acks::decide(db, user, conversation, id, true).await,
            Err(crate::errors::AppError::NotFound(_))
        ));
    }
    let before = key_service::get_api_key(db, &f.owner, &f.chat.api_key_id)
        .await
        .unwrap();
    let (allow, deny) = tokio::join!(
        acks::decide(db, &f.owner, &f.row.id, id, true),
        acks::decide(db, &f.owner, &f.row.id, id, true),
    );
    assert_eq!(usize::from(allow.is_ok()) + usize::from(deny.is_ok()), 1);
    let key = key_service::get_api_key(db, &f.owner, &f.chat.api_key_id)
        .await
        .unwrap();
    assert_eq!(key.allowed_service_ids, vec![service.clone()]);
    assert!(key.state_version > before.state_version);
    assert!(
        service_gate(db, &f.chat, &service, "github", "GitHub", false)
            .await
            .unwrap()
            .is_none()
    );
    let rows = acks::history(db, &f.owner, &f.row.id).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, "allowed");
    let doc = bson::to_document(&rows[0]).unwrap();
    assert!(matches!(
        doc.get("decided_at"),
        Some(bson::Bson::DateTime(_))
    ));
    assert!(!format!("{:?}", rows[0]).contains(&f.chat.api_key_id));
}

#[tokio::test]
async fn service_decisions_reject_platform_missing_disabled_and_other_owner_ids() {
    let f = fixture("ack_visible_user_service_only").await;
    let db = &f.state.db;
    let platform = crate::test_utils::test_auto_connected_catalog_service();
    db.collection::<crate::models::downstream_service::DownstreamService>(
        crate::models::downstream_service::COLLECTION_NAME,
    )
    .insert_one(&platform)
    .await
    .unwrap();
    let other = connected(db, "other", "other", "https://example.com").await;
    let disabled = connected(db, &f.owner, "disabled", "https://example.com").await;
    db.collection::<bson::Document>(crate::models::user_service::COLLECTION_NAME)
        .update_one(doc! {"_id": &disabled}, doc! {"$set": {"is_active": false}})
        .await
        .unwrap();
    let before = key_service::get_api_key(db, &f.owner, &f.chat.api_key_id)
        .await
        .unwrap();
    for id in [platform.id, Uuid::new_v4().to_string(), other, disabled] {
        // Simulate a legacy acknowledgement that bypassed the MCP source gate.
        let row = acks::request(
            db,
            &f.chat,
            acks::Request {
                kind: "service",
                service: Some((&id, "example", "Example")),
                tool: None,
                arguments: None,
                summary: "Allow Example?",
                platform: false,
            },
        )
        .await
        .unwrap();
        for allow in [true, false] {
            assert!(matches!(
                acks::decide(db, &f.owner, &f.row.id, &row.id, allow).await,
                Err(crate::errors::AppError::NotFound(_))
            ));
        }
    }
    let key = key_service::get_api_key(db, &f.owner, &f.chat.api_key_id)
        .await
        .unwrap();
    assert_eq!(key.allowed_service_ids, before.allowed_service_ids);
    assert_eq!(key.state_version, before.state_version);
    assert!(
        acks::history(db, &f.owner, &f.row.id)
            .await
            .unwrap()
            .iter()
            .all(|row| row.status == "pending")
    );
}

#[tokio::test]
async fn acknowledgements_deny_expire_and_reask_only_after_a_new_user_message() {
    let f = fixture("ack_deny_expire").await;
    let db = &f.state.db;
    let service = connected(db, &f.owner, "github", "https://api.github.com").await;
    let request = service_gate(db, &f.chat, &service, "github", "GitHub", false)
        .await
        .unwrap()
        .unwrap();
    let id = request["acknowledgement_id"].as_str().unwrap();
    acks::decide(db, &f.owner, &f.row.id, id, false)
        .await
        .unwrap();
    // Even past its former pending deadline, denial is sticky for this user turn.
    db.collection::<AssistantAcknowledgement>(ACKS)
        .update_one(
            doc! {"_id": id},
            doc! {"$set": {"expires_at": bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    let denial = service_gate(db, &f.chat, &service, "github", "GitHub", false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(denial["error"], "acknowledgement_denied");
    assert_eq!(denial["acknowledgement_id"], id);
    // A following event turn of the same assignment must retain the
    // initiating user turn's denial. Each turn's tool calls authenticate
    // afresh (issue #1883: a request is fenced to the exact live turn).
    f.finish_turn(&f.row).await;
    let notice = super::assistant_team_service::bound_event(
        "notice",
        "Continue the assignment".into(),
        None,
        Some(&f.nyxbot_thread),
    );
    engine::push_events(db, &f.owner, &f.row.id, vec![notice])
        .await
        .unwrap()
        .unwrap();
    let event = f.begin_turn(TurnOrigin::Event, "").await;
    let stale = service_gate(db, &f.chat, &service, "github", "GitHub", false).await;
    assert!(
        matches!(stale, Err(crate::errors::AppError::Conflict(_))),
        "a chat authenticated for the previous turn cannot ask"
    );
    let event_chat = chat_for_row(&f.state, &f.owner, &event).await;
    assert!(event_chat.involved());
    let event_denial = service_gate(db, &event_chat, &service, "github", "GitHub", false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event_denial["acknowledgement_id"], id);
    assert_eq!(event_denial["error"], "acknowledgement_denied");
    f.finish_turn(&event).await;
    let trigger = f
        .begin_turn(TurnOrigin::Trigger, "Run the scheduled task")
        .await;
    db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &trigger.id},
            doc! {"$set": {"active_turn.trigger_run_id": "trigger-run"}},
        )
        .await
        .unwrap();
    let trigger_chat = chat_for_row(&f.state, &f.owner, &trigger).await;
    let trigger_card = acks::request(
        db,
        &trigger_chat,
        acks::Request {
            kind: "action",
            service: None,
            tool: Some("nyxid__delete_node"),
            arguments: Some(&json!({"node_id": "sample"})),
            summary: "Delete node",
            platform: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        trigger_card.requested_turn_id.as_deref(),
        Some(trigger.active_turn.as_ref().unwrap().turn_id.as_str())
    );
    assert_eq!(trigger_card.trigger_run_id.as_deref(), Some("trigger-run"));
    f.finish_turn(&trigger).await;
    // With the turn settled there is no live assignment: a late call is not
    // NyxBot's work, so it is told what is missing and raises no new card.
    let cards_before = db
        .collection::<AssistantAcknowledgement>(ACKS)
        .count_documents(doc! {})
        .await
        .unwrap();
    let settled_chat = chat_for_row(
        &f.state,
        &f.owner,
        &engine::get(db, &f.owner, &f.row.id).await.unwrap(),
    )
    .await;
    assert!(!settled_chat.turn_live && !settled_chat.involved());
    assert_eq!(
        service_gate(db, &settled_chat, &service, "github", "GitHub", false)
            .await
            .unwrap()
            .unwrap()["error"],
        "missing_access"
    );
    assert_eq!(
        db.collection::<AssistantAcknowledgement>(ACKS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        cards_before
    );
    // A new user message within NyxBot-assigned work may ask again.
    engine::begin_turn(
        db,
        &f.owner,
        &engine::TurnRequest {
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: Vec::new(),
            agent_id: None,
            conversation_id: Some(f.row.id.clone()),
            text: "Ask for access again".into(),
            model: None,
            access_mode: None,
        },
        &f.state.encryption_keys,
    )
    .await
    .unwrap();
    let row = pin_assignment(db, &f.owner, &f.row.id, Some(&f.nyxbot_thread)).await;
    let next_chat = chat_for_row(&f.state, &f.owner, &row).await;
    let again = service_gate(db, &next_chat, &service, "github", "GitHub", false)
        .await
        .unwrap()
        .unwrap();
    let next = again["acknowledgement_id"].as_str().unwrap();
    assert_ne!(next, id);
    db.collection::<AssistantAcknowledgement>(ACKS)
        .update_one(
            doc! {"_id": next},
            doc! {"$set": {"expires_at": bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    assert!(matches!(
        acks::decide(db, &f.owner, &f.row.id, next, true).await,
        Err(crate::errors::AppError::Conflict(_))
    ));
    let history = acks::history(db, &f.owner, &f.row.id).await.unwrap();
    assert_eq!(
        history.iter().find(|a| a.id == next).unwrap().status,
        "expired"
    );
}

#[tokio::test]
async fn action_acknowledgements_bind_arguments_key_conversation_and_are_single_use() {
    let f = fixture("ack_actions").await;
    let db = &f.state.db;
    let args = json!({"api_key_id": Uuid::new_v4().to_string()});
    let tool = "nyxid__delete_agent_key";
    let row = acks::request(
        db,
        &f.chat,
        acks::Request {
            kind: "action",
            service: None,
            tool: Some(tool),
            arguments: Some(&args),
            summary: "Delete agent key 'ci-bot'",
            platform: false,
        },
    )
    .await
    .unwrap();
    assert!(
        !acks::consume_action(db, &f.chat, &row.id, tool, &args)
            .await
            .unwrap()
    );
    let allowed = acks::decide(db, &f.owner, &f.row.id, &row.id, true)
        .await
        .unwrap();
    assert!(allowed.continuation_receipt_id.is_none());
    assert!(
        engine::get(db, &f.owner, &f.row.id)
            .await
            .unwrap()
            .pending_events
            .is_empty()
    );
    assert_eq!(
        (allowed.expires_at - allowed.decided_at.unwrap()).num_seconds(),
        acks::ACTION_SECONDS
    );
    assert!(
        !acks::consume_action(db, &f.chat, &row.id, "nyxid__delete_node", &args)
            .await
            .unwrap()
    );
    assert!(
        !acks::consume_action(
            db,
            &f.chat,
            &row.id,
            tool,
            &json!({"api_key_id": "different"})
        )
        .await
        .unwrap()
    );
    let other = fixture("ack_other").await;
    assert!(
        acks::consume_action(db, &other.chat, &row.id, tool, &args)
            .await
            .is_err()
    );
    let second = engine::begin_turn(
        db,
        &f.owner,
        &engine::TurnRequest {
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: Vec::new(),
            agent_id: None,
            conversation_id: None,
            text: "other chat".into(),
            model: None,
            access_mode: None,
        },
        &f.state.encryption_keys,
    )
    .await
    .unwrap();
    let second = acks::for_key(db, &f.owner, Some(&second.credential_api_key_id))
        .await
        .unwrap()
        .unwrap();
    assert!(
        !acks::consume_action(db, &second, &row.id, tool, &args)
            .await
            .unwrap()
    );
    let (a, b) = tokio::join!(
        acks::consume_action(db, &f.chat, &row.id, tool, &args),
        acks::consume_action(db, &f.chat, &row.id, tool, &args)
    );
    assert_eq!(usize::from(a.unwrap()) + usize::from(b.unwrap()), 1);
    assert_eq!(
        acks::history(db, &f.owner, &f.row.id).await.unwrap()[0].status,
        "used"
    );
    let row = acks::request(
        db,
        &f.chat,
        acks::Request {
            kind: "action",
            service: None,
            tool: Some(tool),
            arguments: Some(&args),
            summary: "Delete agent key",
            platform: false,
        },
    )
    .await
    .unwrap();
    acks::decide(db, &f.owner, &f.row.id, &row.id, true)
        .await
        .unwrap();
    db.collection::<AssistantAcknowledgement>(ACKS).update_one(doc! {"_id": &row.id},
        doc! {"$set": {"expires_at": bson::DateTime::from_chrono(Utc::now() - Duration::seconds(1))}}).await.unwrap();
    assert!(
        !acks::consume_action(db, &f.chat, &row.id, tool, &args)
            .await
            .unwrap()
    );
    assert_eq!(
        acks::history(db, &f.owner, &f.row.id)
            .await
            .unwrap()
            .iter()
            .find(|a| a.id == row.id)
            .unwrap()
            .status,
        "expired"
    );
}

#[tokio::test]
async fn rotation_invalidates_acknowledgements_and_keeps_durable_subagent_grants() {
    let f = fixture("ack_rotate").await;
    let db = &f.state.db;
    f.allow_account().await;
    let row = acks::request(
        db,
        &f.chat,
        acks::Request {
            kind: "action",
            service: None,
            tool: Some("nyxid__delete_node"),
            arguments: Some(&json!({"node_id": "node"})),
            summary: "Delete node",
            platform: false,
        },
    )
    .await
    .unwrap();
    acks::decide(db, &f.owner, &f.row.id, &row.id, true)
        .await
        .unwrap();
    let rotated =
        key_service::rotate_api_key(db, &f.state.encryption_keys, &f.owner, &f.chat.api_key_id)
            .await
            .unwrap();
    assert!(
        acks::consume_action(
            db,
            &f.chat,
            &row.id,
            "nyxid__delete_node",
            &json!({"node_id": "node"})
        )
        .await
        .is_err()
    );
    // The account grant is the subagent's durable authority, so the successor
    // keeps it; pending and allowed cards of the old generation expire.
    let key = key_service::get_api_key(db, &f.owner, &rotated.id)
        .await
        .unwrap();
    assert!(
        key.scopes
            .split_whitespace()
            .any(|s| s == ASSISTANT_ACCOUNT_SCOPE)
    );
    assert!(!key.allow_all_services);
    assert!(
        acks::history(db, &f.owner, &f.row.id)
            .await
            .unwrap()
            .iter()
            .all(|row| row.status == "expired")
    );
    let chat = acks::for_key(db, &f.owner, Some(&rotated.id))
        .await
        .unwrap()
        .unwrap();
    assert!(account_gate(db, &chat).await.unwrap().is_none());
    // Rotation does not rewrite the last turn's credential id. Deletion must
    // follow the live credential row and revoke its successor nonetheless.
    db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &f.row.id},
            doc! {"$set": {"active_turn": bson::Bson::Null}},
        )
        .await
        .unwrap();
    engine::delete(db, &f.owner, &f.row.id).await.unwrap();
    assert!(
        key_service::get_api_key(db, &f.owner, &rotated.id)
            .await
            .is_err()
    );
    assert_eq!(
        db.collection::<bson::Document>(ACKS)
            .count_documents(doc! {"conversation_id": &f.row.id})
            .await
            .unwrap(),
        0
    );
}

fn minimal_args(name: &str, id: &str) -> Value {
    let schema = tools::schema(name);
    let mut args = serde_json::Map::new();
    for required in schema["required"].as_array().unwrap() {
        let field = required.as_str().unwrap();
        let property = &schema["properties"][field];
        let value = property["enum"]
            .as_array()
            .map(|values| values[0].clone())
            .unwrap_or_else(|| {
                if property["type"] == "integer" {
                    json!(1)
                } else if property["type"] == "boolean" {
                    json!(true)
                } else {
                    json!(id)
                }
            });
        args.insert(field.into(), value);
    }
    // Key requests need one of two service lists in addition to the name.
    if name == "create_key_request" {
        args.insert("services".into(), json!([{"id":id,"read_only":true}]));
    }
    Value::Object(args)
}

#[test]
fn native_inventory_is_closed_and_schemas_exclude_secret_inputs() {
    assert_eq!(tools::TOOL_NAMES.len(), 32);
    assert_eq!(
        tools::TOOL_NAMES
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        tools::TOOL_NAMES.len()
    );
    assert_eq!(
        super::assistant_cma_tools::NAMES,
        &[
            "list_cma_resources",
            "cma_save_attachment",
            "cma_guide",
            "list_cma_access_requests",
            "approve_cma_access_request",
            "deny_cma_access_request",
        ]
    );
    let service = tools::virtual_service(&orchestrator_chat());
    // NyxBot also gets the team and memory tools; specialists get read-only
    // account tools plus their own agent tools. The flag-gated drafting tool
    // is in both lists; notification digests are NyxBot-only. Actor-aware
    // discovery adds drafting, notification and CMA tools after checking
    // their rollout flags; all are absent from the static list.
    let team = super::assistant_team_tools::TOOL_NAMES.len();
    let memory = super::assistant_team_tools::AGENT_TOOL_NAMES.len();
    assert_eq!(
        service.endpoints.len(),
        tools::TOOL_NAMES.len() - super::assistant_cma_tools::NAMES.len() + team + memory - 3
    );
    assert!(service.endpoints.iter().all(|endpoint| !matches!(
        endpoint.name.as_str(),
        "draft_agent_skill" | "list_notifications"
    )));
    let mut subagent = orchestrator_chat();
    subagent.role = crate::models::assistant_conversation::AgentRole::Subagent;
    let limited = tools::virtual_service(&subagent);
    assert!(!limited.endpoints.is_empty());
    assert!(limited.endpoints.iter().all(|e| {
        tools::read_only(&e.name) || super::assistant_team_tools::is_agent_tool(&e.name)
    }));
    assert_eq!(
        limited
            .endpoints
            .iter()
            .filter(|e| super::assistant_team_tools::is_agent_tool(&e.name))
            .count(),
        memory - 1
    );
    assert_eq!(service.service_slug, "nyxid");
    assert_eq!(service.service_name, "NyxID account");
    assert!(matches!(
        service.source,
        super::mcp_service::McpToolSource::Internal
    ));
    assert!(service.executable);
    for name in tools::TOOL_NAMES {
        let args = minimal_args(name, &Uuid::new_v4().to_string());
        tools::validate_arguments(name, &args).unwrap();
        for forbidden in [
            "token",
            "bot_token",
            "secret",
            "app_secret",
            "credential",
            "full_key",
            "scopes",
            "owner_id",
        ] {
            let mut invalid = args.clone();
            invalid[forbidden] = json!("must never be accepted");
            assert!(
                tools::validate_arguments(name, &invalid).is_err(),
                "{name} {forbidden}"
            );
        }
        if super::assistant_cma_tools::owns(name) {
            assert!(service.endpoints.iter().all(|e| e.name != *name));
            assert!(limited.endpoints.iter().all(|e| e.name != *name));
            assert!(!super::assistant_cma_tools::description(name).is_empty());
            assert_eq!(
                tools::schema(name),
                super::assistant_cma_tools::schema(name)
            );
            continue;
        }
        let endpoint = service.endpoints.iter().find(|e| e.name == *name).unwrap();
        assert!(
            endpoint
                .description
                .as_ref()
                .unwrap()
                .contains(if tools::destructive(name) {
                    "Destructive:"
                } else {
                    "Non-destructive."
                })
        );
    }
    for excluded in ["decide_approval", "manage_org", "billing"] {
        assert!(tools::validate_arguments(excluded, &json!({})).is_err());
    }
    assert!(
        tools::validate_arguments(
            "update_agent_key",
            &json!({"api_key_id": "id", "rate_limit_burst": -1})
        )
        .is_err()
    );
}

#[tokio::test]
async fn every_native_tool_requires_a_real_conversation_key_and_audits_refusals() {
    let f = fixture("native_key_gate").await;
    let mut auth = f.auth.clone();
    auth.api_key_id = Some(Uuid::new_v4().to_string());
    // Platform metadata alone is not a conversation credential.
    let key = key_service::get_api_key(&f.state.db, &f.owner, &f.chat.api_key_id)
        .await
        .unwrap();
    let mut impostor = key.clone();
    impostor.id = auth.api_key_id.clone().unwrap();
    f.state
        .db
        .collection(crate::models::api_key::COLLECTION_NAME)
        .insert_one(impostor)
        .await
        .unwrap();
    for name in tools::TOOL_NAMES {
        let result = f
            .tools()
            .execute(
                &auth,
                &format!("nyxid__{name}"),
                &minimal_args(name, &key.id),
            )
            .await;
        assert!(result.is_error, "{name}");
        assert_eq!(result.value["error"], "forbidden", "{name}");
    }
    let count = f
        .state
        .db
        .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
        .count_documents(doc! {"event_type": "assistant_account_tool_call"})
        .await
        .unwrap();
    assert_eq!(count, tools::TOOL_NAMES.len() as u64);
    assert_eq!(
        f.state
            .db
            .collection::<bson::Document>(ACKS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn subagents_reach_only_read_tools_after_an_account_grant_and_preserve_owner_scope() {
    let f = fixture("native_account_gate").await;
    let missing = Uuid::new_v4().to_string();
    for name in tools::TOOL_NAMES {
        let result = f
            .tools()
            .execute(
                &f.auth,
                &format!("nyxid__{name}"),
                &minimal_args(name, &missing),
            )
            .await;
        assert!(result.is_error, "{name}");
        if super::assistant_cma_tools::owns(name) {
            assert_eq!(result.value["error"], "forbidden", "{name}");
            assert!(result.permission_request.is_none(), "{name}");
            assert!(result.value.get("acknowledgement_id").is_none(), "{name}");
        } else if tools::read_only(name) {
            assert_eq!(result.value["error"], "acknowledgement_required", "{name}");
            assert_eq!(result.value["kind"], "account");
            assert_eq!(result.value["decider"], "orchestrator");
        } else {
            assert_eq!(result.value["error"], "orchestrator_only", "{name}");
        }
    }
    let requests = acks::history(&f.state.db, &f.owner, &f.row.id)
        .await
        .unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].decider, "orchestrator");
    assert!(!f.chat.is_orchestrator());
    assert!(
        requests[0]
            .request_excerpt
            .as_deref()
            .is_some_and(|text| text.contains("Please manage my account"))
    );
    acks::decide(&f.state.db, &f.owner, &f.row.id, &requests[0].id, true)
        .await
        .unwrap();
    let agent = super::assistant_team_service::agent(&f.state.db, &f.owner, &f.chat.agent_id)
        .await
        .unwrap();
    assert!(agent.grants.account_read);
    for name in tools::TOOL_NAMES {
        let result = f
            .tools()
            .execute(
                &f.auth,
                &format!("nyxid__{name}"),
                &minimal_args(name, &missing),
            )
            .await;
        if super::assistant_cma_tools::owns(name) {
            assert!(result.is_error, "{name}");
            assert_eq!(result.value["error"], "forbidden", "{name}");
            assert!(result.permission_request.is_none(), "{name}");
            assert!(result.value.get("acknowledgement_id").is_none(), "{name}");
        } else if !tools::read_only(name) {
            assert_eq!(result.value["error"], "orchestrator_only", "{name}");
        } else if name.starts_with("list_") && *name != "list_agent_key_bindings" {
            assert!(
                !result.is_error,
                "{name}: unexpected error result: {}",
                result.value
            );
        } else {
            assert!(result.is_error, "{name}");
            assert!(
                result.value["error"]
                    .as_str()
                    .unwrap()
                    .ends_with("not_found"),
                "{name}: unexpected error code"
            );
        }
    }
    let logs: Vec<bson::Document> = {
        use futures::TryStreamExt;
        f.state
            .db
            .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
            .find(doc! {"event_type": "assistant_account_tool_call"})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap()
    };
    assert_eq!(logs.len(), tools::TOOL_NAMES.len() * 2);
    for log in logs {
        assert_eq!(log.get_str("api_key_id").unwrap(), f.chat.api_key_id);
        let event = log.get_document("event_data").unwrap();
        assert_eq!(event.get_str("conversation_id").unwrap(), f.row.id);
        assert_eq!(event.get_str("role").unwrap(), "subagent");
        assert!(event.contains_key("tool_name") && event.contains_key("outcome"));
        assert!(!event.contains_key("arguments") && !event.contains_key("result"));
        if super::assistant_cma_tools::owns(
            event
                .get_str("tool_name")
                .unwrap()
                .strip_prefix("nyxid__")
                .unwrap(),
        ) {
            assert_eq!(event.get_str("outcome").unwrap(), "refused");
            assert_eq!(event.get("acknowledgement_id"), Some(&bson::Bson::Null));
        }
    }
    let inventory = f
        .tools()
        .execute(&f.auth, "nyxid__list_my_services", &json!({"for_key":true}))
        .await;
    assert_eq!(inventory.value["error"], "forbidden");
}

pub(crate) async fn ordinary_key(f: &Fixture) -> String {
    key_service::create_api_key(
        &f.state.db,
        &f.owner,
        "ci-bot",
        "proxy",
        None,
        None,
        None,
        None,
        Some(true),
        Some(false),
        Some(true),
        None,
        None,
        Some("codex"),
        Some("https://agent.example.com/callback"),
    )
    .await
    .unwrap()
    .id
}

async fn call(f: &Fixture, name: &str, mut args: Value) -> Value {
    let name = format!("nyxid__{name}");
    let mut result = f.tools().execute(&f.auth, &name, &args).await;
    if result.value["error"] == "acknowledgement_required" && result.value["kind"] == "action" {
        let id = result.value["acknowledgement_id"].as_str().unwrap();
        acks::decide(&f.state.db, &f.owner, &f.row.id, id, true)
            .await
            .unwrap();
        args["acknowledgement_id"] = json!(id);
        result = f.tools().execute(&f.auth, &name, &args).await;
    }
    assert!(
        !result.is_error,
        "{name}: unexpected error result: {}",
        result.value
    );
    let serialized = result.value.to_string();
    for secret_field in [
        "key_hash",
        "full_key",
        "key_ciphertext",
        "bot_token_encrypted",
        "auth_token_hash",
    ] {
        assert!(!serialized.contains(secret_field), "{name}");
    }
    result.value
}

#[tokio::test]
async fn assistant_meta_delete_reports_local_stop_and_remote_cleanup() {
    let f = orchestrator_fixture("assistant_meta_delete_cleanup").await;
    let (_, _, _, mut bot) = super::channel_adapters::meta::tests::fixture("messenger").await;
    bot.user_id = f.owner.clone();
    bot.meta_binding.as_mut().unwrap().grant_actor_id = f.owner.clone();
    // Unusable local credentials deterministically leave the unsubscribe pending.
    bot.bot_token_encrypted.clear();
    let bots = f
        .state
        .db
        .collection::<crate::models::channel_bot::ChannelBot>(
            crate::models::channel_bot::COLLECTION_NAME,
        );
    bots.insert_one(&bot).await.unwrap();
    let args = json!({"bot_id": &bot.id});
    let summary = f
        .tools()
        .action_summary(&f.owner, "delete_channel_bot", &args)
        .await
        .unwrap();
    assert!(summary.contains("guest conversations, message records and delivery history"));
    let failed = call(&f, "delete_channel_bot", args.clone()).await;
    assert_eq!(
        failed,
        json!({"local_delivery_stopped": true, "webhook_cleanup": "failed",
            "next_step": "NyxID has stopped delivery and will retry removing the inbox subscription."})
    );
    let stopped = bots.find_one(doc! {"_id": &bot.id}).await.unwrap().unwrap();
    assert!(!stopped.is_active);
    assert_eq!(
        stopped.meta_binding.unwrap().subscription,
        "removal_pending"
    );
    // Provider revocation confirms that retry no longer needs a remote token.
    bots.update_one(
        doc! {"_id": &bot.id},
        doc! {"$set": {"meta_binding.provider_revoked": true}},
    )
    .await
    .unwrap();
    assert_eq!(
        call(&f, "delete_channel_bot", args).await,
        json!({"local_delivery_stopped": true, "webhook_cleanup": "removed"})
    );
}

#[tokio::test]
async fn orchestrator_confirms_destructive_actions_by_default_and_audits_every_tool() {
    native_inventory(false).await;
}

#[tokio::test]
async fn orchestrator_runs_destructive_actions_without_cards_when_confirmation_is_off() {
    native_inventory(true).await;
}

async fn native_inventory(full: bool) {
    let f = orchestrator_fixture("native_success_inventory").await;
    assert!(
        !super::assistant_settings_service::get(&f.state.db, &f.owner)
            .await
            .unwrap()
            .skip_destructive_confirmation
    );
    if full {
        super::assistant_settings_service::update(
            &f.state.db,
            &f.owner,
            super::assistant_settings_service::Update {
                skip_destructive_confirmation: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    let db = &f.state.db;
    let key = ordinary_key(&f).await;
    let service = connected(db, &f.owner, "example", "https://service.example.com").await;
    let credential = Uuid::new_v4().to_string();
    let now = bson::DateTime::now();
    db.collection::<bson::Document>(crate::models::user_api_key::COLLECTION_NAME).insert_one(doc! {
        "_id": &credential, "user_id": &f.owner, "label": "Stored credential", "credential_type": "api_key",
        "status": "active", "created_at": now, "updated_at": now,
    }).await.unwrap();
    call(&f, "list_agent_keys", json!({})).await;
    assert_eq!(
        call(&f, "get_agent_key", json!({"api_key_id": key})).await["name"],
        "ci-bot"
    );
    call(
        &f,
        "create_key_request",
        json!({"name":"reporting","services":[{"id":service,"all_operations":true}]}),
    )
    .await;
    call(
        &f,
        "request_key_rotation",
        json!({"api_key_id":key,"state_version":1}),
    )
    .await;
    call(&f, "get_agent_key_operations", json!({"api_key_id":key})).await;
    let updated = call(&f, "update_agent_key", json!({"api_key_id": key, "name": "release-bot",
        "description": "CI deploys", "platform": "generic", "callback_url": "https://agent.example.com/new",
        "rate_limit_per_second": 10, "rate_limit_burst": 20, "allow_all_services": false,
        "allow_auto_connected_services": true, "allow_all_nodes": false,
        "allowed_service_slugs": ["example"], "allowed_node_ids": []})).await;
    assert_eq!(updated["allowed_service_ids"], json!([service]));
    assert_eq!(updated["allow_auto_connected_services"], true);
    let binding = call(
        &f,
        "bind_agent_key_credential",
        json!({"api_key_id": key,
        "user_service_id": service, "user_api_key_id": credential}),
    )
    .await;
    assert_eq!(
        call(&f, "list_agent_key_bindings", json!({"api_key_id": key})).await["total"],
        1
    );
    call(
        &f,
        "unbind_agent_key_credential",
        json!({"api_key_id": key, "binding_id": binding["id"]}),
    )
    .await;
    let bot = Uuid::new_v4().to_string();
    db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME).insert_one(doc! {
        "_id": &bot, "user_id": &f.owner, "platform": "telegram", "label": "Build bot",
        "bot_token_encrypted": bson::Binary {subtype: bson::spec::BinarySubtype::Generic, bytes: vec![1,2,3]},
        "platform_bot_id": "123", "platform_bot_username": "build_bot", "webhook_registered": false,
        "webhook_secret_hash": "not-returned", "status": "active", "is_active": true,
        "created_at": now, "updated_at": now,
    }).await.unwrap();
    let adapters = call(&f, "list_channel_adapters", json!({})).await;
    assert!(
        adapters["setup_url"]
            .as_str()
            .unwrap()
            .ends_with("/assistant?panel=nyxbot&panelTab=channels%2Fadapters")
    );
    let profiles = adapters["adapters"].as_array().unwrap();
    for expected in [
        "telnyx.conversation_relay",
        "telnyx.messaging",
        "twilio.conversation_relay",
        "twilio.messaging",
        "elevenlabs.custom_llm",
    ] {
        assert!(
            profiles
                .iter()
                .any(|profile| profile["adapter_id"] == expected)
        );
    }
    call(&f, "list_channel_bots", json!({})).await;
    assert_eq!(
        call(&f, "get_channel_bot", json!({"bot_id": bot})).await["label"],
        "Build bot"
    );
    call(
        &f,
        "update_channel_bot",
        json!({"bot_id": bot, "label": "Deploy bot"}),
    )
    .await;
    let route = call(&f, "set_channel_route", json!({"bot_id": bot, "agent_api_key_id": key,
        "platform_conversation_id": "chat123", "allow_agent_initiated": true, "default_agent": true})).await;
    assert_eq!(
        call(&f, "list_channel_routes", json!({"bot_id": bot})).await["total"],
        1
    );
    call(
        &f,
        "set_channel_route",
        json!({"route_id": route["id"], "agent_api_key_id": key,
        "allow_agent_initiated": false, "default_agent": false}),
    )
    .await;
    call(&f, "delete_channel_route", json!({"route_id": route["id"]})).await;
    assert_eq!(
        call(&f, "delete_channel_bot", json!({"bot_id": bot})).await,
        json!({"deleted": true})
    );
    call(
        &f,
        "set_service_enabled",
        json!({"service_id": service, "enabled": false}),
    )
    .await;
    let services = call(&f, "list_my_services", json!({})).await;
    assert_eq!(services["items"][0]["is_active"], false);
    call(
        &f,
        "set_service_enabled",
        json!({"service_id": service, "enabled": true}),
    )
    .await;
    call(
        &f,
        "set_approval_mode",
        json!({"service_id": service, "approval_mode": "per_request", "approval_required": true}),
    )
    .await;
    assert_eq!(
        call(&f, "list_approval_configs", json!({})).await["items"][0]["approval_required"],
        true
    );
    call(&f, "list_pending_approvals", json!({})).await;
    call(&f, "delete_service", json!({"service_id": service})).await;
    let node = Uuid::new_v4().to_string();
    db.collection::<bson::Document>(crate::models::node::COLLECTION_NAME).insert_one(doc! {
        "_id": &node, "user_id": &f.owner, "name": "Workstation", "status": "offline",
        "auth_token_hash": "not-returned", "is_active": true, "created_at": now, "updated_at": now,
    }).await.unwrap();
    assert_eq!(
        call(&f, "list_nodes", json!({})).await["items"][0]["name"],
        "Workstation"
    );
    call(&f, "delete_node", json!({"node_id": node})).await;
    call(&f, "delete_agent_key", json!({"api_key_id": key})).await;
    assert!(key_service::get_api_key(db, &f.owner, &key).await.is_err());
    // Ordinary account access, including Full access, does not grant CMA.
    let discovered = tools::virtual_service_for(db, &f.chat).await;
    for name in super::assistant_cma_tools::NAMES {
        assert!(discovered.endpoints.iter().all(|e| e.name != *name));
        let result = f
            .tools()
            .execute(
                &f.auth,
                &format!("nyxid__{name}"),
                &minimal_args(name, &f.chat.agent_id),
            )
            .await;
        assert!(result.is_error, "{name}");
        assert_eq!(result.value["error"], "forbidden", "{name}");
        assert!(result.permission_request.is_none(), "{name}");
        assert!(result.value.get("acknowledgement_id").is_none(), "{name}");
    }
    for name in tools::TOOL_NAMES {
        let count = db
            .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
            .count_documents(doc! {
                "event_type": "assistant_account_tool_call",
                "event_data.tool_name": format!("nyxid__{name}"),
                "event_data.outcome": "success",
            })
            .await
            .unwrap();
        if super::assistant_cma_tools::owns(name) {
            assert_eq!(count, 0, "{name}");
            let refused = db
                .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
                .count_documents(doc! {
                    "event_type": "assistant_account_tool_call",
                    "event_data.tool_name": format!("nyxid__{name}"),
                    "event_data.outcome": "refused",
                    "event_data.acknowledgement_id": {"$type": "null"},
                })
                .await
                .unwrap();
            assert_eq!(refused, 1, "{name}");
            let acknowledgements = db
                .collection::<bson::Document>(ACKS)
                .count_documents(doc! {"tool_name": format!("nyxid__{name}")})
                .await
                .unwrap();
            assert_eq!(acknowledgements, 0, "{name}");
            continue;
        }
        assert!(count >= 1, "{name}");
        if tools::destructive(name) && !full {
            let count = db
                .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
                .count_documents(doc! {
                    "event_type": "assistant_account_tool_call",
                    "event_data.tool_name": format!("nyxid__{name}"),
                    "event_data.outcome": "success",
                    "event_data.acknowledgement_id": {"$type": "string"},
                })
                .await
                .unwrap();
            assert_eq!(count, 1, "{name}");
        }
    }
    // Orchestrators never see scope-consent cards. Full access records
    // automatic allowances instead of creating pending action confirmations.
    assert_eq!(
        db.collection::<bson::Document>(ACKS)
            .count_documents(doc! {"kind": {"$ne": "action"}})
            .await
            .unwrap(),
        0
    );
    if full {
        let rows = db.collection::<bson::Document>(ACKS);
        assert_eq!(
            rows.count_documents(doc! {"status": "pending"})
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            rows.count_documents(doc! {"decided_by": {"$ne": "access_mode"}})
                .await
                .unwrap(),
            0
        );
        for tool in ["nyxid__delete_node", "nyxid__delete_agent_key"] {
            assert_eq!(
                rows.count_documents(doc! {
                    "tool_name": tool, "status": "allowed",
                    "confirmation.risk": "destructive",
                    "confirmation.reason": "access_mode",
                })
                .await
                .unwrap(),
                1,
                "{tool} leaves one successful automatic allowance",
            );
        }
    }
    assert_eq!(
        db.collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
            .count_documents(doc! {"event_type": "assistant_account_tool_call",
            "event_data.role": {"$ne": "orchestrator"}})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn assistant_keys_cannot_self_widen_bind_or_become_route_agents() {
    let f = orchestrator_fixture("native_self_widen").await;
    assert_assistant_key_boundaries(&f).await;
    assert_eq!(
        f.state
            .db
            .collection::<bson::Document>(ACKS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn native_key_tools_hide_another_owners_existing_key_even_with_full_access() {
    use crate::models::api_key::COLLECTION_NAME as KEYS;
    let f = orchestrator_fixture("native_other_owner").await;
    let mut other = key_service::get_api_key(&f.state.db, &f.owner, &f.chat.api_key_id)
        .await
        .unwrap();
    other.id = Uuid::new_v4().to_string();
    other.user_id = Uuid::new_v4().to_string();
    other.key_hash = Uuid::new_v4().to_string();
    other.name = "another owner's private key".into();
    f.state
        .db
        .collection::<crate::models::api_key::ApiKey>(KEYS)
        .insert_one(&other)
        .await
        .unwrap();
    for name in [
        "get_agent_key",
        "get_agent_key_operations",
        "request_key_rotation",
        "update_agent_key",
        "delete_agent_key",
        "list_agent_key_bindings",
        "bind_agent_key_credential",
        "unbind_agent_key_credential",
    ] {
        let result = f
            .tools()
            .execute(
                &f.auth,
                &format!("nyxid__{name}"),
                &minimal_args(name, &other.id),
            )
            .await;
        assert!(result.is_error, "{name}");
        assert_eq!(result.value["error"], "not_found", "{name}");
        assert!(!result.value.to_string().contains(&other.name));
    }
    assert!(
        key_service::get_api_key(&f.state.db, &other.user_id, &other.id)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn legacy_ask_conversation_upgrades_to_full_on_its_next_turn_and_credentials_migrate() {
    use crate::models::{
        assistant_agent_credential::COLLECTION_NAME as CREDENTIALS,
        assistant_conversation::{AccessMode, AgentRole, COLLECTION_NAME as CONVERSATIONS},
    };
    let f = orchestrator_fixture("native_legacy_migration").await;
    // The stale consent card is raised while its turn is still live (a card
    // needs the exact live turn); the row then goes idle and legacy.
    let stale = acks::request(
        &f.state.db,
        &f.chat,
        acks::Request {
            kind: "service",
            service: Some(("service", "example", "Example")),
            tool: None,
            arguments: None,
            summary: "Allow Example?",
            platform: false,
        },
    )
    .await
    .unwrap();
    idle(&f).await;
    // A pre-NyxBot Ask-mode row: no role/team fields, restricted key, a stale
    // consent card.
    let mut legacy = bson::to_document(&f.row).unwrap();
    for field in [
        "access_mode",
        "role",
        "agent_id",
        "report_to",
        "pending_events",
        "event_streak",
        "channel",
    ] {
        legacy.remove(field);
    }
    legacy.insert("active_turn", bson::Bson::Null);
    let row: AssistantConversation = bson::from_document(legacy.clone()).unwrap();
    assert_eq!(row.access_mode, AccessMode::Ask);
    assert_eq!(row.role, AgentRole::Orchestrator);
    f.state
        .db
        .collection::<bson::Document>(CONVERSATIONS)
        .replace_one(doc! {"_id": &f.row.id}, legacy)
        .await
        .unwrap();
    super::api_key_mutation_service::update_one(
        &f.state.db,
        doc! {"_id": &f.chat.api_key_id},
        doc! {"$set": {"allow_all_services": false, "scopes": "proxy"}},
        None,
    )
    .await
    .unwrap();
    engine::begin_turn(
        &f.state.db,
        &f.owner,
        &engine::TurnRequest {
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: Vec::new(),
            agent_id: None,
            conversation_id: Some(f.row.id.clone()),
            text: "Continue".into(),
            model: None,
            // Older clients may still send a mode; it is ignored.
            access_mode: Some(AccessMode::Ask),
        },
        &f.state.encryption_keys,
    )
    .await
    .unwrap();
    let upgraded = engine::get(&f.state.db, &f.owner, &f.row.id).await.unwrap();
    assert_eq!(upgraded.access_mode, AccessMode::Full);
    let key = key_service::get_api_key(&f.state.db, &f.owner, &f.chat.api_key_id)
        .await
        .unwrap();
    assert!(key.allow_all_services && key.allow_all_nodes && key.allow_auto_connected_services);
    assert!(key.scopes.contains(ASSISTANT_ACCOUNT_SCOPE));
    assert_eq!(
        acks::history(&f.state.db, &f.owner, &f.row.id)
            .await
            .unwrap()
            .iter()
            .find(|row| row.id == stale.id)
            .unwrap()
            .status,
        "expired"
    );
    // Legacy owner-unique credentials still migrate at startup.
    idle(&f).await;
    let credentials = f.state.db.collection::<bson::Document>(CREDENTIALS);
    credentials
        .update_one(
            doc! {"conversation_id": &f.row.id},
            doc! {"$unset": {"conversation_id": ""}},
        )
        .await
        .unwrap();
    engine::ensure_indexes(&f.state.db).await.unwrap();
    engine::ensure_indexes(&f.state.db).await.unwrap();
    assert!(
        key_service::get_api_key(&f.state.db, &f.owner, &f.chat.api_key_id)
            .await
            .is_err()
    );
    assert_eq!(credentials.count_documents(doc! {}).await.unwrap(), 0);
    for _ in 0..2 {
        new_orchestrator(&f.state, &f.owner, "New chat").await;
    }
    assert_eq!(
        credentials
            .count_documents(doc! {"user_id": &f.owner})
            .await
            .unwrap(),
        2
    );
}

async fn assert_assistant_key_boundaries(f: &Fixture) {
    let before = key_service::get_api_key(&f.state.db, &f.owner, &f.chat.api_key_id)
        .await
        .unwrap();
    let other = engine::begin_turn(
        &f.state.db,
        &f.owner,
        &engine::TurnRequest {
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: Vec::new(),
            agent_id: None,
            conversation_id: None,
            text: "Another conversation".into(),
            model: None,
            access_mode: None,
        },
        &f.state.encryption_keys,
    )
    .await
    .unwrap();
    for id in [&f.chat.api_key_id, &other.credential_api_key_id] {
        let result = f
            .tools()
            .execute(
                &f.auth,
                "nyxid__delete_agent_key",
                &json!({"api_key_id": id}),
            )
            .await;
        assert!(result.is_error);
        assert_eq!(result.value["error"], "validation_error");
        assert!(
            key_service::get_api_key(&f.state.db, &f.owner, id)
                .await
                .is_ok()
        );
    }
    assert_eq!(
        f.state
            .db
            .collection::<AssistantAcknowledgement>(ACKS)
            .count_documents(doc! {"tool_name": "nyxid__delete_agent_key"})
            .await
            .unwrap(),
        0
    );
    for args in [
        json!({"api_key_id": f.chat.api_key_id, "allow_all_services": true}),
        json!({"api_key_id": f.chat.api_key_id, "name": "hide assistant identity", "platform": "codex"}),
    ] {
        let result = f
            .tools()
            .execute(&f.auth, "nyxid__update_agent_key", &args)
            .await;
        assert!(result.is_error);
        assert_eq!(result.value["error"], "validation_error");
    }
    let result = f.tools().execute(&f.auth, "nyxid__bind_agent_key_credential", &json!({
        "api_key_id": f.chat.api_key_id, "user_service_id": "service", "user_api_key_id": "credential",
    })).await;
    assert!(result.is_error);
    let key = key_service::get_api_key(&f.state.db, &f.owner, &f.chat.api_key_id)
        .await
        .unwrap();
    assert_eq!(key.allow_all_services, before.allow_all_services);
    assert_eq!(key.state_version, before.state_version);
    assert_eq!(key.platform, before.platform);
    assert!(key.allowed_service_ids.is_empty());
    let result = super::channel_routing_service::create_conversation(
        &f.state.db,
        &f.owner,
        Some("bot"),
        "telegram",
        "chat",
        "private",
        None,
        &key.id,
        false,
        false,
    )
    .await;
    assert!(
        matches!(result, Err(crate::errors::AppError::ValidationError(message)) if message.contains("Assistant chat keys"))
    );
    let normal = ordinary_key(f).await;
    f.state
        .db
        .collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
        .insert_one(
            doc! { "_id": "bot", "user_id": &f.owner, "platform": "telegram", "is_active": true },
        )
        .await
        .unwrap();
    let route = super::channel_routing_service::create_conversation(
        &f.state.db,
        &f.owner,
        Some("bot"),
        "telegram",
        "chat",
        "private",
        None,
        &normal,
        false,
        false,
    )
    .await
    .unwrap();
    let result = super::channel_routing_service::update_conversation(
        &f.state.db,
        &route.id,
        &f.owner,
        Some(&key.id),
        None,
        None,
        None,
    )
    .await;
    assert!(
        matches!(result, Err(crate::errors::AppError::ValidationError(message)) if message.contains("Assistant chat keys"))
    );
    let result = f
        .tools()
        .execute(
            &f.auth,
            "nyxid__set_channel_route",
            &json!({
                "route_id": route.id, "agent_api_key_id": key.id,
            }),
        )
        .await;
    assert!(result.is_error);
}

async fn idle(f: &Fixture) {
    f.state
        .db
        .collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &f.row.id},
            doc! {"$set": {"active_turn": bson::Bson::Null}},
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn orchestrator_keys_are_full_and_rotation_and_replacement_preserve_role_authority() {
    use super::assistant_agent_credential_service as credentials;
    let f = orchestrator_fixture("role_authority").await;
    let row = &f.row;
    let mut key = key_service::get_api_key(&f.state.db, &f.owner, &row.credential_api_key_id)
        .await
        .unwrap();
    assert!(key.allow_all_services && key.allow_all_nodes);
    assert!(key.scopes.contains(ASSISTANT_ACCOUNT_SCOPE));
    let rotated =
        key_service::rotate_api_key(&f.state.db, &f.state.encryption_keys, &f.owner, &key.id)
            .await
            .unwrap();
    key = key_service::get_api_key(&f.state.db, &f.owner, &rotated.id)
        .await
        .unwrap();
    assert!(key.allow_all_services && key.allow_all_nodes);
    assert!(key.scopes.contains(ASSISTANT_ACCOUNT_SCOPE));
    key_service::delete_api_key(&f.state.db, &f.owner, &key.id)
        .await
        .unwrap();
    let replacement =
        credentials::load_or_provision(&f.state.db, &f.state.encryption_keys, &f.owner, &row.id)
            .await
            .unwrap();
    key = key_service::get_api_key(&f.state.db, &f.owner, &replacement.api_key_id)
        .await
        .unwrap();
    assert!(key.allow_all_services && key.allow_all_nodes);
    assert!(key.scopes.contains(ASSISTANT_ACCOUNT_SCOPE));
    let chat = acks::for_key(&f.state.db, &f.owner, Some(&key.id))
        .await
        .unwrap()
        .unwrap();
    assert!(chat.is_orchestrator());
    assert!(account_gate(&f.state.db, &chat).await.unwrap().is_none());
    assert!(
        service_gate(&f.state.db, &chat, "service", "example", "Example", false)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        f.state
            .db
            .collection::<bson::Document>(ACKS)
            .count_documents(doc! {"conversation_id": &row.id})
            .await
            .unwrap(),
        0
    );
    // A subagent's successor key carries exactly its durable grants.
    let sub = fixture("role_authority_subagent").await;
    let service = connected(
        &sub.state.db,
        &sub.owner,
        "github",
        "https://api.github.com",
    )
    .await;
    super::assistant_team_service::set_grants(
        &sub.state.db,
        &sub.owner,
        &sub.chat.agent_id,
        super::assistant_team_service::GrantChange::Add(
            crate::models::assistant_agent::AgentGrants {
                service_ids: vec![service.clone()],
                ..Default::default()
            },
        ),
    )
    .await
    .unwrap();
    let rotated = key_service::rotate_api_key(
        &sub.state.db,
        &sub.state.encryption_keys,
        &sub.owner,
        &sub.chat.api_key_id,
    )
    .await
    .unwrap();
    let key = key_service::get_api_key(&sub.state.db, &sub.owner, &rotated.id)
        .await
        .unwrap();
    assert!(!key.allow_all_services && !key.allow_auto_connected_services);
    assert_eq!(key.allowed_service_ids, vec![service]);
    assert_eq!(key.scopes, "proxy");
}

#[tokio::test]
async fn acknowledgement_history_keeps_pending_and_only_twenty_decided_without_arguments() {
    let f = fixture("ack_history_bound").await;
    let pending = acks::request(
        &f.state.db,
        &f.chat,
        acks::Request {
            kind: "account",
            service: None,
            tool: None,
            arguments: None,
            summary: "Account",
            platform: false,
        },
    )
    .await
    .unwrap();
    let mut decided = Vec::new();
    for index in 0..25 {
        let mut row = pending.clone();
        row.id = Uuid::new_v4().to_string();
        row.status = "denied".into();
        row.created_at -= Duration::seconds(index + 1);
        row.decided_at = Some(row.created_at);
        decided.push(row);
    }
    f.state
        .db
        .collection::<AssistantAcknowledgement>(ACKS)
        .insert_many(decided)
        .await
        .unwrap();
    let rows = acks::history(&f.state.db, &f.owner, &f.row.id)
        .await
        .unwrap();
    assert_eq!(rows.len(), 21);
    assert_eq!(rows.iter().filter(|row| row.status == "pending").count(), 1);
    assert!(
        rows.iter()
            .all(|row| row.created_at >= pending.created_at - Duration::seconds(21))
    );
}

#[tokio::test]
async fn conversation_provisioning_rolls_back_its_key_when_the_first_message_cannot_commit() {
    let f = orchestrator_fixture("chat_provision_rollback").await;
    let db = &f.state.db;
    let keys = db.collection::<bson::Document>(crate::models::api_key::COLLECTION_NAME);
    let before = keys.count_documents(doc! {}).await.unwrap();
    // A deterministic validation failure happens after the key has been inserted
    // in begin_turn's transaction; no key, credential or conversation may escape.
    db.run_command(
        doc! {"collMod": crate::models::assistant_message::COLLECTION_NAME,
        "validator": {"text": {"$ne": "reject this message"}}, "validationLevel": "strict"},
    )
    .await
    .unwrap();
    let result = engine::begin_turn(
        db,
        &f.owner,
        &engine::TurnRequest {
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: Vec::new(),
            agent_id: None,
            conversation_id: None,
            text: "reject this message".into(),
            model: None,
            access_mode: None,
        },
        &f.state.encryption_keys,
    )
    .await;
    assert!(result.is_err());
    assert_eq!(keys.count_documents(doc! {}).await.unwrap(), before);
    assert_eq!(
        db.collection::<bson::Document>(crate::models::assistant_agent_credential::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn deleting_a_conversation_revokes_children_clears_bindings_and_audits_after_commit() {
    use crate::models::api_key_credential::{ApiKeyCredential, COLLECTION_NAME as CHILDREN};
    let f = orchestrator_fixture("chat_delete_children").await;
    let child = Uuid::new_v4().to_string();
    let key = &f.chat.api_key_id;
    let db = &f.state.db;
    super::security_effect_service::ensure_indexes(db)
        .await
        .unwrap();
    db.collection::<bson::Document>(CHILDREN)
        .insert_one(doc! {
            "_id": &child, "api_key_id": key, "user_id": &f.owner,
            "secret_hash": "private-hash", "secret_prefix": "nyxid_ag_child",
            "label": "Test child", "login_request_id": "test-login", "is_active": true,
            "created_at": bson::DateTime::now(),
        })
        .await
        .unwrap();
    db.collection::<bson::Document>(crate::models::agent_service_binding::COLLECTION_NAME)
        .insert_one(doc! {"_id": Uuid::new_v4().to_string(), "api_key_id": key,
        "user_id": &f.owner, "user_service_id": "service", "user_api_key_id": "credential",
        "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now()})
        .await
        .unwrap();
    idle(&f).await;
    engine::delete(db, &f.owner, &f.row.id).await.unwrap();
    let row = db
        .collection::<ApiKeyCredential>(CHILDREN)
        .find_one(doc! {"_id": &child})
        .await
        .unwrap()
        .unwrap();
    assert!(!row.is_active && row.revoked_at.is_some());
    assert_eq!(
        db.collection::<bson::Document>(crate::models::agent_service_binding::COLLECTION_NAME)
            .count_documents(doc! {"api_key_id": key})
            .await
            .unwrap(),
        0
    );
    super::security_effect_service::sweep(db, &f.state.encryption_keys)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let audit = db
                .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
                .find_one(doc! {"event_type": "agent_key_credential_revoked",
                "event_data.credential_id": &child})
                .await
                .unwrap();
            if audit.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn specialist_account_card_request_denied_audited_and_routed() {
    use super::assistant_settings_service as settings;
    use crate::models::assistant_settings::SpecialistAccessRequests;
    let f = fixture("strict_account_gate_card").await;
    f.state
        .db
        .collection::<bson::Document>(crate::models::assistant_settings::COLLECTION_NAME)
        .delete_one(doc! {"_id":&f.owner})
        .await
        .unwrap();
    let (denied, card) = acks::account_gate(&f.state.db, &f.chat)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(denied["error"], "access_request_denied");
    assert!(card.is_none());
    let audit = f
        .state
        .db
        .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
        .find_one(
            doc! {"event_type":"assistant_access_request_denied","event_data.scope":"account"},
        )
        .await
        .unwrap()
        .expect("account denial audit");
    let audit_data = audit.get_document("event_data").unwrap();
    assert_eq!(
        audit_data.get_str("requester_agent").unwrap(),
        f.chat.agent_id
    );
    assert_eq!(audit_data.get_str("thread").unwrap(), f.row.id);
    assert_eq!(
        audit_data.get_str("key").unwrap(),
        f.row.credential_api_key_id
    );
    assert!(matches!(
        audit_data.get("target"),
        None | Some(bson::Bson::Null)
    ));
    assert_eq!(audit_data.get_str("scope").unwrap(), "account");
    assert_eq!(audit_data.get_str("decision").unwrap(), "denied");
    settings::update(
        &f.state.db,
        &f.owner,
        settings::Update {
            specialist_access_requests: Some(SpecialistAccessRequests::RoutedToNyxbot),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let (_, card) = acks::account_gate(&f.state.db, &f.chat)
        .await
        .unwrap()
        .unwrap();
    assert!(card.is_some());
}

#[tokio::test]
async fn specialist_operation_scope_card_request_denied_audited_and_routed() {
    use super::assistant_settings_service as settings;
    use crate::models::assistant_settings::SpecialistAccessRequests;
    let f = fixture("strict_operation_scope_card").await;
    crate::test_utils::set_agent_operation_scopes_enabled(&f.state.db, &f.owner, true).await;
    let service = connected(
        &f.state.db,
        &f.owner,
        "operation-service",
        "http://127.0.0.1:9",
    )
    .await;
    super::assistant_team_service::set_grants(
        &f.state.db,
        &f.owner,
        &f.chat.agent_id,
        super::assistant_team_service::GrantChange::Add(
            crate::models::assistant_agent::AgentGrants {
                service_ids: vec![service.clone()],
                ..Default::default()
            },
        ),
    )
    .await
    .unwrap();
    settings::update(
        &f.state.db,
        &f.owner,
        settings::Update {
            specialist_access_requests: Some(SpecialistAccessRequests::Denied),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let err = super::assistant_acknowledgement_service::request_tracked(
        &f.state.db,
        &f.chat,
        super::assistant_acknowledgement_service::Request {
            kind: "operations",
            service: Some((&service, "operation-service", "Operation service")),
            tool: None,
            arguments: None,
            summary: "Request operation scope",
            platform: false,
        },
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("access_request_denied"));
    assert!(f.state.db.collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME).find_one(doc! {"event_type":"assistant_access_request_denied","event_data.scope":"operations"}).await.unwrap().is_some());
    settings::update(
        &f.state.db,
        &f.owner,
        settings::Update {
            specialist_access_requests: Some(SpecialistAccessRequests::RoutedToNyxbot),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let (row, created) = super::assistant_acknowledgement_service::request_tracked(
        &f.state.db,
        &f.chat,
        super::assistant_acknowledgement_service::Request {
            kind: "operations",
            service: Some((&service, "operation-service", "Operation service")),
            tool: None,
            arguments: Some(&json!({"expected_revision": 0, "all_operations": false})),
            summary: "Request operation scope",
            platform: false,
        },
    )
    .await
    .unwrap();
    assert!(created);
    assert_eq!(row.decider, "orchestrator");
}

#[tokio::test]
async fn specialist_skill_card_request_denied_audited_and_routed() {
    use super::assistant_settings_service as settings;
    use crate::models::assistant_settings::SpecialistAccessRequests;
    let f = fixture("strict_skill_card").await;
    settings::update(
        &f.state.db,
        &f.owner,
        settings::Update {
            specialist_access_requests: Some(SpecialistAccessRequests::Denied),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let args = serde_json::json!({"expected_revision":0,"skills":[{"source":"ornn","skill_id":"00000000-0000-0000-0000-000000000001","name":"strict-skill","version":"1.0","sha256":"0000000000000000000000000000000000000000000000000000000000000000","dependencies":[]}]});
    let err = super::assistant_acknowledgement_service::request_tracked(
        &f.state.db,
        &f.chat,
        super::assistant_acknowledgement_service::Request {
            kind: "skills",
            service: None,
            tool: Some("nyxid__request_agent_skills"),
            arguments: Some(&args),
            summary: "Request skill",
            platform: false,
        },
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("access_request_denied"));
    let audit = f
        .state
        .db
        .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
        .find_one(doc! {"event_type":"assistant_access_request_denied","event_data.scope":"skills"})
        .await
        .unwrap()
        .expect("skill denial audit");
    let data = audit.get_document("event_data").unwrap();
    assert_eq!(data.get_str("requester_agent").unwrap(), f.chat.agent_id);
    assert_eq!(data.get_str("thread").unwrap(), f.row.id);
    assert_eq!(data.get_str("decision").unwrap(), "denied");
    assert_eq!(
        f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME)
            .count_documents(doc! {"conversation_id":&f.row.id})
            .await
            .unwrap(),
        0
    );
    settings::update(
        &f.state.db,
        &f.owner,
        settings::Update {
            specialist_access_requests: Some(SpecialistAccessRequests::RoutedToNyxbot),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let (row, created) = super::assistant_acknowledgement_service::request_tracked(
        &f.state.db,
        &f.chat,
        super::assistant_acknowledgement_service::Request {
            kind: "skills",
            service: None,
            tool: Some("nyxid__request_agent_skills"),
            arguments: Some(&args),
            summary: "Request skill",
            platform: false,
        },
    )
    .await
    .unwrap();
    assert!(created);
    assert_eq!(row.decider, "orchestrator");
}

#[tokio::test]
async fn receipt_history_joins_visible_answer_turn_before_its_timestamp_beyond_latest_twenty() {
    let f = fixture("receipt_visible_turn_page").await;
    let card = acks::request(
        &f.state.db,
        &f.chat,
        acks::Request {
            kind: "account",
            service: None,
            tool: None,
            arguments: None,
            summary: "Account",
            platform: false,
        },
    )
    .await
    .unwrap();
    let created = card.created_at;
    let turn = card.creation_turn_id.clone().unwrap();
    assert_eq!(Some(&turn), f.row.active_turn.as_ref().map(|t| &t.turn_id));
    let mut cards = Vec::new();
    for i in 0..30 {
        let mut next = card.clone();
        next.id = Uuid::new_v4().to_string();
        next.status = "allowed".into();
        next.creation_turn_id = Some(format!("other-{i}"));
        next.created_at = created + Duration::seconds(i + 2);
        cards.push(next);
    }
    f.state
        .db
        .collection::<AssistantAcknowledgement>(ACKS)
        .insert_many(cards)
        .await
        .unwrap();
    f.state
        .db
        .collection::<bson::Document>(ACKS)
        .update_one(doc! {"_id":&card.id}, doc! {"$set":{"status":"denied"}})
        .await
        .unwrap();
    let recent = acks::history(&f.state.db, &f.owner, &f.row.id)
        .await
        .unwrap();
    assert!(!recent.iter().any(|c| c.id == card.id));
    // Page begins with the assistant answer, after the card's creation time.
    let page = acks::history_for_messages(
        &f.state.db,
        &f.owner,
        &f.row.id,
        Some(created + Duration::seconds(1)),
        std::slice::from_ref(&turn),
    )
    .await
    .unwrap();
    assert_eq!(page.iter().filter(|c| c.id == card.id).count(), 1);
    assert_eq!(page.len(), 21);
    let linked = page.iter().find(|c| c.id == card.id).unwrap();
    assert_eq!(linked.requested_turn_id, card.requested_turn_id);
    assert_eq!(linked.creation_turn_id.as_deref(), Some(turn.as_str()));
    let dto = crate::handlers::assistant_nyxagent::AcknowledgementResponse::from(linked.clone());
    assert_eq!(serde_json::to_value(dto).unwrap()["creation_turn_id"], turn);
}

#[tokio::test]
async fn built_in_channel_guide_needs_no_ornn_and_respects_guest_specialist_authority() {
    let f = orchestrator_fixture("builtin_setup_discovery").await;
    assert!(super::assistant_team_tools::read_only(
        "channel_setup_guide"
    ));
    assert!(super::assistant_team_tools::is_team_tool(
        "nyxid__channel_setup_guide"
    ));
    let (guide, error) = crate::handlers::assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__channel_setup_guide",
        &json!({}),
    )
    .await;
    assert!(!error, "{guide}");
    assert_eq!(guide["live_provider_verified"], false);
    let text = guide["guide"].as_str().unwrap();
    assert!(text.contains("/api/v1/webhooks/channel/x/platform"));
    assert!(text.contains("/2/dm_conversations/{id}/messages"));
    assert!(text.contains("Ornn is optional"));
    assert!(text.contains("Native public/personal") || text.contains("native public/personal"));
    assert!(text.contains("list_channel_adapters"));
    assert!(guide.to_string().len() < 16 * 1024);
    let mut guest = f.chat.clone();
    guest.guest = true;
    assert!(
        crate::handlers::assistant_team::execute_tool(
            &f.state,
            &guest,
            "nyxid__channel_setup_guide",
            &json!({})
        )
        .await
        .1
    );
    let specialist = direct_fixture("builtin_guide_specialist_acl").await;
    let (blocked, error) = crate::handlers::assistant_team::execute_tool(
        &specialist.state,
        &specialist.chat,
        "nyxid__channel_setup_guide",
        &json!({}),
    )
    .await;
    assert!(error);
    assert_eq!(blocked["error"], "orchestrator_only");
}

#[tokio::test]
async fn channel_setup_health_discovery_is_authorized_metadata_and_has_no_provider_effects() {
    let f = orchestrator_fixture("setup_health_acl_evidence").await;
    let org = Uuid::new_v4().to_string();
    f.state
        .db
        .collection(crate::models::user::COLLECTION_NAME)
        .insert_one(test_user(&org, UserType::Org))
        .await
        .unwrap();
    let bot_id = Uuid::new_v4().to_string();
    let bot = bson::doc! {"_id":&bot_id,"user_id":&org,"platform":"x","label":"Org DM",
    "platform_bot_id":"10","platform_bot_username":"support","webhook_registered":false,
    "webhook_secret_hash":"secret-must-not-leak","status":"active","is_active":true,
    "credential_source":"connection","connection_id":"credential-id",
    "bot_token_encrypted":bson::Binary {subtype:bson::spec::BinarySubtype::Generic,bytes:vec![1,2,3]},
    "created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()};
    let bots = f
        .state
        .db
        .collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME);
    bots.insert_one(&bot).await.unwrap();
    let observed = crate::services::channel_bot_service::get_bot(&f.state.db, &bot_id)
        .await
        .unwrap();
    crate::services::channel_inbound_diagnostics::record(
        &f.state.db,
        &observed,
        crate::services::channel_inbound_diagnostics::Outcome::EncryptedChatUnsupported,
    )
    .await;
    let bot = bots.find_one(doc! {"_id":&bot_id}).await.unwrap().unwrap();
    let args = json!({"bot_id":bot_id});
    let result = f
        .tools()
        .execute(&f.auth, "nyxid__get_channel_bot", &args)
        .await;
    assert!(result.is_error);
    let memberships = f
        .state
        .db
        .collection(crate::models::org_membership::COLLECTION_NAME);
    memberships
        .insert_one(crate::test_utils::test_membership(
            &org,
            &f.owner,
            crate::models::org_membership::OrgRole::Member,
            None,
        ))
        .await
        .unwrap();
    assert!(
        f.tools()
            .execute(&f.auth, "nyxid__get_channel_bot", &args)
            .await
            .is_error
    );
    f.state
        .db
        .collection::<bson::Document>(crate::models::org_membership::COLLECTION_NAME)
        .update_one(
            doc! {"org_user_id":&org,"member_user_id":&f.owner},
            doc! {"$set":{"role":"admin"}},
        )
        .await
        .unwrap();
    let view = call(&f, "get_channel_bot", args).await;
    let health = &view["health"];
    assert_eq!(
        health["last_inbound_outcome"]["code"],
        "x_encrypted_chat_unsupported"
    );
    assert_eq!(
        health["inbound_outcomes"]["x_encrypted_chat_unsupported"]["count"],
        1
    );
    assert!(
        health["recommended_action_text"]
            .as_str()
            .unwrap()
            .contains("cannot read or reply")
    );
    assert_eq!(health["provider_slug"], "twitter");
    assert_eq!(health["credential_connection_id"], "credential-id");
    assert_eq!(health["authorization"], "not_probed");
    assert_eq!(health["automatic_reply"], "not_verified");
    assert!(health["last_authenticated_inbound_at"].is_null());
    assert!(health["last_outbound_attempt_at"].is_null());
    assert!(!view.to_string().contains("secret-must-not-leak"));
    assert_eq!(
        bots.find_one(doc! {"_id":&bot_id}).await.unwrap().unwrap(),
        bot
    );
    assert_eq!(
        f.state
            .db
            .collection::<bson::Document>(crate::models::channel_message::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
}

async fn automation_action_card(f: &Fixture) -> AssistantAcknowledgement {
    let mut card = acks::request(
        &f.state.db,
        &f.chat,
        acks::Request {
            kind: "action",
            service: None,
            tool: Some("nyxid__delete_node"),
            arguments: Some(&json!({"node_id":"node"})),
            summary: "Delete node",
            platform: false,
        },
    )
    .await
    .unwrap();
    let work = crate::models::trigger_run::AutomationWork {
        run_id: Uuid::new_v4().to_string(),
        work_id: Uuid::new_v4().to_string(),
        coordinator_thread_id: f.row.id.clone(),
        role: "direct".into(),
        confirmation_policy: None,
    };
    f.state
        .db
        .collection::<bson::Document>(ACKS)
        .update_one(
            doc! {"_id":&card.id},
            doc! {"$set":{"automation_work":bson::to_bson(&work).unwrap()}},
        )
        .await
        .unwrap();
    f.state
        .db
        .collection::<bson::Document>(super::trigger_schedule::WORK)
        .insert_one(doc! {"_id":&work.run_id,"at":bson::DateTime::now(),"wake_generation":0_i64})
        .await
        .unwrap();
    card.automation_work = Some(work);
    card
}

#[tokio::test]
async fn automation_decision_rolls_back_when_queue_is_full_and_cannot_be_evicted() {
    let f = direct_fixture("automation_decision_queue_durability").await;
    let db = &f.state.db;
    let card = automation_action_card(&f).await;
    let mut events: Vec<_> = (0..engine::MAX_PENDING_EVENTS)
        .map(|_| super::assistant_team_service::event("notice", "existing".into(), None))
        .collect();
    let conversations =
        db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME);
    conversations
        .update_one(
            doc! {"_id": &f.row.id},
            doc! {"$set": {"pending_events": bson::to_bson(&events).unwrap()}},
        )
        .await
        .unwrap();
    assert!(matches!(
        acks::decide(db, &f.owner, &f.row.id, &card.id, true).await,
        Err(crate::errors::AppError::Conflict(_))
    ));
    let pending = db
        .collection::<AssistantAcknowledgement>(ACKS)
        .find_one(doc! {"_id": &card.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.status, "pending");
    assert!(pending.continuation_receipt_id.is_none());
    let unchanged = engine::get(db, &f.owner, &f.row.id).await.unwrap();
    assert_eq!(
        bson::to_bson(&unchanged.pending_events).unwrap(),
        bson::to_bson(&events).unwrap()
    );
    events.pop();
    conversations
        .update_one(
            doc! {"_id": &f.row.id},
            doc! {"$set": {"pending_events": bson::to_bson(&events).unwrap()}},
        )
        .await
        .unwrap();
    let decided = acks::decide(db, &f.owner, &f.row.id, &card.id, true)
        .await
        .unwrap();
    engine::push_events(
        db,
        &f.owner,
        &f.row.id,
        vec![super::assistant_team_service::event(
            "notice",
            "later".into(),
            None,
        )],
    )
    .await
    .unwrap();
    let current = engine::get(db, &f.owner, &f.row.id).await.unwrap();
    assert_eq!(current.pending_events.len(), engine::MAX_PENDING_EVENTS);
    assert!(
        current
            .pending_events
            .iter()
            .any(|event| event.text == "later")
    );
    assert!(
        current
            .pending_events
            .iter()
            .any(|event| event.kind == "automation_confirmation_decided"
                && event.text.contains(&decided.id))
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn automation_queue_notice_eviction_preserves_provider_approval() {
    let f = direct_fixture("automation_approval_queue_durability").await;
    let db = &f.state.db;
    let approval = super::assistant_team_service::event(
        super::cma_operation::APPROVAL_EVENT_KIND,
        "Approval needed".into(),
        None,
    );
    let mut events = vec![approval.clone()];
    let mut automation =
        super::assistant_team_service::event("automation_work", "pending work".into(), None);
    automation.automation_work = Some(crate::models::trigger_run::AutomationWork {
        run_id: Uuid::new_v4().to_string(),
        work_id: Uuid::new_v4().to_string(),
        coordinator_thread_id: f.row.id.clone(),
        role: "direct".into(),
        confirmation_policy: None,
    });
    events.push(automation.clone());
    while events.len() < engine::MAX_PENDING_EVENTS {
        events.push(super::assistant_team_service::event(
            "notice",
            "ordinary notice".into(),
            None,
        ));
    }
    let evictable = events[2].id.clone();
    db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &f.row.id},
            doc! {"$set": {"pending_events": bson::to_bson(&events).unwrap()}},
        )
        .await
        .unwrap();
    let notice = super::assistant_team_service::event("notice", "new notice".into(), None);
    let current = engine::push_events(db, &f.owner, &f.row.id, vec![notice.clone()])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.pending_events.len(), engine::MAX_PENDING_EVENTS);
    assert!(
        current
            .pending_events
            .iter()
            .any(|event| { event.id == approval.id })
    );
    assert!(
        current
            .pending_events
            .iter()
            .any(|event| event.id == automation.id)
    );
    assert!(
        current
            .pending_events
            .iter()
            .any(|event| event.id == notice.id)
    );
    assert!(
        !current
            .pending_events
            .iter()
            .any(|event| event.id == evictable)
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn provider_approvals_cannot_wake_a_thread_at_the_event_streak_cap() {
    use super::{assistant_team_service as team, async_service_operation as operations};
    use crate::models::assistant_conversation::{COLLECTION_NAME, TurnOrigin};
    let f = orchestrator_fixture("provider_approval_capped_wake").await;
    f.state
        .db
        .collection::<bson::Document>(COLLECTION_NAME)
        .update_one(
            doc! {"_id":&f.row.id},
            doc! {"$set":{"active_turn":bson::Bson::Null,"event_streak":team::MAX_EVENT_STREAK}},
        )
        .await
        .unwrap();
    let approval = team::event(
        super::cma_operation::APPROVAL_EVENT_KIND,
        "Approval needed".into(),
        None,
    );
    engine::push_events(&f.state.db, &f.owner, &f.row.id, vec![approval.clone()])
        .await
        .unwrap();
    assert!(
        team::queued(&f.state.db, Some(&f.owner))
            .await
            .unwrap()
            .is_empty()
    );
    crate::handlers::assistant_team::wake(&f.state, &f.owner, &f.row.id).await;
    let mut row = engine::get(&f.state.db, &f.owner, &f.row.id).await.unwrap();
    assert!(row.active_turn.is_none());
    assert_eq!(row.event_streak, team::MAX_EVENT_STREAK);
    assert_eq!(row.pending_events[0].id, approval.id);
    assert!(operations::select_events(&mut row, TurnOrigin::User).is_empty());
    let selected = operations::select_events(&mut row, TurnOrigin::Event);
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].id, approval.id);
    f.state.db.drop().await.unwrap();
}
