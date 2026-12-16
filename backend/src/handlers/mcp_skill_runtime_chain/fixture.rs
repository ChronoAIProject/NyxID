use super::*;
use crate::models::{api_key::ApiKey, assistant_acknowledgement::AssistantAcknowledgement};
use crate::services::{
    assistant_agent_learning, assistant_nyxagent as engine, assistant_settings_service,
};

pub(super) struct Turn {
    pub(super) row: AssistantConversation,
    pub(super) auth: McpAuthContext,
}

pub(super) struct Chain {
    pub(super) f: Fixture,
    pub(super) registry: Arc<Registry>,
    pub(super) catalog: crate::models::downstream_service::DownstreamService,
    pub(super) connection: connections::Connection,
}

pub(super) async fn reviewed(state: &crate::AppState, actor: &str) {
    assistant_settings_service::update(
        &state.db,
        actor,
        assistant_settings_service::Update {
            access_mode: Some(crate::models::assistant_settings::AccessMode::Nyxmode),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for flag in [
        assistant_agent_learning::FLAG_KEY,
        flags::NYXAGENT_ENGINE_FLAG_KEY,
    ] {
        flags::set_platform_override(
            &state.db,
            flag,
            &flags::FlagTarget::User(actor.into()),
            true,
            actor,
        )
        .await
        .unwrap();
    }
}

impl Chain {
    pub(super) async fn personal(name: &str) -> Self {
        let f = Box::pin(authority_fixtures::fixture(name)).await;
        Self::from_fixture(f).await
    }

    pub(super) async fn from_fixture(f: Fixture) -> Self {
        reviewed(&f.state, &f.owner).await;
        // Publication queues a real continuation. Exhaust only the automatic
        // event-turn budget so this fixture can start the next turn explicitly.
        let limit = crate::services::assistant_team_service::EVENT_TURNS_PER_HOUR;
        for _ in 0..limit {
            assert!(
                crate::services::coordination_service::RateWindowStore::admit(
                    &f.state.db,
                    "assistant_event_turns",
                    &f.owner,
                    limit,
                    std::time::Duration::from_secs(3600)
                )
                .await
                .unwrap()
                .allowed
            );
        }
        review::migrate_publication_targets(&f.state, false)
            .await
            .unwrap();
        let registry = Arc::new(Registry::new().await);
        let catalog = connections::catalog(&f.state, &registry.server.uri()).await;
        let connection =
            connections::create(&f.state, &f.owner, &catalog, &registry.server.uri()).await;
        connections::allow_generic_approval(&f.state, &f.owner, &catalog).await;
        assert_ungranted(&agent(&f, &f.chat.agent_id).await);
        Self {
            f,
            registry,
            catalog,
            connection,
        }
    }

    pub(super) async fn current(&self) -> Turn {
        self.authenticated(self.f.row.clone()).await
    }

    pub(super) async fn authenticated(&self, row: AssistantConversation) -> Turn {
        let auth = authenticate_id(&self.f, &row.id).await;
        let chat = auth.chat.as_ref().expect("authenticated specialist turn");
        assert_eq!(chat.agent_id, self.f.chat.agent_id);
        assert_eq!(chat.conversation_id, row.id);
        assert_eq!(chat.user_id, self.f.owner);
        assert_eq!(
            chat.turn_id.as_deref(),
            Some(row.active_turn.as_ref().unwrap().turn_id.as_str())
        );
        assert!(chat.turn_live && !chat.is_orchestrator());
        let turn = Turn { row, auth };
        self.assert_restricted(&turn).await;
        turn
    }

    pub(super) async fn next(&self, previous: &Turn) -> Turn {
        let row = self
            .f
            .begin_turn(TurnOrigin::User, "Read the approved procedure")
            .await;
        assert_ne!(
            previous.row.active_turn.as_ref().unwrap().turn_id,
            row.active_turn.as_ref().unwrap().turn_id
        );
        self.authenticated(row).await
    }

    pub(super) async fn assert_restricted(&self, turn: &Turn) {
        assert!(!turn.auth.allow_all_services);
        assert!(turn.auth.allowed_service_ids.is_empty());
        assert!(turn.auth.allowed_platform_service_ids.is_empty());
        let key: ApiKey = self
            .f
            .state
            .db
            .collection(crate::models::api_key::COLLECTION_NAME)
            .find_one(doc! {"_id": &turn.row.credential_api_key_id})
            .await
            .unwrap()
            .unwrap();
        assert!(!key.allow_all_services && !key.allow_auto_connected_services);
        assert!(key.allowed_service_ids.is_empty());
        assert_ungranted(&agent(&self.f, &self.f.chat.agent_id).await);
    }

    pub(super) async fn draft(
        &self,
        turn: &Turn,
        args: Value,
    ) -> (Proposal, AssistantAcknowledgement) {
        let writes = self.registry.writes().await;
        let card = result(
            call(&self.f, &turn.auth, "nyxid__draft_agent_skill", args).await,
            true,
        )
        .await;
        assert_eq!(card["error"], "acknowledgement_required");
        assert_eq!(card["source"], "authored");
        assert_eq!(card["agent_id"], self.f.chat.agent_id);
        let proposal = self.proposal(card["proposal_id"].as_str().unwrap()).await;
        let card: AssistantAcknowledgement = self
            .f
            .state
            .db
            .collection(crate::models::assistant_acknowledgement::COLLECTION_NAME)
            .find_one(doc! {"_id":card["acknowledgement_id"].as_str().unwrap()})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(card.status, "pending");
        assert_eq!(self.registry.writes().await, writes);
        (proposal, card)
    }

    async fn proposal(&self, id: &str) -> Proposal {
        self.f
            .state
            .db
            .collection(PROPOSALS_COLLECTION_NAME)
            .find_one(doc! {"_id":id})
            .await
            .unwrap()
            .unwrap()
    }

    pub(super) async fn decide(
        &self,
        card: &AssistantAcknowledgement,
        actor: &str,
        decision: &str,
    ) -> crate::errors::AppResult<Value> {
        let Json(decided) = Box::pin(crate::handlers::assistant_nyxagent::decide_acknowledgement(
            axum::extract::State(self.f.state.clone()),
            test_auth_user(actor),
            axum::extract::Path((card.conversation_id.clone(), card.id.clone())),
            Json(serde_json::from_value(json!({"decision":decision})).unwrap()),
        ))
        .await?;
        Ok(serde_json::to_value(decided).unwrap())
    }

    pub(super) async fn publish(
        &self,
        proposal: &Proposal,
        card: &AssistantAcknowledgement,
        id: &str,
        verb: &str,
    ) -> Published {
        let published = self.registry.publication(&self.f, proposal, id, verb).await;
        let count = self.registry.count().await;
        let writes = self.registry.writes().await;
        let decided = self.decide(card, &self.f.owner, "allow").await.unwrap();
        assert_eq!(decided["status"], "used");
        let stored = self.proposal(&proposal.id).await;
        assert_eq!(stored.status, "pinned");
        let p = stored.publication.unwrap();
        assert_eq!(p.skill_id.as_deref(), Some(id));
        assert_eq!(p.sha256, published.pin.sha256);
        assert_eq!(p.version, published.pin.version);
        assert!(p.verified_at.is_some());
        self.assert_pin(&published).await;
        self.registry
            .assert_published_requests(count, &self.f, &self.connection.marker)
            .await;
        assert_eq!(self.registry.writes().await, writes + 1);
        self.registry.assert_publication_count(verb, id, 1).await;
        assert_eq!(
            self.decide(card, &self.f.owner, "allow").await.unwrap()["status"],
            "used"
        );
        assert_eq!(self.registry.writes().await, writes + 1);
        self.registry.assert_publication_count(verb, id, 1).await;
        self.assert_pin(&published).await;
        published
    }

    pub(super) async fn assert_pin(&self, published: &Published) {
        let actual = agent(&self.f, &self.f.chat.agent_id).await;
        assert_eq!(actual.skills, vec![published.pin.clone()]);
        assert_eq!(actual.skills_revision, published.revision);
        assert_ungranted(&actual);
    }

    pub(super) async fn read(&self, turn: &Turn, args: Value, error: bool) -> Value {
        let before = self.registry.count().await;
        let response = call(&self.f, &turn.auth, "nyxid__skill_read", args).await;
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let envelope: Value = serde_json::from_slice(&bytes).unwrap();
        let value: Value = serde_json::from_str(
            envelope["result"]["content"][0]["text"]
                .as_str()
                .expect("structured skill-read result"),
        )
        .expect("JSON skill-read result");
        if envelope["result"]["isError"] != error {
            let requests = self.registry.server.received_requests().await.unwrap();
            eprintln!(
                "runtime read mismatch: error_code={}, upstream_requests={}, expected_connection={}",
                value["error_code"].as_i64().unwrap_or_default(),
                requests.len() - before,
                requests[before..].iter().all(|r| r
                    .headers
                    .get("x-ornn-credential")
                    .is_some_and(|v| v == &self.connection.marker))
            );
        }
        assert_eq!(envelope["result"]["isError"], error);
        value
    }

    pub(super) async fn read_files(&self, turn: &Turn, published: &Published) -> String {
        self.assert_restricted(turn).await;
        let before = self.registry.count().await;
        let page = self
            .read(
                turn,
                json!({"skill":published.pin.skill_id,"path":"SKILL.md","offset":0}),
                false,
            )
            .await;
        assert_page(&page, published, "SKILL.md", &published.markdown);
        self.registry
            .assert_download(before, published, &self.f, &self.connection.marker)
            .await;
        let source = page["source_fingerprint"].as_str().unwrap().to_owned();
        let before = self.registry.count().await;
        let reference = self.read(turn, json!({"skill":published.pin.skill_id,"path":"references/checklist.md","offset":0,"source_fingerprint":source}), false).await;
        assert_page(
            &reference,
            published,
            "references/checklist.md",
            &published.reference,
        );
        assert_eq!(reference["source_fingerprint"], source);
        self.registry
            .assert_download(before, published, &self.f, &self.connection.marker)
            .await;
        self.assert_pin(published).await;
        self.assert_restricted(turn).await;
        source
    }

    pub(super) async fn initial(&self) -> (Published, Turn) {
        let first = self.current().await;
        assert_eq!(
            agent(&self.f, &self.f.chat.agent_id).await.skills_revision,
            0
        );
        let (draft, card) = self
            .draft(&first, authored::input(&self.f.chat.agent_id))
            .await;
        self.f.finish_turn(&first.row).await;
        let published = self
            .publish(&draft, &card, &Uuid::new_v4().to_string(), "POST")
            .await;
        assert_eq!(published.revision, 1);
        let next = self.next(&first).await;
        (published, next)
    }

    pub(super) async fn close(self) {
        self.registry.assert_no_unexpected_requests();
        self.f.state.db.drop().await.unwrap();
    }
}

fn assert_page(page: &Value, published: &Published, path: &str, expected: &str) {
    assert_eq!(page["skill_id"], published.pin.skill_id);
    assert_eq!(page["version"], published.pin.version);
    assert_eq!(page["archive_sha256"], published.pin.sha256);
    assert_eq!(page["path"], path);
    assert_eq!(
        page["sha256"],
        hex::encode(Sha256::digest(expected.as_bytes()))
    );
    assert_eq!(page["total_bytes"], expected.len());
    assert_eq!(page["offset"], 0);
    assert_eq!(page["complete"], true);
    assert!(page["next_offset"].is_null());
    assert_eq!(page["untrusted_guidance"], true);
    assert!(page["content"] == expected, "runtime package body differs");
}

pub(super) async fn specialist(state: &crate::AppState, owner: &str, name: &str) -> Fixture {
    let orchestrator =
        authority_fixtures::new_orchestrator(state, owner, "Review the procedure").await;
    let (_, home) = crate::services::assistant_team_service::create_specialist(
        &state.db,
        &state.encryption_keys,
        owner,
        crate::services::assistant_team_service::CreateRequest {
            name: name.into(),
            description: "Review synthetic weekly work".into(),
            display_name: None,
            persona: None,
            voice_instructions: None,
            targets: Default::default(),
            machines: None,
            logins: None,
            account_read: false,
            specialty: None,
            created_by: "user",
        },
    )
    .await
    .unwrap()
    .unwrap();
    let row = begin(state, owner, &home.id).await;
    let chat = authority_fixtures::chat_for_row(state, owner, &row).await;
    Fixture {
        state: state.clone(),
        owner: owner.into(),
        row,
        chat,
        auth: test_auth_user(owner),
        nyxbot_thread: orchestrator.id,
    }
}

pub(super) async fn begin(
    state: &crate::AppState,
    actor: &str,
    thread: &str,
) -> AssistantConversation {
    let request: engine::TurnRequest = serde_json::from_value(
        json!({"conversation_id":thread,"text":"Review the approved procedure"}),
    )
    .unwrap();
    engine::begin_turn(&state.db, actor, &request, &state.encryption_keys)
        .await
        .unwrap()
}
