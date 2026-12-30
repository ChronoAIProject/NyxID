use super::super::{
    config,
    sync::tests::{flags_on, setup},
    worker::tests::{id, work},
};
use super::*;
use crate::{
    models::{assistant_conversation, assistant_message},
    services::{
        assistant_workspaces as pages, notification_service::automation, service_account_service,
        token_service,
    },
    test_utils::{test_auth_user, test_user},
};
use axum::{
    Json, Router,
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
};

const NOW: &str = "2026-12-20T00:00:00Z";
fn other(prefix: &str) -> String {
    format!("{prefix}_{:026}", 2)
}
fn ask(n: u32) -> Value {
    json!({"id":format!("ask_{n:026}"),"revision":2,"work_item_id":id("wrk"),
        "from":{"type":"agent","id":other("agt")},"to":{"type":"member","id":id("mem")},
        "state":"open","body":{"kind":"question","text":"Which colour?","choices":[]},"created_at":NOW})
}

#[derive(Default)]
struct Remote {
    owner: String,
    second: String,
    principal: String,
    runtime: String,
    local: String,
    asks: Mutex<Vec<Value>>,
    stopped: AtomicBool,
    left: AtomicBool,
    removed: AtomicBool,
    offline: AtomicBool,
    disconnected: AtomicBool,
    organization: AtomicBool,
    coordinator: AtomicBool,
    scopes: AtomicUsize,
    fail_first: AtomicBool,
    stall_first: AtomicBool,
    slow_places: AtomicBool,
    slow_members: AtomicBool,
    third: String,
}

