use super::*;
use crate::{
    models::service_account,
    mw::rate_limit,
    services::{guild, service_account_service},
    test_utils::connect_transaction_test_database_with_command_handler,
};
use axum::extract::FromRequestParts;
use mongodb::event::{EventHandler, command::CommandEvent};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

struct Page {
    state: AppState,
    app: Router,
    person: Person,
    cookie: String,
    secret: String,
    global: rate_limit::SharedRateLimiter,
    ip: rate_limit::SharedPerIpRateLimiter,
    server: MockServer,
    count: Arc<AtomicUsize>,
}

impl Page {
    async fn new() -> Self {
        let count = Arc::new(AtomicUsize::new(0));
        let observed = count.clone();
        let db = connect_transaction_test_database_with_command_handler(
            "workspace_page",
            EventHandler::callback(move |event| {
                if let CommandEvent::Started(event) = event
                    && !matches!(event.command_name.as_str(), "endSessions" | "hello")
                    && event.command.get_str("update").ok()
                        != Some(crate::models::security_replica::COLLECTION_NAME)
                {
                    observed.fetch_add(1, Ordering::Relaxed);
                }
            }),
        )
        .await;
        let server = MockServer::start().await;
        let mut state = test_app_state(db.clone());
        state.shutdown = Default::default();
        state.workspaces = Some(Config::for_test(&server.uri()).with_answers());
        crate::services::security_readiness_service::ready_test_replica(&db).await;
        setup::ensure_indexes(&db).await.unwrap();
        let auth = login(&state, false).await;
        let user = auth.user_id.to_string();
        for key in [
            flags::WORKSPACES_FLAG_KEY,
            flags::NYXAGENT_ENGINE_FLAG_KEY,
            flags::ASSISTANT_GUILD_FLAG_KEY,
            flags::WORKSPACE_SETUP_FLAG_KEY,
        ] {
            flags::set_platform_override(
                &db,
                key,
                &flags::FlagTarget::User(user.clone()),
                true,
                &user,
            )
            .await
            .unwrap();
        }
        let (sa, _) = service_account_service::create_service_account(
            &db,
            "Directory",
            None,
            "openid",
            &[],
            None,
            &user,
        )
        .await
        .unwrap();
        let mut config = guild::configured();
        config.url = server.uri().parse().unwrap();
        config.service_account_id = sa.client_id;
        config.runner_client_id = Some("computer-app".into());
        let hash = crate::crypto::token::hash_token(config.service_account_secret.expose());
        db.collection::<bson::Document>(service_account::COLLECTION_NAME)
            .update_one(
                doc! {"_id":sa.id},
                doc! {"$set":{"client_secret_hash":hash}},
            )
            .await
            .unwrap();
        state.guild = Some(Arc::new(config));
        let secret = client(&state, "receiver").await.unwrap().1.unwrap();
        let session = token_service::create_session(&db, &user, None, None)
            .await
            .unwrap();
        let person = Person {
            user: auth.user_id,
            sid: session.session_id.parse().unwrap(),
        };
        let app = crate::routes::build_router_with_state(state.clone())
            .0
            .with_state(state.clone());
        Mock::given(wiremock::matchers::any()).respond_with(move |req: &wiremock::Request| {
            let data = match req.url.path() {
                "/readyz" => json!({"status":"ready","version":"1.0.0"}),
                "/v1/people/workspaces" => json!({"workspaces":[],"can_create_for":[]}),
                "/v1/me" => json!({"subject":user,"memberships":[{"workspace_id":WS,"member_id":MEMBER}]}),
                path if path == format!("/v1/workspaces/{WS}") => json!({"id":WS,"name":"Studio","owner":{"type":"person","id":user},"state":"active","revision":1,"spend_unit":"credit"}),
                _ => json!({"items":[],"as_of":"0000000000000000001"}),
            };
            ResponseTemplate::new(200).set_body_json(data)
        }).mount(&server).await;
        let page = Self {
            state,
            app,
            server,
            count,
            secret,
            cookie: session.session_token,
            person,
            global: rate_limit::create_rate_limiter(db.clone(), 10000, 10000),
            ip: rate_limit::create_per_ip_rate_limiter(db, "general_ip", 10000, 60),
        };
        page.count.store(0, Ordering::Relaxed);
        page
    }

