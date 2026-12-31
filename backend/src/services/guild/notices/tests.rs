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
    extra: Mutex<BTreeMap<String, Vec<Value>>>,
    late_page: AtomicBool,
    stall_pair: AtomicBool,
    started: tokio::sync::Notify,
    fail_second: AtomicBool,
    workspace_ms: AtomicUsize,
    question_ms: AtomicUsize,
    preview_tokens: Mutex<BTreeMap<String, usize>>,
    active_reads: AtomicUsize,
    peak_reads: AtomicUsize,
}

async fn respond(State(s): State<Arc<Remote>>, r: Request) -> Response {
    let path = r.uri().path();
    let mut places = vec![id("wsp")];
    places.extend(s.extra.lock().unwrap().keys().cloned());
    let ws = places
        .iter()
        .find(|ws| path.contains(ws.as_str()))
        .cloned()
        .unwrap_or_else(|| id("wsp"));
    let delay = if ws != id("wsp") {
        0
    } else if path.ends_with(&ws) {
        s.workspace_ms.load(SeqCst)
    } else if path.contains("/asks/") {
        s.question_ms.load(SeqCst)
    } else {
        0
    };
    if delay > 0 {
        let active = s.active_reads.fetch_add(1, SeqCst) + 1;
        s.peak_reads.fetch_max(active, SeqCst);
        tokio::time::sleep(Duration::from_millis(delay as u64)).await;
        s.active_reads.fetch_sub(1, SeqCst);
    }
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
    if delegated && path.contains("/asks/") {
        let jti = claims["jti"].as_str().unwrap().to_owned();
        *s.preview_tokens.lock().unwrap().entry(jti).or_default() += 1;
        if claims["exp"].as_i64().unwrap() <= Utc::now().timestamp() {
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }
    let person = claims["sub"].as_str().unwrap();
    let m = if person == s.owner {
        member.clone()
    } else if person == s.third {
        format!("mem_{:026}", 3)
    } else {
        other("mem")
    };
    if delegated {
        assert!(person == s.owner || person == s.second || person == s.third);
        assert!(claims["sid"].is_null() && claims["delegated"] == true);
        assert!(r.headers().get("acting-as").is_none());
        assert_eq!(r.method(), "GET");
    }
    if s.stall_pair.load(SeqCst) && delegated && person != s.third {
        s.started.notify_one();
        tokio::time::sleep(Duration::from_secs(15)).await;
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if (s.stall_first.load(SeqCst) && path.ends_with(&id("ask")))
        || (s.slow_members.load(SeqCst) && delegated && person != s.owner)
        || (s.slow_places.load(SeqCst)
            && (path.ends_with(&other("wsp")) || path.ends_with(&format!("wsp_{:026}", 3))))
    {
        tokio::time::sleep(Duration::from_secs(15)).await;
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if (s.fail_first.load(SeqCst) && path.ends_with(&id("ask")))
        || (s.fail_second.load(SeqCst) && path.ends_with(&other("ask")))
    {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let value = if path == "/v1/me" && delegated {
        let memberships = if s.left.load(SeqCst) {
            vec![]
        } else {
            places.iter().map(|ws|json!({"workspace_id":ws,"workspace_name":"Studio","member_id":m,"role":"member"})).collect()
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
        if s.late_page.load(SeqCst) {
            places.rotate_left(1);
        }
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
        if s.late_page.load(SeqCst) {
            people.push((&s.third, format!("mem_{:026}", 3)));
        }
        if s.late_page.load(SeqCst) && ws != id("wsp") {
            people.clear();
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
        let asks = if ws == id("wsp") {
            s.asks.lock().unwrap().clone()
        } else {
            s.extra.lock().unwrap()[&ws].clone()
        };
        if path.ends_with("/asks") {
            let q = r.uri().query().unwrap();
            assert!(q.contains(&format!("to_id={m}")) && q.contains("state=open"));
            let wide = q.contains("to_coordinator=true");
            s.scopes.fetch_or(if wide { 2 } else { 1 }, SeqCst);
            // Deliberately return the first person's results to both readers.
            json!({"items":asks.iter().filter(|a|a["work_item_id"].is_null()==wide).collect::<Vec<_>>()})
        } else if path.contains("/work-items/") {
            work()
        } else {
            asks.iter()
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
                let hidden = f.list(user).await;
                assert_eq!(hidden.len(), 5);
                assert!(
                    hidden
                        .iter()
                        .all(|item| item.preview == "Workspace details unavailable")
                );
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
                assert_eq!(
                    f.list(&s.owner).await[0].preview,
                    "Workspace details unavailable"
                );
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
    async fn send(&self, state: &AppState, post: Post<'_>) -> AppResult<()> {
        assert!(
            post.text.contains("10 個請求")
                && post.text.contains("已縮短")
                && post.text.contains("&ask=")
        );
        assert_eq!(post.destination.chat, "dm");
        self.0.fetch_add(1, SeqCst);
        use crate::services::channel_text_delivery as journal;
        let plan = journal::begin(
            &state.db,
            post.occurrence,
            post.user,
            post.occurrence,
            "notice",
            1,
        )
        .await?;
        journal::claim(&state.db, &plan, 0).await?;
        Err(journal::unconfirmed())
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
                chat::reserve(&f.state, &dir, &posts, &rows, check_deadline())
                    .await
                    .unwrap();
                assert!(f.messages().await.is_empty());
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
                chat::sweep(&f.state, &restarted, &posts).await.unwrap();
                assert_eq!(
                    f.queue()
                        .count_documents(doc! {"chat_tries":1,"chat_due":{"$gt":DateTime::now()}})
                        .await
                        .unwrap(),
                    10
                );
                f.due().await;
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
    retry_secs: AtomicUsize,
    slow_send: AtomicBool,
    completed: AtomicBool,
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
        if self.slow_send.load(SeqCst) {
            // The token took five seconds. The platform then needs four
            // more seconds after crossing the actual message boundary.
            tokio::time::sleep(Duration::from_secs(5)).await;
            crate::services::channel_platform::mark_provider_attempt().await?;
            tokio::time::sleep(Duration::from_secs(4)).await;
            self.completed.store(true, SeqCst);
        }
        if self.refuse.load(SeqCst) {
            Err(AppError::RateLimitedWithRetry {
                retry_after: self.retry_secs.load(SeqCst).max(5) as u64,
            })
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
    async fn pair() -> Self {
        let mut second = ask(2);
        second["body"]["text"] = json!("Which size?");
        let f = Self::new(vec![ask(1), second]).await;
        f.local().await;
        f.observe().await;
        f.due().await;
        f
    }
    async fn reserved(posts: &Capture) -> Self {
        let f = Self::pair().await;
        chat::reserve(
            &f.state,
            &f.dir().await,
            posts,
            &f.open_rows().await,
            check_deadline(),
        )
        .await
        .unwrap();
        assert!(f.messages().await.is_empty());
        f.retry_now().await;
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
                join(&f.state, &dir, &old, 1).await.unwrap();
                let live = f.list(&f.remote.owner).await;
                assert_eq!(live.len(), 1);
                assert!(live[0].preview.contains("Edited 4"));
                change(3);
                discovery::scan(&f.state, &dir).await.unwrap();
                assert_eq!(
                    f.list(&f.remote.owner).await[0].preview,
                    "Workspace details unavailable"
                );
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
                    assert!(posts.attempts.lock().unwrap().is_empty());
                    f.due().await;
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
                assert!(f.pending().await.is_none());
                assert_eq!(
                    f.queue()
                        .count_documents(doc! {"chat_tries":1,"chat_due":{"$gt":DateTime::now()}})
                        .await
                        .unwrap(),
                    2
                );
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
                let f = Fixture::pair().await;
                let posts = Capture::default();
                let a = chat::reserve(
                    &f.state,
                    &f.dir().await,
                    &posts,
                    &f.open_rows().await,
                    check_deadline(),
                )
                .await
                .unwrap()
                .unwrap();
                a.deliver(&f.state, &posts, check_deadline()).await.unwrap();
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

fn check_deadline() -> tokio::time::Instant {
    tokio::time::Instant::now() + Duration::from_secs(16)
}

fn remote_question(n: u32, second: bool) -> Value {
    let mut question = ask(n);
    question["work_item_id"] = Value::Null;
    question["body"]["text"] = json!(format!("Request {n}?"));
    if second {
        question["to"]["id"] = json!(other("mem"));
    }
    question
}

impl Fixture {
    fn place(&self, n: u32, questions: Vec<Value>) {
        self.remote
            .extra
            .lock()
            .unwrap()
            .insert(format!("wsp_{n:026}"), questions);
    }

    async fn retry_now(&self) {
        self.queue()
            .update_many(
                doc! {"kind":"workspace_ask_chat","pending_at":{"$exists":true}},
                doc! {"$set":{"pending_at":DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn notice_round3_slow_question_does_not_block_healthy_sibling_or_next_workspace() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let f = Fixture::new(vec![ask(1), remote_question(2, false)]).await;
                f.place(2, vec![remote_question(3, false)]);
                let dir = f.dir().await;
                discovery::scan(&f.state, &dir).await.unwrap();
                f.due().await;
                f.remote.stall_first.store(true, SeqCst);
                let posts = Capture::default();
                tokio::time::timeout(
                    Duration::from_secs(6),
                    Box::pin(chat::sweep(&f.state, &dir, &posts)),
                )
                .await
                .expect("one unresponsive question exhausted the reservation budget")
                .unwrap();
                let messages = f.messages().await;
                assert_eq!(messages.len(), 2);
                for n in [2, 3] {
                    assert!(messages.iter().any(|m| {
                        m.get_str("text")
                            .unwrap()
                            .contains(&format!("Request {n}?"))
                    }));
                }
                assert_eq!(
                    f.queue()
                        .count_documents(doc! {"chat_due":{"$gt":DateTime::now()}})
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
async fn notice_round3_interrupted_late_workspace_retries_its_first_members() {
    registration::TEST_READY.scope((),Box::pin(async {
        let f=Fixture::new(vec![remote_question(1,false),remote_question(2,true)]).await;
        f.state.db.collection(user::COLLECTION_NAME)
            .insert_one(test_user(&f.remote.third, user::UserType::Person)).await.unwrap();
        f.place(2,vec![]);
        f.place(3,vec![]);
        f.remote.late_page.store(true,SeqCst);
        f.remote.stall_pair.store(true,SeqCst);
        let dir=f.dir().await;
        // Let A and B finish, then cancel C once its first member read starts.
        tokio::select! {
            done=Box::pin(discovery::scan(&f.state,&dir)) => panic!("unexpected completion {done:?}"),
            _=f.remote.started.notified()=>{}
        }
        f.remote.stall_pair.store(false,SeqCst);
        discovery::scan(&f.state,&dir).await.unwrap();
        assert_eq!(f.open_rows().await.len(),2);
        f.state.db.drop().await.unwrap();
    })).await;
}

#[tokio::test]
async fn notice_round3_ready_workspace_push_leaves_while_same_person_waits() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let f = Fixture::new(vec![ask(1)]).await;
                f.place(2, vec![remote_question(2, false)]);
                let mut prefs =
                    crate::models::assistant_settings::NotificationPreferences::default();
                prefs.push.needs_decision = true;
                settings::update(
                    &f.state.db,
                    &f.remote.owner,
                    settings::Update {
                        notifications: Some(prefs),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
                discovery::scan(&f.state, &f.dir().await).await.unwrap();
                assert_eq!(f.open_rows().await.len(), 2);
                f.remote.stall_first.store(true, SeqCst);
                let sent = AtomicUsize::new(0);
                let send = feed::sweep_with(&f.state, |user, _, body, data| {
                    assert_eq!(user, f.remote.owner);
                    assert!(body.contains("Request 2?"));
                    assert!(data["deeplink"].contains(&other("wsp")));
                    sent.fetch_add(1, SeqCst);
                    std::future::ready(Ok(automation::Outcome::Accepted))
                });
                let _ = tokio::time::timeout(Duration::from_secs(3), Box::pin(send)).await;
                assert_eq!(sent.load(SeqCst), 1);
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn notice_round3_recovery_keeps_unavailable_question_after_other_is_sent() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let posts = Capture::default();
                let f = Fixture::pair().await;
                let dir = f.dir().await;
                posts.refuse.store(true, SeqCst);
                chat::sweep(&f.state, &dir, &posts).await.unwrap();
                posts.refuse.store(false, SeqCst);
                f.advance_chat().await;
                f.remote.fail_first.store(true, SeqCst);
                chat::sweep(&f.state, &dir, &posts).await.unwrap();
                assert_eq!(
                    f.queue()
                        .count_documents(doc! {"chat_tries":2,"chat_due":{"$gt":DateTime::now()}})
                        .await
                        .unwrap(),
                    1
                );
                f.remote.fail_first.store(false, SeqCst);
                chat::sweep(&f.state, &dir, &posts).await.unwrap();
                assert_eq!(posts.attempts.lock().unwrap().len(), 2);
                f.advance_chat().await;
                chat::sweep(&f.state, &f.dir().await, &posts).await.unwrap();
                chat::sweep(&f.state, &dir, &posts).await.unwrap();
                let attempts = posts.attempts.lock().unwrap().clone();
                assert_eq!(attempts.len(), 3);
                assert_ne!(attempts[0].0, attempts[1].0);
                assert_ne!(attempts[1].0, attempts[2].0);
                assert!(
                    attempts[1].1.contains("Which size?") && !attempts[1].1.contains("2 requests")
                );
                assert!(
                    attempts[2].1.contains("Which colour?")
                        && !attempts[2].1.contains("2 requests")
                );
                assert_eq!(f.messages().await.len(), 2);
                assert!(f.pending().await.is_none());
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn notice_round3_retry_delay_bounds_and_retention_follow_each_deadline() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let posts = Capture::default();
                let f = Fixture::pair().await;
                let dir = f.dir().await;
                posts.refuse.store(true, SeqCst);
                for seconds in [30, 60, 120, 240, 480, 960, 960, 46800, 46800] {
                    if seconds == 46800 {
                        posts.retry_secs.store(46800, SeqCst);
                    }
                    let before = DateTime::now().timestamp_millis();
                    chat::sweep(&f.state, &dir, &posts).await.unwrap();
                    let after = DateTime::now().timestamp_millis();
                    assert!(f.pending().await.is_none());
                    assert!(f.messages().await.is_empty());
                    let p = f.queue().find_one(open_filter()).await.unwrap().unwrap();
                    let at = p.get_datetime("chat_due").unwrap().timestamp_millis();
                    assert!((before + seconds * 1000..=after + seconds * 1000).contains(&at));
                    assert!(
                        p.get_datetime("expires_at").unwrap().timestamp_millis() >= at + 86400000
                    );
                    let calls = posts.attempts.lock().unwrap().len();
                    chat::sweep(&f.state, &dir, &posts).await.unwrap();
                    assert_eq!(posts.attempts.lock().unwrap().len(), calls);
                    f.due().await;
                }
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn notice_round3_mixed_passes_reach_both_people_and_recover_all_workspaces() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let posts = Capture::default();
                let f = Fixture::new(vec![remote_question(3, false)]).await;
                f.local().await;
                for (place, question, second) in
                    [(2, 4, true), (3, 1, false), (4, 2, true), (5, 5, false)]
                {
                    f.place(place, vec![remote_question(question, second)]);
                }
                tick(&f.state, &posts).await.unwrap();
                assert_eq!(f.open_rows().await.len(), 5);
                f.due().await;
                f.remote.stall_first.store(true, SeqCst);
                f.remote.fail_second.store(true, SeqCst);
                posts.refuse.store(true, SeqCst);
                // Refresh can still be waiting on the stalled source when chat finishes.
                let mut pass = Box::pin(tick(&f.state, &posts));
                let result = tokio::time::timeout(Duration::from_secs(6), &mut pass).await;
                let messages = f.messages().await;
                assert_eq!(messages.len(), 2);
                assert_eq!(posts.attempts.lock().unwrap().len(), 1);
                assert!(f.pending().await.is_none());
                for n in 4..=5 {
                    assert!(messages.iter().any(|m| {
                        m.get_str("text")
                            .unwrap()
                            .contains(&format!("Request {n}?"))
                    }));
                }
                match result {
                    Ok(done) => done.unwrap(),
                    Err(_) => pass.await.unwrap(),
                }
                f.remote.stall_first.store(false, SeqCst);
                f.remote.fail_second.store(false, SeqCst);
                posts.refuse.store(false, SeqCst);
                f.retry_now().await;
                f.due().await;
                for _ in 0..2 {
                    tick(&f.state, &posts).await.unwrap();
                }
                let messages = f.messages().await;
                assert_eq!(messages.len(), 5);
                for n in 1..=5 {
                    let owner = if matches!(n, 2 | 4) {
                        &f.remote.second
                    } else {
                        &f.remote.owner
                    };
                    assert_eq!(
                        messages
                            .iter()
                            .filter(|m| m.get_str("user_id").unwrap() == owner
                                && m.get_str("text")
                                    .unwrap()
                                    .contains(&format!("Request {n}?")))
                            .count(),
                        1
                    );
                }
                let calls = posts.attempts.lock().unwrap().clone();
                assert_eq!(calls.len(), 2);
                assert_ne!(calls[0].0, calls[1].0);
                assert_eq!(calls[0].1, calls[1].1);
                assert!(calls[1].1.contains("Request 3?"));
                assert!(f.pending().await.is_none());
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn notice_round3_recovery_never_splits_a_possibly_sent_group() {
    use crate::services::channel_text_delivery as journal;
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let posts = Capture::default();
                let f = Fixture::reserved(&posts).await;
                let gate = f.pending().await.unwrap();
                let occurrence = gate.get_str("occurrence").unwrap();
                let plan = journal::begin(
                    &f.state.db,
                    "partial",
                    &f.remote.owner,
                    occurrence,
                    "original",
                    2,
                )
                .await
                .unwrap();
                assert!(matches!(
                    journal::claim(&f.state.db, &plan, 0).await.unwrap(),
                    journal::PartClaim::Send(_)
                ));
                // The server dies before the first part has a receipt, then a source fails.
                f.remote.fail_first.store(true, SeqCst);
                let dir = f.dir().await;
                chat::sweep(&f.state, &dir, &posts).await.unwrap();
                f.remote.fail_first.store(false, SeqCst);
                f.retry_now().await;
                chat::sweep(&f.state, &dir, &posts).await.unwrap();
                assert!(posts.attempts.lock().unwrap().is_empty());
                assert!(f.pending().await.is_none());
                assert_eq!(f.messages().await.len(), 1);
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

impl Fixture {
    async fn enable_push_and_scan(&self) {
        let mut prefs = crate::models::assistant_settings::NotificationPreferences::default();
        prefs.push.needs_decision = true;
        settings::update(
            &self.state.db,
            &self.remote.owner,
            settings::Update {
                notifications: Some(prefs),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        discovery::scan(&self.state, &self.dir().await)
            .await
            .unwrap();
    }

    async fn advance_chat(&self) {
        self.due().await;
        self.retry_now().await;
        self.queue()
            .update_many(
                doc! {"kind":"workspace_ask_chat"},
                doc! {"$set":{"next_at":DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
    }

    async fn ready_pair() -> Self {
        let f = Self::new(vec![remote_question(1, false), remote_question(2, false)]).await;
        f.local().await;
        discovery::scan(&f.state, &f.dir().await).await.unwrap();
        f.due().await;
        f
    }
}

#[tokio::test]
async fn notice_round4_full_group_keeps_finished_questions_at_deadline() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let f = Fixture::new(vec![]).await;
                let dir = f.dir().await;
                let mut all = Vec::new();
                for page in (1..=64).collect::<Vec<_>>().chunks(24) {
                    let questions = page
                        .iter()
                        .map(|n| remote_question(*n, false))
                        .collect::<Vec<_>>();
                    all.extend(questions.clone());
                    *f.remote.asks.lock().unwrap() = questions;
                    discovery::scan(&f.state, &dir).await.unwrap();
                }
                *f.remote.asks.lock().unwrap() = all;
                f.due().await;
                assert_eq!(f.open_rows().await.len(), 64);
                f.remote.workspace_ms.store(8000, SeqCst);
                f.remote.question_ms.store(1600, SeqCst);
                let posts = Capture::default();
                chat::sweep(&f.state, &dir, &posts).await.unwrap();
                let messages = f.messages().await;
                assert_eq!(messages.len(), 1, "all eight batches were discarded");
                let count = messages[0]
                    .get_document("turn_metadata")
                    .unwrap()
                    .get_document("workspace_ask")
                    .unwrap()
                    .get_i64("count")
                    .unwrap();
                assert!((1..64).contains(&count));
                assert_eq!(
                    f.queue()
                        .count_documents(
                            doc! {"chat_due":{"$gt":DateTime::now()},"chat_tries":null}
                        )
                        .await
                        .unwrap(),
                    (64 - count) as u64
                );
                f.advance_chat().await;
                chat::sweep(&f.state, &dir, &posts).await.unwrap();
                assert_eq!(f.messages().await.len(), 2);
                assert_eq!(
                    f.queue()
                        .count_documents(doc! {"chat_due":{"$exists":true}})
                        .await
                        .unwrap(),
                    0
                );
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn notice_round4_refused_pair_with_persistent_503_does_not_block_new_question() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let f = Fixture::ready_pair().await;
                let dir = f.dir().await;
                let posts = Capture::default();
                posts.refuse.store(true, SeqCst);
                chat::sweep(&f.state, &dir, &posts).await.unwrap();
                posts.refuse.store(false, SeqCst);
                f.remote.fail_first.store(true, SeqCst);
                f.due().await;
                chat::sweep(&f.state, &dir, &posts).await.unwrap();
                f.remote
                    .asks
                    .lock()
                    .unwrap()
                    .push(remote_question(3, false));
                discovery::scan(&f.state, &dir).await.unwrap();
                f.due().await;
                chat::sweep(&f.state, &dir, &posts).await.unwrap();
                assert_eq!(posts.attempts.lock().unwrap().len(), 2);
                f.advance_chat().await;
                chat::sweep(&f.state, &dir, &posts).await.unwrap();
                let tries = posts.attempts.lock().unwrap().clone();
                assert_eq!(tries.len(), 3, "C blocked after the ten-minute gate");
                assert!(tries[0].1.contains("2 requests"));
                assert!(tries[1].1.contains("Request 2?") && tries[2].1.contains("Request 3?"));
                assert_ne!(tries[0].0, tries[1].0);
                assert_eq!(f.messages().await.len(), 2);
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn notice_round4_twenty_four_half_second_previews_release_individually() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let f = Fixture::new((1..=24).map(|n| remote_question(n, false)).collect()).await;
                f.enable_push_and_scan().await;
                f.remote.question_ms.store(500, SeqCst);
                let start = tokio::time::Instant::now();
                let times = Mutex::new(Vec::new());
                feed::sweep_with(&f.state, |user, _, body, _| {
                    assert_eq!(user, f.remote.owner);
                    assert!(body.contains("Request "));
                    times.lock().unwrap().push(start.elapsed());
                    std::future::ready(Ok(automation::Outcome::Accepted))
                })
                .await
                .unwrap();
                let times = times.into_inner().unwrap();
                assert_eq!(times.len(), 1, "the source budget allows one push");
                assert!(times[0] < Duration::from_secs(2));
                assert_eq!(
                    f.queue()
                        .count_documents(doc! {"push.code":"source_rate"})
                        .await
                        .unwrap(),
                    23
                );
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn notice_round4_alternating_availability_has_twelve_tries_and_no_successors() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let f = Fixture::ready_pair().await;
                let dir = f.dir().await;
                let posts = Capture::default();
                posts.refuse.store(true, SeqCst);
                for n in 0..65 {
                    f.remote.fail_first.store(n % 2 == 1, SeqCst);
                    f.advance_chat().await;
                    chat::sweep(&f.state, &dir, &posts).await.unwrap();
                    assert_eq!(
                        f.queue()
                            .count_documents(doc! {"kind":"workspace_ask_chat"})
                            .await
                            .unwrap(),
                        0
                    );
                }
                let calls = posts.attempts.lock().unwrap().clone();
                assert_eq!(calls.len(), 12);
                assert_eq!(
                    calls
                        .iter()
                        .map(|c| &c.0)
                        .collect::<std::collections::BTreeSet<_>>()
                        .len(),
                    12
                );
                for (n, call) in calls.iter().enumerate() {
                    assert_eq!(call.1.contains("2 requests"), n % 2 == 0);
                }
                assert!(f.messages().await.is_empty());
                assert_eq!(f.open_rows().await.len(), 2);
                assert_eq!(
                    f.queue()
                        .count_documents(doc! {"chat_tries":12,"chat_due":{"$exists":false}})
                        .await
                        .unwrap(),
                    2
                );
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn notice_round4_only_the_stalled_preview_retries() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let f = Fixture::new((1..=3).map(|n| remote_question(n,false)).collect()).await;
                f.enable_push_and_scan().await;
                f.remote.asks.lock().unwrap()[2]["state"] = json!("answered");
                f.remote.stall_first.store(true, SeqCst);
                let sent = AtomicUsize::new(0);
                feed::sweep_with(&f.state, |_, _, body, _| {
                    assert!(body.contains("Request 2?"));
                    sent.fetch_add(1, SeqCst);
                    std::future::ready(Ok(automation::Outcome::Accepted))
                })
                .await
                .unwrap();
                assert_eq!(sent.load(SeqCst), 1);
                assert_eq!(
                    f.queue()
                        .count_documents(
                            doc! {"push.state":"retrying","source.workspace_ask.ask":id("ask")}
                        )
                        .await
                        .unwrap(),
                    1
                );
                assert_eq!(f.queue().count_documents(doc!{"push.state":"skipped","push.code":"source_unavailable","resolution":"closed"}).await.unwrap(),1);
                assert_eq!(
                    f.queue()
                        .count_documents(doc! {"push.state":"sent"})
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
async fn notice_round4_late_group_waits_for_a_full_send_budget() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let f = Fixture::ready_pair().await;
                let dir = f.dir().await;
                let posts = Capture::default();
                let late = tokio::time::Instant::now() + Duration::from_secs(25 - 22);
                chat::sweep_until(&f.state, &dir, &posts, late)
                    .await
                    .unwrap();
                assert!(posts.attempts.lock().unwrap().is_empty());
                assert!(f.pending().await.is_none());
                assert_eq!(
                    f.queue()
                        .count_documents(
                            doc! {"chat_due":{"$lte":DateTime::now()},"chat_tries":null}
                        )
                        .await
                        .unwrap(),
                    2
                );
                posts.slow_send.store(true, SeqCst);
                chat::sweep(&f.state, &dir, &posts).await.unwrap();
                assert_eq!(posts.attempts.lock().unwrap().len(), 1);
                assert!(
                    posts.completed.load(SeqCst),
                    "token time cut the message request short"
                );
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn notice_round4_refusal_after_sent_prefix_finishes_every_question() {
    use crate::models::channel_text_delivery::TextPartState;
    use crate::services::channel_text_delivery as journal;
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let posts = Capture::default();
                let f = Fixture::reserved(&posts).await;
                let gate = f.pending().await.unwrap();
                let occurrence = gate.get_str("occurrence").unwrap();
                let db = &f.state.db;
                let plan =
                    journal::begin(db, "partial", &f.remote.owner, occurrence, "original", 2)
                        .await
                        .unwrap();
                let journal::PartClaim::Send(first) = journal::claim(db, &plan, 0).await.unwrap()
                else {
                    panic!()
                };
                journal::finish(
                    db,
                    &plan,
                    0,
                    &first,
                    TextPartState::Sent,
                    Some("sent"),
                    Some("outbound"),
                )
                .await
                .unwrap();
                let journal::PartClaim::Send(last) = journal::claim(db, &plan, 1).await.unwrap()
                else {
                    panic!()
                };
                journal::defer(db, &plan, 1, &last, 46800).await.unwrap();
                let dir = f.dir().await;
                chat::sweep(&f.state, &dir, &posts).await.unwrap();
                assert!(f.pending().await.is_none());
                assert_eq!(
                    f.queue()
                        .count_documents(doc! {"next_at":{"$gt":DateTime::now()}})
                        .await
                        .unwrap(),
                    1
                );
                f.advance_chat().await;
                chat::sweep(&f.state, &dir, &posts).await.unwrap();
                assert!(posts.attempts.lock().unwrap().is_empty());
                assert_eq!(f.open_rows().await.len(), 2);
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn notice_round5_slow_oldest_rotates_before_lookup_and_alternate_cutoffs_count() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let f = Fixture::new(vec![remote_question(1, false)]).await;
                f.local().await;
                f.place(2, vec![remote_question(2, false)]);
                let dir = f.dir().await;
                discovery::scan(&f.state, &dir).await.unwrap();
                f.due().await;
                f.queue()
                    .update_one(
                        doc! {"source.id":other("wsp")},
                        doc! {"$set":{"chat_due":DateTime::from_millis(1)}},
                    )
                    .await
                    .unwrap();
                f.remote.workspace_ms.store(10_000, SeqCst);
                f.remote.question_ms.store(1_600, SeqCst);
                let posts = Capture::default();
                let start = DateTime::now().timestamp_millis();
                chat::sweep(&f.state, &dir, &posts).await.unwrap();
                assert!(f.messages().await.is_empty());
                let slow = doc! {"source.id":id("wsp")};
                let row = f.queue().find_one(slow.clone()).await.unwrap().unwrap();
                chat::sweep(&f.state, &dir, &posts).await.unwrap();
                let sent = f.messages().await;
                assert_eq!(sent.len(), 1, "oldest workspace occupied both passes");
                assert!(sent[0].get_str("text").unwrap().contains("Request 2?"));
                let due = row.get_datetime("chat_due").unwrap().timestamp_millis();
                assert!((start + 60_000..start + 65_000).contains(&due));
                assert!(!row.contains_key("chat_tries"));
                // Force the same cutoff with a shorter remaining pass budget.
                let rows = f.open_rows().await;
                assert_eq!(rows[0].source.id, id("wsp"));
                for n in 2..=24 {
                    f.due().await;
                    let until = tokio::time::Instant::now() + Duration::from_millis(100);
                    chat::reserve(&f.state, &dir, &posts, &rows[..1], until)
                        .await
                        .unwrap();
                    let row = f.queue().find_one(slow.clone()).await.unwrap().unwrap();
                    assert_eq!(row.get_i32("chat_tries").unwrap(), n / 2);
                    assert_eq!(row.contains_key("chat_due"), n < 24);
                }
                assert_eq!(f.open_rows().await.len(), 2);
                assert!(posts.attempts.lock().unwrap().is_empty());
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn notice_round5_bell_checks_twenty_four_slow_questions_with_fresh_readers() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let f = Fixture::new((1..=24).map(|n| remote_question(n, false)).collect()).await;
                discovery::scan(&f.state, &f.dir().await).await.unwrap();
                f.remote.question_ms.store(1000, SeqCst);
                let user = &f.remote.owner;
                let summary = Box::pin(feed::human_summary(&f.state, user, false, true))
                    .await
                    .unwrap();
                let page = Box::pin(feed::list(
                    &f.state,
                    user,
                    &feed::ListQuery {
                        limit: 30,
                        include_workspace_asks: true,
                        ..Default::default()
                    },
                ))
                .await
                .unwrap();
                assert_eq!((summary.unread_count, page.items.len()), (24, 24));
                assert!(page.next_cursor.is_none());
                assert!(page.items.iter().all(|i| i.preview.starts_with("Request ")));
                let sizes = f
                    .remote
                    .preview_tokens
                    .lock()
                    .unwrap()
                    .values()
                    .copied()
                    .collect::<Vec<_>>();
                assert_eq!(sizes, vec![8; 6]);
                assert_eq!(f.remote.peak_reads.load(SeqCst), 8);
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn notice_round5_bell_counts_unavailable_and_keeps_its_place() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let f = Fixture::ready_pair().await;
                f.remote.fail_first.store(true, SeqCst);
                let user = &f.remote.owner;
                let summary = feed::human_summary(&f.state, user, false, true)
                    .await
                    .unwrap();
                assert_eq!(summary.unread_count, 2);
                let items = f.list(user).await;
                assert_eq!(items.len(), 2);
                let hidden = items
                    .iter()
                    .find(|item| item.url.ends_with(&id("ask")))
                    .unwrap();
                assert_eq!(hidden.preview, "Workspace details unavailable");
                assert_eq!(hidden.reason.as_deref(), Some("workspace_unavailable"));
                assert_eq!(hidden.actor.name, "The workspace");
                assert_eq!(hidden.title, "Workspace");
                assert!(items.iter().any(|item| item.preview == "Request 2?"));
                f.remote.fail_first.store(false, SeqCst);
                assert!(
                    f.list(user)
                        .await
                        .iter()
                        .any(|item| item.preview == "Request 1?")
                );
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn notice_round5_restart_after_acceptance_records_one_neutral_event() {
    use crate::models::channel_text_delivery::TextPartState;
    use crate::services::channel_text_delivery as journal;
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let posts = Capture::default();
                let f = Fixture::reserved(&posts).await;
                let gate = f.pending().await.unwrap();
                let occurrence = gate.get_str("occurrence").unwrap();
                let db = &f.state.db;
                let plan =
                    journal::begin(db, "accepted", &f.remote.owner, occurrence, "original", 1)
                        .await
                        .unwrap();
                let journal::PartClaim::Send(first) = journal::claim(db, &plan, 0).await.unwrap()
                else {
                    panic!()
                };
                journal::finish(
                    db,
                    &plan,
                    0,
                    &first,
                    TextPartState::Sent,
                    Some("sent"),
                    Some("outbound"),
                )
                .await
                .unwrap();
                let dir = f.dir().await;
                let (a, b) = tokio::join!(
                    Box::pin(chat::sweep(&f.state, &dir, &posts)),
                    Box::pin(chat::sweep(&f.state, &dir, &posts))
                );
                a.unwrap();
                b.unwrap();
                chat::sweep(&f.state, &dir, &posts).await.unwrap();
                let messages = f.messages().await;
                assert_eq!(messages.len(), 1);
                let event = &messages[0];
                assert_eq!(event.get_str("_id").unwrap(), occurrence);
                assert_eq!(event.get_str("user_id").unwrap(), f.remote.owner);
                assert_eq!(
                    event.get_str("text").unwrap(),
                    "A workspace reminder was sent."
                );
                assert!(!event.contains_key("turn_metadata"));
                assert!(posts.attempts.lock().unwrap().is_empty());
                assert!(f.pending().await.is_none());
                f.state.db.drop().await.unwrap();
            }),
        )
        .await;
}