async fn respond(State(s): State<Arc<Remote>>, r: Request) -> Response {
    let path = r.uri().path();
    let ws = id("wsp");
    let member = id("mem");
    let runtime = &s.runtime;
    let claims = r.headers()["authorization"]
        .to_str()
        .ok()
        .and_then(|h| h.split('.').nth(1))
        .and_then(|b| URL_SAFE_NO_PAD.decode(b).ok())
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .unwrap();
    let delegated = claims["purpose"] == "workspace_ask_notice";
    let person = claims["sub"].as_str().unwrap();
    let m = if person == s.owner {
        member.clone()
    } else {
        other("mem")
    };
    if delegated {
        assert!(person == s.owner || person == s.second || person == s.third);
        assert!(claims["sid"].is_null() && claims["delegated"] == true);
        assert!(r.headers().get("acting-as").is_none());
        assert_eq!(r.method(), "GET");
    }
    if (s.stall_first.load(SeqCst) && path.ends_with(&id("ask")))
        || (s.slow_members.load(SeqCst) && delegated && person != s.owner)
        || (s.slow_places.load(SeqCst)
            && (path.ends_with(&other("wsp")) || path.ends_with(&format!("wsp_{:026}", 3))))
    {
        tokio::time::sleep(Duration::from_secs(15)).await;
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if s.fail_first.load(SeqCst) && path.ends_with(&id("ask")) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let value = if path == "/v1/me" && delegated {
        let memberships = if s.left.load(SeqCst) {
            vec![]
        } else {
            vec![json!({"workspace_id":ws,"workspace_name":"Studio","member_id":m,"role":"member"})]
        };
        json!({"subject":person,"person_present":false,"memberships":memberships})
    } else if path == "/v1/me" {
        json!({"subject":s.principal,"person_present":false,"memberships":[],"runtimes":[runtime]})
    } else if path == format!("/v1/runtimes/{runtime}") {
        json!({"id":runtime,"principal":s.principal,"owner_subject":s.owner,"revision":1,"name":"Test",
            "state":"active","visibility":"public","delivery":{"type":"push","url":"https://example.test/events"},
            "created_at":NOW,"updated_at":NOW})
    } else if path.ends_with("/connections") {
        assert_eq!(r.headers()["acting-as"].to_str().unwrap(), runtime);
        let mut places = vec![ws];
        if s.slow_places.load(SeqCst) {
            places = vec![other("wsp"), format!("wsp_{:026}", 3), id("wsp")];
        }
        json!({"items":places.into_iter().map(|place|json!({"workspace_id":place,"runtime_id":runtime,"revision":1,"scopes":["agents_manage","work_perform","work_create"],
        "delivery_state":"healthy","acknowledged":"0000000000000000000","created_at":NOW})).collect::<Vec<_>>()})
    } else if path.ends_with("/members") {
        let mut people = vec![(&s.owner, member), (&s.second, other("mem"))];
        if s.slow_members.load(SeqCst) {
            people = vec![
                (&s.second, other("mem")),
                (&s.third, format!("mem_{:026}", 3)),
                (&s.owner, id("mem")),
            ];
        }
        let entries = people
            .into_iter()
            .map(|(user, id)| {
                json!({
                    "id":id,"revision":1,"subject":user,"display_name":"Same name","role":"member",
                    "effective_role":"member","active":true,"created_at":NOW
                })
            })
            .collect::<Vec<_>>();
        json!({"items":entries})
    } else if path.ends_with(&ws) {
        if s.disconnected.load(SeqCst) {
            return (
                StatusCode::FORBIDDEN,
                Json(
                    json!({"type":"about:blank","title":"Forbidden","status":403,
                "detail":"","code":"forbidden","request_id":"test"}),
                ),
            )
                .into_response();
        }
        let owner = if s.organization.load(SeqCst) {
            json!({"type":"organization","id":"org"})
        } else {
            json!({"type":"person","id":s.owner})
        };
        json!({"id":ws,"revision":1,"name":"Studio","owner":owner,
            "coordinator":s.coordinator.load(SeqCst).then(||id("agt")),
            "stopped":s.stopped.load(SeqCst).then(||json!({"at":NOW,"reason":"Maintenance"})),
            "state":"active","key_prefix":"T","escalation_contact":member,"spend_unit":"credit",
            "limits":{},"created_at":NOW,"updated_at":NOW})
    } else if path.contains("/agents/") {
        let local = path.ends_with(&id("agt"));
        json!({"id":if local{id("agt")}else{other("agt")},"runtime_id":if local{runtime.clone()}else{other("rtm")},
          "revision":1,"name":if local{"Coordinator"}else{"Other computer"},"external_id":s.local,"description":"",
          "owner":{"type":"member","id":member},"access":"workspace","enabled":true,
          "state":if s.removed.load(SeqCst){"archived"}else{"active"},
          "max_concurrent_runs":1,"active_runs":0,"capabilities":[],"skills":[],"created_at":NOW,"updated_at":NOW})
    } else if path.ends_with("/answer") {
        assert!(!delegated && person == s.owner);
        s.asks.lock().unwrap()[0]["state"] = json!("answered");
        json!({})
    } else {
        assert!(delegated);
        if s.offline.load(SeqCst) {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        if path.ends_with("/asks") {
            let q = r.uri().query().unwrap();
            assert!(q.contains(&format!("to_id={m}")) && q.contains("state=open"));
            let wide = q.contains("to_coordinator=true");
            s.scopes.fetch_or(if wide { 2 } else { 1 }, SeqCst);
            // Deliberately return the first person's results to both readers.
            json!({"items":s.asks.lock().unwrap().iter().filter(|a|a["work_item_id"].is_null()==wide).collect::<Vec<_>>()})
        } else if path.contains("/work-items/") {
            work()
        } else {
            s.asks
                .lock()
                .unwrap()
                .iter()
                .find(|a| path.ends_with(a["id"].as_str().unwrap()))
                .unwrap()
                .clone()
        }
    };
    Json(value).into_response()
}

struct Fixture {
    state: AppState,
    remote: Arc<Remote>,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    async fn new(asks: Vec<Value>) -> Self {
        let (mut state, owner, bot) = setup().await;
        state.shutdown = Default::default();
        let db = &state.db;
        flags_on(db).await;
        for key in [feed::FLAG_KEY, flags::WORKSPACES_FLAG_KEY] {
            db.collection::<Document>("feature_flag_overrides")
                .insert_one(doc! {"_id":key,
                "target_kind":"global","flag_key":key,"enabled":true,"created_at":DateTime::now(),
                "updated_at":DateTime::now(),"updated_by":"test"})
                .await
                .unwrap();
        }
        feed::ensure_indexes(db).await.unwrap();
        let second = Uuid::new_v4().to_string();
        db.collection(user::COLLECTION_NAME)
            .insert_one(test_user(&second, user::UserType::Person))
            .await
            .unwrap();
        let (sa, secret) = service_account_service::create_service_account(
            db,
            "Guild notices",
            None,
            "openid",
            &[],
            None,
            &owner,
        )
        .await
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let cfg = config::tests::service_config(sa.client_id, secret, url.parse().unwrap());
        let remote = Arc::new(Remote {
            owner,
            second,
            third: Uuid::new_v4().to_string(),
            principal: sa.id,
            runtime: cfg.runtime_id.clone(),
            local: bot.id,
            asks: Mutex::new(asks),
            ..Default::default()
        });
        state.guild = Some(Arc::new(cfg));
        state.workspaces = Some(pages::Config::for_test(&url));
        let app = Router::new().fallback(respond).with_state(remote.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            state,
            remote,
            server,
        }
    }
    async fn dir(&self) -> Directory {
        Directory::connect(&self.state).await.ok().unwrap()
    }
    async fn observe(&self) {
        Box::pin(tick(
            &self.state,
            &crate::handlers::nyxbot::chats::WorkspacePosts,
        ))
        .await
        .unwrap();
    }
    async fn list(&self, user: &str) -> Vec<feed::NotificationItem> {
        Box::pin(feed::list(
            &self.state,
            user,
            &feed::ListQuery {
                limit: 50,
                pending_only: true,
                include_workspace_asks: true,
                ..Default::default()
            },
        ))
        .await
        .unwrap()
        .items
    }
    fn queue(&self) -> mongodb::Collection<Document> {
        self.state.db.collection(COLLECTION)
    }
    async fn due(&self) {
        self.queue()
            .update_many(
                doc! {"chat_due":{"$type":"date"}},
                doc! {"$set":{"chat_due":DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
    }
    async fn messages(&self) -> Vec<Document> {
        self.state
            .db
            .collection::<Document>(assistant_message::COLLECTION_NAME)
            .find(doc! {})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap()
    }
    async fn local(&self) {
        let s = &self.remote;
        s.coordinator.store(true, SeqCst);
        // Make fallback distinguishable from the personally owned coordinator.
        self.state
            .db
            .collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&s.local},
                doc! {"$set":{"kind":"specialist","name":"atlas"}},
            )
            .await
            .unwrap();
        self.state.db.collection::<Document>(guild_share::COLLECTION_NAME).insert_one(doc!{
            "_id":"share","workspace_id":id("wsp"),"runtime_id":&s.runtime,"remote_id":id("agt"),
            "agent_id":&s.local,"user_id":&s.owner,"member_id":id("mem"),"desired":true,
            "observed_generation":1_i64,"generation":1_i64,"status":"active","may_be_live":true,
        }).await.unwrap();
    }
}

#[tokio::test]
async fn other_runtime_only_current_recipient_live_feed_push_and_page_answer() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let f = Fixture::new(vec![ask(1)]).await;
                let db = &f.state.db;
                let user = &f.remote.owner;
                let mut preferences =
                    crate::models::assistant_settings::NotificationPreferences::default();
                preferences.push.needs_decision = true;
                settings::update(
                    db,
                    user,
                    settings::Update {
                        notifications: Some(preferences),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
                tokio::join!(f.observe(), f.observe());
                f.observe().await;
                assert_eq!(f.remote.scopes.load(SeqCst), 3);
                assert_eq!(f.queue().count_documents(open_filter()).await.unwrap(), 1);
                let doc = f.queue().find_one(open_filter()).await.unwrap().unwrap();
                for absent in ["Which colour", "Studio", "Other computer", "Example"] {
                    assert!(!doc.to_string().contains(absent));
                }
                assert!(f.list(&f.remote.second).await.is_empty());
                let summary = feed::human_summary(&f.state, user, false, true)
                    .await
                    .unwrap();
                assert_eq!((summary.unread_count, summary.needs_decision_count), (1, 1));
                assert!(
                    feed::list(&f.state, user, &Default::default())
                        .await
                        .unwrap()
                        .items
                        .is_empty()
                );
                let items = f.list(user).await;
                assert_eq!(items.len(), 1);
                let row = &items[0];
                assert_eq!(row.kind, "needs_decision");
                assert_eq!(row.actor.name, "Other computer");
                assert!(row.preview.contains("Which colour") && row.title.contains("T-1"));
                assert!(row.url.ends_with(&format!(
                    "/assistant/workspaces?workspace={}&item={}&ask={}",
                    id("wsp"),
                    id("wrk"),
                    id("ask")
                )));
                let sent = AtomicUsize::new(0);
                feed::sweep_with(&f.state, |recipient, _, body, data| {
                    assert!(
                        recipient == *user
                            && body.contains("Which colour")
                            && data["deeplink"] == row.url
                    );
                    sent.fetch_add(1, SeqCst);
                    std::future::ready(Ok(automation::Outcome::Accepted))
                })
                .await
                .unwrap();
                assert_eq!(sent.load(SeqCst), 1);
                assert_eq!(
                    feed::mark_read(db, user, feed::ReadScope::Ids(vec![row.id.clone()]))
                        .await
                        .unwrap(),
                    1
                );
                assert_eq!(f.list(user).await.len(), 1);
                let mut auth = test_auth_user(user);
                auth.session_id = Some(
                    token_service::create_session(db, user, None, None)
                        .await
                        .unwrap()
                        .session_id
                        .parse()
                        .unwrap(),
                );
                let change =
                    serde_json::from_value(json!({"workspace":id("wsp"),"key":Uuid::new_v4(),
            "action":{"kind":"answer","ask":id("ask"),"text":"Blue"}}))
                    .unwrap();
                pages::operations::change(
                    &f.state,
                    pages::Person::authenticated(&auth).unwrap(),
                    change,
                )
                .await
                .unwrap();
                assert_eq!(f.queue().count_documents(open_filter()).await.unwrap(), 0);
                f.due().await;
                f.observe().await;
                assert!(f.messages().await.is_empty());
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn all_ask_kinds_change_recipient_cancel_expire_or_lose_access() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let mut asks = (1..=5).map(ask).collect::<Vec<_>>();
                asks[1]["body"] = json!({"kind":"review","run_id":id("run"),"round":1});
                asks[2]["body"] = json!({"kind":"routing"});
                asks[3]["body"] =
                    json!({"kind":"decision","reason":"attempts","options":["cancel"]});
                asks[4]["work_item_id"] = Value::Null;
                let f = Fixture::new(asks).await;
                let user = &f.remote.owner;
                f.observe().await;
                let items = f.list(user).await;
                assert_eq!(items.len(), 5);
                assert!(
                    items
                        .iter()
                        .any(|i| i.url.contains(&format!("workspace={}&ask=", id("wsp"))))
                );
                f.remote.offline.store(true, SeqCst);
                assert!(f.list(user).await.is_empty());
                assert_eq!(f.queue().count_documents(open_filter()).await.unwrap(), 5);
                f.remote.offline.store(false, SeqCst);
                {
                    let mut asks = f.remote.asks.lock().unwrap();
                    asks[0]["to"] = json!({"type":"member","id":other("mem")});
                    asks[1]["state"] = json!("canceled");
                    asks[2]["state"] = json!("answered");
                    asks[3]["escalates_at"] = json!("2000-01-01T00:00:00Z");
                }
                assert_eq!(f.list(user).await.len(), 1);
                f.remote.removed.store(true, SeqCst);
                assert!(f.list(user).await.is_empty());
                assert_eq!(f.queue().count_documents(open_filter()).await.unwrap(), 0);
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn membership_stop_disconnect_and_withdrawal_close_without_chat() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let f = Fixture::new(vec![]).await;
                let s = &f.remote;
                for (n, flag) in [&s.left, &s.stopped, &s.disconnected]
                    .into_iter()
                    .enumerate()
                {
                    *s.asks.lock().unwrap() = vec![ask(n as u32 + 1)];
                    f.observe().await;
                    assert_eq!(f.list(&s.owner).await.len(), 1);
                    flag.store(true, SeqCst);
                    assert!(f.list(&s.owner).await.is_empty());
                    flag.store(false, SeqCst);
                }
                f.local().await;
                let mut local = ask(4);
                local["from"]["id"] = json!(id("agt"));
                *s.asks.lock().unwrap() = vec![local];
                f.observe().await;
                assert_eq!(f.list(&s.owner).await.len(), 1);
                let shares = f
                    .state
                    .db
                    .collection::<Document>(guild_share::COLLECTION_NAME);
                shares
                    .update_one(doc! {"_id":"share"}, doc! {"$set":{"status":"retrying"}})
                    .await
                    .unwrap();
                assert!(f.list(&s.owner).await.is_empty());
                assert_eq!(f.queue().count_documents(open_filter()).await.unwrap(), 1);
                shares
                    .update_one(doc! {"_id":"share"}, doc! {"$set":{"status":"active"}})
                    .await
                    .unwrap();
                assert_eq!(f.list(&s.owner).await.len(), 1);
                shares
                    .update_one(doc! {"_id":"share"}, doc! {"$set":{"desired":false}})
                    .await
                    .unwrap();
                assert!(f.list(&s.owner).await.is_empty());
                assert!(f.messages().await.is_empty());
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[derive(Default)]
struct Posts(AtomicUsize);

#[async_trait::async_trait]
impl Transport for Posts {
    async fn destination(&self, _: &AppState, _: &str, _: &str) -> AppResult<Option<Destination>> {
        Ok(Some(Destination {
            chat: "dm".into(),
            binding: "bound".into(),
            language: NoticeLanguage::Traditional,
        }))
    }
    async fn send(&self, _: &AppState, post: Post<'_>) -> AppResult<()> {
        assert!(
            post.text.contains("10 個請求")
                && post.text.contains("已縮短")
                && post.text.contains("&ask=")
        );
        assert_eq!(post.destination.chat, "dm");
        self.0.fetch_add(1, SeqCst);
        Err(unavailable())
    }
}

#[tokio::test]
async fn ten_asks_restart_after_reservation_and_uncertain_post() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let f = Fixture::new(
                    (1..=10)
                        .map(|n| {
                            let mut row = ask(n);
                            row["body"]["text"] =
                                json!(format!("@everyone {}", "word ".repeat(60)));
                            row
                        })
                        .collect(),
                )
                .await;
                f.local().await;
                f.observe().await;
                assert!(f.messages().await.is_empty());
                // The first request becomes eligible before the rest.
                f.queue()
                    .update_one(
                        open_filter(),
                        doc! {"$set":{"chat_due":DateTime::from_millis(0)}},
                    )
                    .await
                    .unwrap();
                f.observe().await;
                assert!(f.messages().await.is_empty());
                f.due().await;
                let dir = f.dir().await;
                let rows: Vec<Row> = f
                    .state
                    .db
                    .collection(COLLECTION)
                    .find(open_filter())
                    .await
                    .unwrap()
                    .try_collect()
                    .await
                    .unwrap();
                assert_eq!(rows.len(), 10);
                let posts = Posts::default();
                chat::reserve(&f.state, &dir, &posts, &rows).await.unwrap();
                assert_eq!(f.messages().await.len(), 1);
                assert_eq!(posts.0.load(SeqCst), 0);
                let past = DateTime::from_chrono(Utc::now() - TimeDelta::minutes(12));
                f.queue()
                    .update_one(
                        doc! {"kind":"workspace_ask_chat"},
                        doc! {"$set":{"pending_at":past,"next_at":past}},
                    )
                    .await
                    .unwrap();
                let restarted = f.dir().await;
                for _ in 0..2 {
                    chat::sweep(&f.state, &restarted, &posts).await.unwrap();
                }
                assert_eq!(posts.0.load(SeqCst), 1);
                f.remote.asks.lock().unwrap().push(ask(11));
                f.observe().await;
                f.due().await;
                f.observe().await;
                let messages = f.messages().await;
                assert_eq!(messages.len(), 1);
                assert!(!messages[0].get_str("text").unwrap().contains("@everyone"));
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn organization_without_bot_and_personal_coordinator_without_allowed_chat_use_private_home() {
    registration::TEST_READY.scope((),Box::pin(async{
        for organization in [true,false]{
            let f=Fixture::new(vec![ask(1)]).await;
            if organization{f.remote.organization.store(true,SeqCst);}else{f.local().await;}
            f.observe().await;
            f.due().await;
            tokio::join!(f.observe(),f.observe());
            let messages=f.messages().await;
            assert_eq!(messages.len(),1);
            let message=&messages[0];
            assert_eq!(message.get_str("role").unwrap(),"event");
            assert_eq!(message.get_str("user_id").unwrap(),f.remote.owner);
            assert!(message.get_str("text").unwrap().contains("Which colour?"));
            assert_eq!(f.state.db.collection::<Document>(assistant_conversation::COLLECTION_NAME)
                .count_documents(doc!{"_id":message.get_str("conversation_id").unwrap(),"user_id":&f.remote.owner,
                    "channel":null,"active_turn":null,"agent_id":&f.remote.local}).await.unwrap(),1);
            f.state.db.drop().await.unwrap();
        }
    })).await;
}

#[tokio::test]
async fn switch_off_keeps_feed_and_flags_revoke_visibility() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let f = Fixture::new(vec![ask(1)]).await;
                let db = &f.state.db;
                let user = &f.remote.owner;
                assert!(settings::get(db, user).await.unwrap().workspace_ask_chat);
                f.observe().await;
                settings::update(
                    db,
                    user,
                    settings::Update {
                        workspace_ask_chat: Some(false),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
                // An older client updating only push must preserve the opt-out.
                let saved = settings::update(
                    db,
                    user,
                    settings::Update {
                        notifications: Some(Default::default()),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
                assert!(!saved.workspace_ask_chat);
                f.due().await;
                f.observe().await;
                assert_eq!(f.list(user).await.len(), 1);
                assert!(f.messages().await.is_empty());
                db.collection::<Document>("feature_flag_overrides")
                    .update_one(doc! {"_id":feed::FLAG_KEY}, doc! {"$set":{"enabled":false}})
                    .await
                    .unwrap();
                assert!(f.list(user).await.is_empty());
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[derive(Default)]
struct Capture {
    attempts: Mutex<Vec<(String, String)>>,
    refuse: AtomicBool,
}

#[async_trait::async_trait]
impl Transport for Capture {
    async fn destination(&self, _: &AppState, _: &str, _: &str) -> AppResult<Option<Destination>> {
        Ok(Some(Destination {
            chat: "dm".into(),
            binding: "bound".into(),
            language: NoticeLanguage::English,
        }))
    }
    async fn send(&self, _: &AppState, post: Post<'_>) -> AppResult<()> {
        self.attempts
            .lock()
            .unwrap()
            .push((post.occurrence.into(), post.text.into()));
        if self.refuse.load(SeqCst) {
            Err(AppError::RateLimitedWithRetry { retry_after: 5 })
        } else {
            Ok(())
        }
    }
}

impl Fixture {
    async fn open_rows(&self) -> Vec<Row> {
        self.state
            .db
            .collection(COLLECTION)
            .find(open_filter())
            .sort(doc! {"source.workspace_ask.ask":1})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap()
    }
    async fn reserved(posts: &Capture) -> Self {
        let mut second = ask(2);
        second["body"]["text"] = json!("Which size?");
        let f = Self::new(vec![ask(1), second]).await;
        f.local().await;
        f.observe().await;
        f.due().await;
        chat::reserve(&f.state, &f.dir().await, posts, &f.open_rows().await)
            .await
            .unwrap();
        assert_eq!(f.messages().await.len(), 1);
        f
    }
    async fn pending(&self) -> Option<Document> {
        self.queue()
            .find_one(doc! {"kind":"workspace_ask_chat","pending_at":{"$exists":true}})
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn notice_review_slow_workspace_does_not_block_another_persons_push() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let f = Fixture::new(vec![ask(1)]).await;
                f.observe().await;
                let other = &f.remote.second;
                let mut preferences =
                    crate::models::assistant_settings::NotificationPreferences::default();
                preferences.push.needs_decision = true;
                preferences.push.agent_update = true;
                for owner in [&f.remote.owner, other] {
                    settings::update(
                        &f.state.db,
                        owner,
                        settings::Update {
                            notifications: Some(preferences),
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap();
                }
                f.queue()
                    .update_many(open_filter(), doc! {"$set":{"push.state":"pending"}})
                    .await
                    .unwrap();
                let mut ordinary = f.open_rows().await.remove(0);
                let thread = Uuid::new_v4().to_string();
                f.state
                    .db
                    .collection::<Document>(assistant_conversation::COLLECTION_NAME)
                    .insert_one(doc! {"_id":&thread,"user_id":other,"title":"Personal"})
                    .await
                    .unwrap();
                ordinary.id = Uuid::new_v4().to_string();
                ordinary.user_id = other.clone();
                ordinary.source = NotificationSource {
                    id: thread.clone(),
                    conversation_id: Some(thread),
                    ..Default::default()
                };
                ordinary.kind =
                    crate::models::assistant_notification::NotificationKind::AgentUpdate;
                ordinary.push.as_mut().unwrap().kind = Some(ordinary.kind);
                ordinary.source_key = feed::source_key(&ordinary.source);
                ordinary.created_at += TimeDelta::seconds(1);
                f.state
                    .db
                    .collection(crate::models::assistant_notification::COLLECTION_NAME)
                    .insert_one(ordinary)
                    .await
                    .unwrap();
                f.remote.stall_first.store(true, SeqCst);
                let sent = AtomicBool::new(false);
                let send = feed::sweep_with(&f.state, |recipient, _, _, _| {
                    if recipient == *other {
                        sent.store(true, SeqCst);
                    }
                    std::future::ready(Ok(automation::Outcome::Accepted))
                });
                let _ = tokio::time::timeout(Duration::from_secs(2), Box::pin(send)).await;
                assert!(
                    sent.load(SeqCst),
                    "ordinary push blocked by an unrelated stalled ask"
                );
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn notice_review_new_revision_survives_stale_close_and_reopens() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let f = Fixture::new(vec![ask(1)]).await;
                f.observe().await;
                let old = f.open_rows().await;
                let dir = f.dir().await;
                let change = |rev| {
                    let mut asks = f.remote.asks.lock().unwrap();
                    asks[0]["revision"] = json!(rev);
                    asks[0]["body"]["text"] = json!(format!("Edited {rev}"));
                };
                change(3);
                assert!(
                    f.list(&f.remote.owner)
                        .await
                        .iter()
                        .all(|v| !v.preview.contains("colour"))
                );
                discovery::scan(&f.state, &dir).await.unwrap();
                let items = f.list(&f.remote.owner).await;
                assert_eq!(items.len(), 1, "closed older receipt hid the edit");
                assert!(items[0].preview.contains("Edited 3") && !items[0].read);
                change(4);
                discovery::scan(&f.state, &dir).await.unwrap();
                join(&f.state, &dir, &old).await.unwrap();
                let live = f.list(&f.remote.owner).await;
                assert_eq!(live.len(), 1);
                assert!(live[0].preview.contains("Edited 4"));
                change(3);
                discovery::scan(&f.state, &dir).await.unwrap();
                assert!(f.list(&f.remote.owner).await.is_empty());
                change(4);
                assert_eq!(f.list(&f.remote.owner).await.len(), 1);
                assert_eq!(f.open_rows().await.len(), 1);
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

async fn interrupted_page(places: bool) {
    let f = Fixture::new(vec![ask(1)]).await;
    f.state
        .db
        .collection(user::COLLECTION_NAME)
        .insert_one(test_user(&f.remote.third, user::UserType::Person))
        .await
        .unwrap();
    if places {
        f.remote.slow_places.store(true, SeqCst);
    } else {
        f.remote.slow_members.store(true, SeqCst);
    }
    for _ in 0..2 {
        let dir = f.dir().await;
        let _ = tokio::time::timeout(
            Duration::from_secs(1),
            Box::pin(discovery::scan(&f.state, &dir)),
        )
        .await;
    }
    assert_eq!(
        f.open_rows().await.len(),
        1,
        "the third entry never ran after cancellation"
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn notice_review_unfinished_connections_resume_inside_page() {
    registration::TEST_READY
        .scope((), Box::pin(interrupted_page(true)))
        .await;
}

#[tokio::test]
async fn notice_review_unfinished_members_resume_inside_page() {
    registration::TEST_READY
        .scope((), Box::pin(interrupted_page(false)))
        .await;
}

#[tokio::test]
async fn notice_review_one_unavailable_ask_does_not_delay_healthy_chat() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let mut second = ask(2);
                second["body"]["text"] = json!("Which size?");
                let f = Fixture::new(vec![ask(1), second]).await;
                f.observe().await;
                f.due().await;
                f.remote.fail_first.store(true, SeqCst);
                let _ = chat::sweep(&f.state, &f.dir().await, &Capture::default()).await;
                let messages = f.messages().await;
                assert_eq!(messages.len(), 1);
                let text = messages[0].get_str("text").unwrap();
                assert!(text.contains("Which size?") && !text.contains("2 requests"));
                assert_eq!(
                    f.queue()
                        .count_documents(doc! {"chat_due":{"$type":"date"}})
                        .await
                        .unwrap(),
                    1
                );
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn notice_review_restart_rechecks_both_positions_in_a_group() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                for closed in [0, 1] {
                    let posts = Capture::default();
                    let f = Fixture::reserved(&posts).await;
                    f.remote.asks.lock().unwrap()[closed]["state"] = json!("answered");
                    let dir = f.dir().await;
                    chat::sweep(&f.state, &dir, &posts).await.unwrap();
                    chat::sweep(&f.state, &dir, &posts).await.unwrap();
                    {
                        let calls = posts.attempts.lock().unwrap();
                        assert_eq!(calls.len(), 1);
                        assert!(!calls[0].1.contains("2 requests"));
                        assert!(calls[0].1.contains(if closed == 0 {
                            "Which size?"
                        } else {
                            "Which colour?"
                        }));
                    }
                    assert_eq!(f.messages().await.len(), 1);
                    f.state.db.drop().await.unwrap();
                }
            }),
        )
        .await;
}

#[tokio::test]
async fn notice_review_slow_recovery_yields_to_new_chat_and_backs_off() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let posts = Capture::default();
                let f = Fixture::reserved(&posts).await;
                let mut another = ask(3);
                another["to"]["id"] = json!(other("mem"));
                f.remote.asks.lock().unwrap().push(another);
                let dir = f.dir().await;
                discovery::scan(&f.state, &dir).await.unwrap();
                f.due().await;
                f.remote.stall_first.store(true, SeqCst);
                let _ = tokio::time::timeout(
                    Duration::from_secs(2),
                    Box::pin(chat::sweep(&f.state, &dir, &posts)),
                )
                .await;
                assert!(
                    f.messages()
                        .await
                        .iter()
                        .any(|m| m.get_str("user_id").unwrap() == f.remote.second)
                );
                assert!(
                    *f.pending()
                        .await
                        .unwrap()
                        .get_datetime("pending_at")
                        .unwrap()
                        > DateTime::now()
                );
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn notice_review_confirmed_refusal_backs_off_same_occurrence() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let posts = Capture::default();
                let f = Fixture::reserved(&posts).await;
                posts.refuse.store(true, SeqCst);
                let dir = f.dir().await;
                let mut previous = 0;
                for _ in 0..2 {
                    let now = Utc::now();
                    let _ = chat::sweep(&f.state, &dir, &posts).await;
                    let pending = f
                        .pending()
                        .await
                        .expect("retryable refusal lost the delivery");
                    let delay = (pending.get_datetime("pending_at").unwrap().to_chrono() - now)
                        .num_seconds();
                    assert!(delay >= 5 && delay > previous);
                    previous = delay;
                    let _ = chat::sweep(&f.state, &dir, &posts).await;
                    f.queue()
                        .update_one(
                            doc! {"kind":"workspace_ask_chat"},
                            doc! {"$set":{"pending_at":DateTime::from_millis(0)}},
                        )
                        .await
                        .unwrap();
                }
                posts.refuse.store(false, SeqCst);
                chat::sweep(&f.state, &dir, &posts).await.unwrap();
                assert!(f.pending().await.is_none());
                let calls = posts.attempts.lock().unwrap().clone();
                assert_eq!(calls.len(), 3);
                assert!(calls.iter().all(|c| c == &calls[0]));
                assert_eq!(f.messages().await.len(), 1);
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn notice_review_private_event_exposes_structured_request_and_legacy_text() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let f = Fixture::reserved(&Capture::default()).await;
                let message: assistant_message::AssistantMessage =
                    bson::from_document(f.messages().await.remove(0)).unwrap();
                let response = crate::handlers::assistant_nyxagent::MessageResponse::from(message);
                let json = serde_json::to_value(response).unwrap();
                assert!(json["text"].as_str().unwrap().contains("Which colour?"));
                let notice = &json["turn_metadata"]["workspace_ask"];
                assert_eq!(notice["workspace"], id("wsp"));
                assert_eq!(notice["ask"], id("ask"));
                assert_eq!(notice["item"], id("wrk"));
                assert_eq!(notice["count"], 2);
                assert_eq!(notice["kind"], "question");
                assert_eq!(notice["question"], "Which colour?");
                assert_eq!(notice["sender"], "Other computer");
                assert!(notice["title"].as_str().unwrap().contains("Studio"));
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn notice_review_fallback_speakers_use_workspace_terms() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let mut system = ask(1);
                system["from"] = json!({"type":"system"});
                let mut member = ask(2);
                member["from"] = json!({"type":"member","id":format!("mem_{:026}",3)});
                let f = Fixture::new(vec![system, member]).await;
                f.observe().await;
                let list = f.list(&f.remote.owner).await;
                assert_eq!(list.len(), 2);
                for role in ["The workspace", "A workspace member"] {
                    assert!(list.iter().any(|v| v.actor.name == role));
                }
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}