    async fn limits(&self) {
        assert!(
            self.ip
                .check_shared(std::net::Ipv4Addr::LOCALHOST.into())
                .await
                .unwrap()
        );
        assert!(self.global.check_shared().await.unwrap());
    }
    async fn browser(&self) {
        self.limits().await;
        let (mut parts, _) = Request::get("/api/v1/assistant/nyxagent/workspaces")
            .header("cookie", format!("nyx_session={}", self.cookie))
            .body(())
            .unwrap()
            .into_parts();
        let auth = AuthUser::from_request_parts(&mut parts, &self.state)
            .await
            .unwrap();
        assert_eq!(auth.session_id, Some(self.person.sid));
    }
    async fn callback(&self, token: &str) {
        self.limits().await;
        assert_eq!(
            inspect(&self.app, "receiver", &self.secret, token).await["active"],
            true
        );
    }
    async fn read(&self, view: &str) {
        let previous = self.server.received_requests().await.unwrap().len();
        self.browser().await;
        let query =
            serde_json::from_value(json!({"view":view, "workspace":(view!="mine").then_some(WS)}))
                .unwrap();
        Box::pin(operations::read(&self.state, self.person, query))
            .await
            .unwrap_or_else(|e| panic!("read {view} failed: {e:?}"));
        let requests = self.server.received_requests().await.unwrap();
        for request in &requests[previous..] {
            if request.url.path() == "/readyz" {
                assert_eq!(request.method, "GET");
                assert!(!request.headers.contains_key("authorization"));
                continue;
            }
            self.callback(
                request.headers["authorization"]
                    .to_str()
                    .unwrap()
                    .strip_prefix("Bearer ")
                    .unwrap(),
            )
            .await;
        }
    }
    async fn setup(&self, request: setup::Request) {
        self.browser().await;
        setup::human(&self.state, self.person, "", request)
            .await
            .unwrap();
    }
    async fn board(&self) {
        for view in [
            "workspace",
            "work",
            "identity",
            "agents",
            "members",
            "departments",
            "connections",
        ] {
            self.read(view).await;
        }
    }
}

