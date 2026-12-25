use super::*;

pub(super) struct OrgChain {
    pub(super) org: org_agent_tests::Fixture,
    pub(super) publisher: Chain,
    pub(super) specialist: Chain,
    pub(super) turn: Turn,
    pub(super) published: Published,
}

impl OrgChain {
    pub(super) async fn new(name: &str) -> Self {
        let org = Box::pin(org_agent_tests::Fixture::new(name)).await;
        let publisher = fixture::specialist(&org.state, &org.admin, "publisher").await;
        let publisher = Chain::from_fixture(publisher).await;
        let (published, _) = publisher.initial().await;
        let (agent, _) = org.create().await;
        let home = crate::services::assistant_team_service::home_thread_for(
            &org.state.db,
            &org.state.encryption_keys,
            &org.member,
            &agent,
        )
        .await
        .unwrap();
        fixture::reviewed(&org.state, &org.member).await;
        let registry = publisher.registry.clone();
        let catalog = publisher.catalog.clone();
        let personal_decoy =
            connections::create(&org.state, &org.member, &catalog, &registry.server.uri()).await;
        let connection =
            connections::create(&org.state, &org.org, &catalog, &registry.server.uri()).await;
        connections::allow_generic_approval(&org.state, &org.member, &catalog).await;
        connections::allow_generic_approval(&org.state, &org.org, &catalog).await;
        registry.configure_org(
            &published,
            &org.state,
            &org.org,
            &org.member,
            &connection.marker,
            &personal_decoy.marker,
        );
        let row = fixture::begin(&org.state, &org.member, &home.id).await;
        let chat = authority_fixtures::chat_for_row(&org.state, &org.member, &row).await;
        let nyxbot = authority_fixtures::new_orchestrator(
            &org.state,
            &org.member,
            "Attach reviewed guidance",
        )
        .await;
        let f = Fixture {
            state: org.state.clone(),
            owner: org.member.clone(),
            row,
            chat,
            auth: test_auth_user(&org.member),
            nyxbot_thread: nyxbot.id.clone(),
        };
        let specialist = Chain {
            f,
            registry,
            catalog,
            connection,
        };
        let first = specialist.current().await;
        specialist.f.finish_turn(&first.row).await;
        let managing = authenticate_id(&specialist.f, &nyxbot.id).await;
        let mut args = json!({"org":org.org,"agent":agent.id,"selection":{"expected_revision":0,"skills":[published.pin]}});
        args["selection"]["skills"][0]["preload"] = json!(["SKILL.md"]);
        let card = result(
            call(
                &specialist.f,
                &managing,
                "nyxid__set_agent_skills",
                args.clone(),
            )
            .await,
            true,
        )
        .await;
        assert_eq!(card["decider"], "user");
        let ack = card["acknowledgement_id"].as_str().unwrap();
        let Err(refusal) = acks::decide(&org.state.db, &org.admin, &nyxbot.id, ack, true).await
        else {
            panic!("different user must not decide the card");
        };
        assert_eq!(refusal.error_key(), "not_found");
        assert_eq!(refusal.error_code(), 1003);
        acks::decide(&org.state.db, &org.member, &nyxbot.id, ack, true)
            .await
            .unwrap();
        args["acknowledgement_id"] = json!(ack);
        let applied = result(
            call(
                &specialist.f,
                &managing,
                "nyxid__set_agent_skills",
                args.clone(),
            )
            .await,
            false,
        )
        .await;
        assert_eq!(applied["revision"], 1);
        let stale = result(
            call(&specialist.f, &managing, "nyxid__set_agent_skills", args).await,
            true,
        )
        .await;
        assert_error(&stale, "conflict", 1004);
        specialist.assert_pin(&published).await;
        // docs/ORG_AGENTS.md:163 retains runtime policy independently of pin approval.
        crate::services::assistant_settings_service::update(
            &org.state.db,
            &org.member,
            crate::services::assistant_settings_service::Update {
                access_mode: Some(crate::models::assistant_settings::AccessMode::Autopilot),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let turn = specialist.next(&first).await;
        assert_eq!(agent.user_id, org.org);
        assert_ne!(org.member, org.org);
        assert_eq!(
            turn.auth.assistant_agent_owner_id.as_deref(),
            Some(org.org.as_str())
        );
        Self {
            org,
            publisher,
            specialist,
            turn,
            published,
        }
    }

    pub(super) async fn close(self) {
        self.org.readiness.abort();
        let _ = self.org.readiness.await;
        self.publisher.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn org_binding_reads_published_pin_in_next_restricted_turn() {
    Box::pin(async {
        let chain = OrgChain::new("runtime_chain_org").await;
        let f = &chain.specialist.f;
        let current = agent(f, &f.chat.agent_id).await;
        let before = chain.specialist.registry.count().await;
        let context =
            crate::handlers::agent_skills::preload_for_turn(&f.state, &chain.turn.row, &current)
                .await
                .unwrap();
        assert!(context.contains(&json!(&chain.published.markdown).to_string()));
        chain
            .specialist
            .registry
            .assert_download(
                before,
                &chain.published,
                f,
                &chain.specialist.connection.marker,
            )
            .await;
        chain
            .specialist
            .read_files(&chain.turn, &chain.published)
            .await;
        super::personal::ordinary_access_denied(&chain.specialist, &chain.turn, &chain.published)
            .await;
        chain.close().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn org_authored_publication_refuses_without_personal_fallback() {
    Box::pin(async {
        let org = Box::pin(org_agent_tests::Fixture::new("runtime_chain_org_draft")).await;
        let (agent, _) = org.create().await;
        let home = crate::services::assistant_team_service::home_thread_for(
            &org.state.db,
            &org.state.encryption_keys,
            &org.admin,
            &agent,
        )
        .await
        .unwrap();
        fixture::reviewed(&org.state, &org.admin).await;
        let registry = Arc::new(Registry::new().await);
        let catalog = connections::catalog(&org.state, &registry.server.uri()).await;
        let _decoy =
            connections::create(&org.state, &org.admin, &catalog, &registry.server.uri()).await;
        let connection =
            connections::create(&org.state, &org.org, &catalog, &registry.server.uri()).await;
        let row = fixture::begin(&org.state, &org.admin, &home.id).await;
        let chat = authority_fixtures::chat_for_row(&org.state, &org.admin, &row).await;
        let f = Fixture {
            state: org.state.clone(),
            owner: org.admin.clone(),
            row,
            chat,
            auth: test_auth_user(&org.admin),
            nyxbot_thread: String::new(),
        };
        let chain = Chain {
            f,
            registry,
            catalog,
            connection,
        };
        let first = chain.current().await;
        let before = chain.registry.count().await;
        let draft = authored::input(&agent.id);
        // The MCP projection sanitizes generic conflicts. Check the specific
        // publication refusal at the native handler using the same live actor.
        let error = Box::pin(crate::handlers::agent_skills::dispatch(
            &chain.f.state,
            first.auth.chat.as_ref().unwrap(),
            "draft_agent_skill",
            &draft,
        ))
        .await;
        assert!(matches!(error, Err(crate::errors::AppError::Conflict(message)) if message.starts_with("owner_binding_unavailable:")));
        let refusal = result(
            call(
                &chain.f,
                &first.auth,
                "nyxid__draft_agent_skill",
                draft,
            )
            .await,
            true,
        )
        .await;
        assert_eq!(refusal["error"], "conflict");
        assert_eq!(refusal["error_code"], 1004);
        assert_no_body(&refusal);
        assert_eq!(chain.registry.count().await, before);
        assert_eq!(chain.registry.writes().await, 0);
        let stored = super::agent(&chain.f, &agent.id).await;
        assert!(stored.skills.is_empty());
        assert_eq!(stored.skills_revision, 0);
        chain.f.finish_turn(&first.row).await;
        let next = chain.next(&first).await;
        super::authority::unbound(&chain, &next, &Uuid::new_v4().to_string()).await;
        org.readiness.abort();
        let _ = org.readiness.await;
        chain.close().await;
    })
    .await;
}