// Drive the browser and receiver schedules on a paused clock. The database
// driver and the HTTP fixture use real time while each operation runs.
#[tokio::test]
async fn workspace_page_commands() {
    tokio::time::pause();
    let start = tokio::time::Instant::now();
    let mut timeline = vec![];
    while start.elapsed() < Duration::from_secs(3600) {
        timeline.push(start.elapsed().as_secs());
        tokio::time::advance(Duration::from_secs(1)).await;
    }
    tokio::time::resume();
    let chat = Page::new().await;
    let index = Page::new().await;
    let board = Page::new().await;
    let owner = chat.person.user.to_string();
    let db = &chat.state.db;
    crate::services::assistant_nyxagent::ensure_indexes(db)
        .await
        .unwrap();
    let thread =
        crate::services::assistant_authority_tests::new_orchestrator(&chat.state, &owner, "Hello")
            .await;
    chat.count.store(0, Ordering::Relaxed);
    let mut ordinary = 0;
    index.read("mine").await;
    eprintln!("directory {}", index.count.load(Ordering::Relaxed));
    board.read("mine").await;
    board.browser().await;
    let mut token = Zeroizing::new(String::new());
    for second in timeline {
        if second.is_multiple_of(280) {
            let before = chat.count.load(Ordering::Relaxed);
            crate::services::assistant_nyxagent::history_page(db, &owner, &thread.id, 20, None)
                .await
                .unwrap();
            let cost = chat.count.load(Ordering::Relaxed) - before;
            ordinary += cost;
            chat.count.fetch_sub(cost, Ordering::Relaxed);
            let (_, _, cards) = crate::services::assistant_nyxagent::history_with_cards(
                db, &owner, &thread.id, 20, None, true,
            )
            .await
            .unwrap();
            if cards {
                chat.setup(setup::Request::List(thread.id.clone())).await;
            }
            if second == 0 {
                index.setup(setup::Request::Pending).await;
                board.setup(setup::Request::Pending).await;
            }
        }
        let renew = stream::RENEW.as_secs();
        let age = second % (renew + 1);
        if second == 0 {
            let before = board.count.load(Ordering::Relaxed);
            board.board().await;
            eprintln!(
                "board snapshot {}",
                board.count.load(Ordering::Relaxed) - before
            );
        }
        if age == 0 {
            token = board.person.mint(&board.state).await.unwrap();
        }
        if age < renew && age.is_multiple_of(30) {
            let before = board.count.load(Ordering::Relaxed);
            board.callback(&token).await;
            if second == 0 {
                eprintln!(
                    "person callback with limits {}",
                    board.count.load(Ordering::Relaxed) - before
                );
            }
        }
        if second > 0 && second.is_multiple_of(stream::RECHECK.as_secs()) {
            let before = board.count.load(Ordering::Relaxed);
            board.person.revalidate(&board.state).await.unwrap();
            assert_eq!(board.count.load(Ordering::Relaxed) - before, 1);
        }
    }
    let history = chat.count.load(Ordering::Relaxed);
    let added = history.saturating_sub(ordinary);
    let directory = index.count.load(Ordering::Relaxed);
    let opened = board.count.load(Ordering::Relaxed);
    eprintln!("history {ordinary} with cards {history}, index {directory}, board {opened}");
    assert!(added <= 10 && directory <= 80 && opened <= 800);

    let rows = db.collection::<bson::Document>(crate::models::workspace_proposal::COLLECTION_NAME);
    for (phase, generation, id, proposal, expected) in [
        ("head", 1, "workspace", "workspace", true),
        ("proposal", 1, "settings-button", "settings-button", true),
        ("proposal", 1, "answer-row", "answer-D1234567890", true),
        ("proposal", 0, "share", "agent", true),
        ("proposal", 1, "version", "workspace", false),
    ] {
        rows.insert_one(doc!{"_id":id,"proposal_id":proposal,"phase":phase,"generation":generation,
            "user_id":&owner,"conversation_id":&thread.id,"expires_at":bson::DateTime::from_chrono(Utc::now()+chrono::Duration::minutes(5))}).await.unwrap();
        let (_, _, cards) = crate::services::assistant_nyxagent::history_with_cards(
            db, &owner, &thread.id, 20, None, true,
        )
        .await
        .unwrap();
        assert_eq!(cards, expected);
        rows.delete_one(doc! {"_id":id}).await.unwrap();
    }
    for page in [chat, index, board] {
        crate::services::security_readiness_service::stop_test_replica(&page.state.db).await;
        page.state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn directory_visits_share_issuance_and_replace_rejected_credentials() {
    let page = Page::new().await;
    let read = || {
        operations::read(
            &page.state,
            page.person,
            serde_json::from_value(json!({"view":"mine"})).unwrap(),
        )
    };
    let (a, b, c) = tokio::join!(Box::pin(read()), Box::pin(read()), Box::pin(read()));
    a.unwrap();
    b.unwrap();
    c.unwrap();
    let requests = page.server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 3);
    assert!(
        requests
            .iter()
            .all(|r| r.headers["authorization"] == requests[0].headers["authorization"])
    );
    page.server.reset().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&page.server)
        .await;
    assert!(read().await.is_err());
    assert!(read().await.is_err());
    let rejected = page.server.received_requests().await.unwrap();
    assert!(rejected[0].headers["authorization"] == requests[0].headers["authorization"]);
    assert!(rejected[0].headers["authorization"] != rejected[1].headers["authorization"]);
    crate::services::security_readiness_service::stop_test_replica(&page.state.db).await;
    page.state.db.drop().await.unwrap();
}
