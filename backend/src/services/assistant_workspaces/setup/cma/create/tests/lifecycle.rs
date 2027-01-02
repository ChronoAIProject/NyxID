use super::*;
use crate::services::{
    assistant_workspaces::{
        operations::cma::tests::RUNTIME,
        setup::tests::{directory_fixture, fixture, flag},
    },
    identity_service::verified_assertion,
};
use crate::test_utils::test_auto_connected_catalog_service;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::path};

#[derive(Default)]
struct Remote {
    requirements: Option<Value>,
    creations: Vec<(String, Vec<u8>)>,
    share: Option<Value>,
    grant: Option<Value>,
    grant_calls: usize,
    grant_time: Option<chrono::DateTime<Utc>>,
    lost: bool,
    grant_unavailable: bool,
    limit: bool,
    signed_in: bool,
    created: std::collections::HashSet<String>,
    lose_creation: bool,
    background_recovery: bool,
    changed: bool,
    waiting: bool,
    hide_grant: bool,
    workspace_name: Option<String>,
    agent_status: Option<&'static str>,
    quota: Option<Value>,
    place_reads: usize,
}

impl Remote {
    fn answer(&mut self, user: &str, r: &Request) -> ResponseTemplate {
        let sandbox = json!({"id":"box","name":"Build","status":"paused","owner":user,"limits":{"max_agents_per_workspace":16}});
        let ok = |body| ResponseTemplate::new(200).set_body_json(body);
        let method = r.method.as_str();
        let route = r.url.path().strip_prefix("/api/v1/").unwrap();
        match (method, route) {
            ("GET", "account/quota") => {
                let mut reply = json!({"sandboxes":self.quota});
                if let Some(services) = &self.requirements {
                    reply["sandbox_creation_services"] = services.clone();
                }
                ok(reply)
            }
            ("GET", "sandboxes") if self.limit && !self.signed_in => ok(json!({"items":[]})),
            ("GET", "sandboxes") => ok(json!({"items":[sandbox]})),
            ("GET", "sandboxes/box") => ok(sandbox),
            ("GET", "sandboxes/box/workspaces") => {
                self.place_reads += 1;
                ok(
                    json!({"items":[{"id":"tools","sandbox_id":"box","name":"Tools","status":"ready","agent_count":0},
                    {"id":"full","sandbox_id":"box","name":"Busy","status":"ready","agent_count":16}]}),
                )
            }
            ("GET", "workspaces/tools") => ok(json!({"id":"tools","sandbox_id":"box"})),
            ("POST", "agents") => {
                assert!(r.url.query().is_none());
                self.creations.push((
                    r.headers["idempotency-key"].to_str().unwrap().into(),
                    r.body.clone(),
                ));
                if self.limit {
                    return ResponseTemplate::new(429).set_body_json(json!({
                        "type":"https://spec.chrono-ai.fun/cma/1.0/problems/resource-limit-reached",
                        "status":429,"code":"sandbox_limit_reached"}));
                }
                self.created
                    .insert(self.creations.last().unwrap().0.clone());
                if self.lose_creation && self.creations.len() == 1 {
                    return ResponseTemplate::new(503);
                }
                ResponseTemplate::new(202).set_body_json(json!({"id":"job","status":"queued"}))
            }
            ("GET", "agent-lifecycle/job") if self.waiting => {
                ok(json!({"id":"job","status":"waiting_for_connection",
                "phase":"agent_startup","connection":{"services":["cma-credentials"],"target":"untrusted"}}))
            }
            ("GET", "agent-lifecycle/job") => {
                ok(json!({"id":"job","status":"succeeded","agent_id":"writer"}))
            }
            ("POST", "agent-lifecycle/job/cancel") => ok(json!({"id":"job","status":"failed"})),
            ("GET", "agents/writer") => {
                let preset = if self.changed && self.share.is_some() {
                    "autonomous"
                } else {
                    "guarded"
                };
                ok(
                    json!({"id":"writer","owner_id":user,"title":"Writer","status":self.agent_status.unwrap_or("ready"),"sandbox_id":"box",
                    "workspace_id":"tools","profile":{"permission_level":preset}}),
                )
            }
            ("GET", "guild-shares") => ok(json!({"items":self.share.iter().collect::<Vec<_>>()})),
            ("POST", "guild-shares") => {
                assert_eq!(
                    r.body_json::<Value>().unwrap(),
                    json!({"agent_id":"writer","guild_workspace_id":WS})
                );
                let status = if self.share.is_none() { 201 } else { 200 };
                self.share = Some(
                    json!({"share_id":"share","current_agent_id":"writer","agent_lineage":["writer"],
                    "guild_workspace_id":WS,"mapping_version":1,"state":"active"}),
                );
                ResponseTemplate::new(status).set_body_json(self.share.clone().unwrap())
            }
            ("GET", "guild-shares/share/launch-grants") => {
                let items: Vec<_> = self.grant.iter().filter(|_| !self.hide_grant).collect();
                ok(json!({"items":items}))
            }
            ("POST", "guild-shares/share/launch-grants") => {
                self.grant_calls += 1;
                let body = r.body_json::<Value>().unwrap();
                assert_eq!(body["access"], "owner");
                assert_eq!(body["expected_version"], 1);
                let now = Utc::now();
                self.grant_time = Some(now);
                self.grant = Some(
                    json!({"share_id":"share","grant_id":"grant","agent_id":"writer","guild_workspace_id":WS,
                    "access":"owner","state":"active","end":null,"expires_at":body["expires_at"],"granted_at":now,
                    "mapping_version":1,"used_today":0,"used_total":0,"resets_at":now}),
                );
                if self.grant_unavailable {
                    ResponseTemplate::new(503)
                } else if self.lost {
                    ResponseTemplate::new(201).set_body_string("{")
                } else {
                    ok(self.grant.clone().unwrap())
                }
            }
            _ => panic!("unexpected remote call {method} {route}"),
        }
    }
}

struct Case {
    state: AppState,
    p: Person,
    remote: Arc<Mutex<Remote>>,
    _ws: MockServer,
    server: MockServer,
}

impl Case {
    async fn new() -> Self {
        let (mut f, p) = fixture().await;
        let ws = directory_fixture(&mut f).await;
        f.state.workspaces.as_mut().unwrap().cma_runtime =
            Some(guild_client::contract::ids::RuntimeId::try_from(RUNTIME.to_owned()).unwrap());
        for key in [
            flags::WORKSPACE_CMA_FLAG_KEY,
            flags::ASSISTANT_CMA_SANDBOXES_FLAG_KEY,
        ] {
            flag(&f, key, true).await;
        }
        let member = format!("mem_{:026}", 1);
        let remote = Arc::new(Mutex::new(Remote::default()));
        let directory = remote.clone();
        let owner = f.owner.clone();
        Mock::given(path(format!("/v1/workspaces/{WS}")))
            .respond_with(move |_: &Request| {
                let current = directory.lock().unwrap();
                ResponseTemplate::new(200).set_body_json(json!({"id":WS,
                    "name":current.workspace_name.as_deref().unwrap_or("Team"),
                    "state":"active","revision":1,"owner":{"type":"person","id":owner}}))
            })
            .mount(&ws)
            .await;
        for (endpoint, body) in [
            (
                "/v1/me".into(),
                json!({"subject":f.owner,"person_present":true,"memberships":[{"workspace_id":WS,"member_id":member,"role":"member"}]}),
            ),
            (
                format!("/v1/workspaces/{WS}/runtimes"),
                json!({"items":[{"runtime_id":RUNTIME,"delivery_state":"healthy","scopes":["agents_manage","work_perform"]}]}),
            ),
            (
                format!("/v1/workspaces/{WS}/agents"),
                json!({"items":[{"id":format!("agt_{:026}",1),"runtime_id":RUNTIME,
                "external_id":"share","owner":{"type":"member","id":member},"access":"owner","state":"active","enabled":true,
                "may_start":{"allowed":true,"obstacles":[]}}]}),
            ),
        ] {
            Mock::given(path(endpoint))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&ws)
                .await;
        }
        let server = MockServer::start().await;
        let mut catalog = test_auto_connected_catalog_service();
        catalog.slug = "cma".into();
        catalog.base_url = server.uri();
        catalog.identity_propagation_mode = "jwt".into();
        catalog.identity_include_principal = true;
        let audience = catalog.identity_jwt_audience.clone().unwrap();
        f.state
            .db
            .collection("downstream_services")
            .insert_one(catalog)
            .await
            .unwrap();
        let answer = remote.clone();
        let user = f.owner.clone();
        let state = f.state.clone();
        Mock::given(wiremock::matchers::any())
            .respond_with(move |r: &Request| {
                {
                    let claims = verified_assertion(&state, &r.headers, &audience);
                    assert_eq!(claims["sub"], user);
                    if answer.lock().unwrap().background_recovery {
                        assert_eq!(r.method.as_str(), "GET");
                        assert_eq!(claims["principal_kind"], "agent");
                    } else {
                        assert_eq!(claims["principal_kind"], "person");
                    }
                }
                assert!(!r.headers.contains_key("authorization"));
                answer.lock().unwrap().answer(&user, r)
            })
            .mount(&server)
            .await;
        Self {
            state: f.state,
            p,
            remote,
            _ws: ws,
            server,
        }
    }

    fn rows(&self) -> mongodb::Collection<Proposal> {
        self.state.db.collection(COLLECTION_NAME)
    }

    async fn wait(&self, id: &str, done: impl Fn(&Proposal) -> bool) -> Proposal {
        tokio::time::timeout(Duration::from_secs(45), async {
            loop {
                let h = self
                    .rows()
                    .find_one(doc! {"_id":id})
                    .await
                    .unwrap()
                    .unwrap();
                if done(&h) {
                    break h;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("job did not reach the expected step")
    }

    async fn leased(&self, id: &str, mut set: Document) -> Proposal {
        set.insert("creation.due_at", apply::later(120));
        self.rows()
            .find_one_and_update(
                doc! {"_id":id,"creation.complete":false},
                doc! {"$set":set,"$inc":{"creation.epoch":1_i64}},
            )
            .return_document(mongodb::options::ReturnDocument::After)
            .await
            .unwrap()
            .unwrap()
    }

    async fn place(&self) -> Value {
        let query = serde_json::from_value(json!({"workspace":WS,"sandbox":"box"})).unwrap();
        Box::pin(options(&self.state, self.p, query, true, true))
            .await
            .unwrap()
    }

    async fn start(&self) -> String {
        let places = self.place().await;
        assert_eq!(places["choices"][1]["blocked_by"], json!([PARENT]));
        let mut body = form();
        body["review"] = places["choices"][0]["review"].clone();
        self.submit(body).await
    }

    async fn submit(&self, body: Value) -> String {
        let key = Uuid::new_v4().to_string();
        let post = || {
            Box::pin(confirm(
                &self.state,
                self.p,
                &key,
                serde_json::from_value(body.clone()).unwrap(),
            ))
        };
        let (created, view, _) = post().await.unwrap();
        assert!(created);
        let id = view["job"].as_str().unwrap().to_owned();
        assert_eq!(post().await.unwrap().1["job"], id);
        let mut changed = body.clone();
        changed["name"] = json!("Changed");
        let conflict = Box::pin(confirm(
            &self.state,
            self.p,
            &key,
            serde_json::from_value(changed).unwrap(),
        ))
        .await;
        assert_eq!(
            conflict,
            Err(Error::Reason(
                StatusCode::CONFLICT,
                "cma_creation_idempotency_conflict"
            ))
        );
        let row = self
            .wait(&id, |h| {
                let (r, c) = parts(h).unwrap();
                r.complete || c.action.is_some() || r.steps[1].retry.is_some()
            })
            .await;
        let (run, c) = parts(&row).unwrap();
        assert!(
            !run.complete,
            "failed at {:?}",
            run.steps.iter().find_map(|s| s.reason.as_deref())
        );
        let messages = self
            .state
            .db
            .collection::<Document>(crate::models::assistant_message::COLLECTION_NAME);
        let chat = doc! {"conversation_id":&row.conversation_id};
        assert_eq!(messages.count_documents(chat.clone()).await.unwrap(), 1);
        let message = messages.find_one(chat).await.unwrap().unwrap();
        assert_eq!(message.get_str("role").unwrap(), "event");
        assert_eq!(
            message.get_str("text").unwrap(),
            "Follow agent setup in the workspace."
        );
        if !self.remote.lock().unwrap().lose_creation {
            assert_eq!(c.operation.as_deref(), Some("job"));
        }
        assert_eq!(
            self.rows()
                .count_documents(doc! {"phase":PHASE})
                .await
                .unwrap(),
            1
        );
        assert!(
            self.rows()
                .find_one(doc! {"phase":"head","_id":&id})
                .await
                .unwrap()
                .is_none()
        );
        id
    }

    async fn receipt(&self, id: &str) -> Proposal {
        // Observe the actual lifecycle result and persist it without scheduling
        // the next worker yet. Tests can now interrupt this exact boundary.
        let h = self.leased(id, doc! {}).await;
        let (_, payload) = store::open(&self.state, &h, 1).await.unwrap();
        let form = serde_json::from_value(payload["form"].clone()).unwrap();
        let mut set = Document::new();
        let id_from_receipt = Box::pin(worker::create(
            &self.state,
            self.p,
            &h,
            &form,
            &payload,
            tokio::time::Instant::now() + Duration::from_secs(79),
            &mut set,
        ))
        .await
        .unwrap()
        .unwrap();
        assert_eq!(id_from_receipt, "writer");
        set.extend(doc! {"creation.steps.1.result":id_from_receipt,"creation.steps.1.retry":null});
        self.leased(id, set).await
    }

    async fn settled(&self, id: &str) -> Value {
        let h = self
            .wait(id, |h| {
                let (r, c) = parts(h).unwrap();
                r.complete
                    || c.action.is_some()
                    || (r.steps[2].retry.is_some() && r.steps[2].result.is_none())
            })
            .await;
        progress(&self.state, &h).await.unwrap()
    }
}

#[tokio::test]
async fn occupied_slot_and_unknown_quota_still_offer_existing_places() {
    let t = Box::pin(Case::new()).await;
    let first = || {
        Box::pin(options(
            &t.state,
            t.p,
            serde_json::from_value(json!({"workspace":WS})).unwrap(),
            false,
            true,
        ))
    };
    let view = first().await.unwrap();
    assert_eq!(view["quota"], Value::Null);
    assert_eq!(view["choices"][0]["blocked_by"], json!([]));
    assert_eq!(t.remote.lock().unwrap().place_reads, 0);
    t.remote.lock().unwrap().quota = Some(json!({"used":5,"limit":8,"available":3}));
    let db = &t.state.db;
    db.collection::<Document>(crate::models::assistant_cma_sandbox::COLLECTION_NAME)
        .insert_one(doc!{"source":sandboxes::NYXID_CREATED_SOURCE,"user_id":t.p.user.to_string(),"occupies_account_slot":true,"cma_sandbox_id":"box","admission_state":"associated"}).await.unwrap();
    let view = first().await.unwrap();
    assert_eq!(view["slot"]["used"], 1);
    assert_eq!(view["choices"][0]["blocked_by"], json!([SLOT]));
    assert_eq!(view["sandboxes"][0]["status"], "paused");
    assert_eq!(t.remote.lock().unwrap().place_reads, 0);
    assert!(t.place().await["choices"][0]["review"].is_string());
}

#[tokio::test]
async fn revoked_between_creation_and_permission() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(t.start()).await;
    let h = t.receipt(&id).await;
    t.state
        .db
        .collection::<Document>(crate::models::session::COLLECTION_NAME)
        .update_one(
            doc! {"_id":t.p.sid.to_string()},
            doc! {"$set":{"revoked":true}},
        )
        .await
        .unwrap();
    assert!(t.p.revalidate(&t.state).await.is_err());
    Box::pin(drive(&t.state, &h)).await.unwrap();
    let h = t.rows().find_one(doc! {"_id":id}).await.unwrap().unwrap();
    assert_eq!(parts(&h).unwrap().1.action.as_deref(), Some("review"));
    assert_eq!(t.remote.lock().unwrap().grant_calls, 0);
}

#[tokio::test]
async fn lost_creation_and_sign_in_poll_the_same_operation() {
    let t = Box::pin(Case::new()).await;
    t.remote.lock().unwrap().lose_creation = true;
    let id = Box::pin(t.start()).await;
    let h = t.leased(&id, doc! {}).await;
    Box::pin(drive(&t.state, &h)).await.unwrap();
    {
        let mut remote = t.remote.lock().unwrap();
        assert_eq!(remote.creations.len(), 2);
        assert!(remote.creations[0] == remote.creations[1]);
        remote.waiting = true;
    }
    let h = t.leased(&id, doc! {}).await;
    Box::pin(drive(&t.state, &h)).await.unwrap();
    let wait = get(&t.state, t.p, &id, false).await.unwrap();
    assert_eq!(wait["action"], "sign_in");
    assert_eq!(wait["login_url"], format!("{}/auth/login", t.server.uri()));
    t.remote.lock().unwrap().waiting = false;
    let h = t
        .leased(&id, doc! {"approved_at":apply::later(-1801)})
        .await;
    Box::pin(drive(&t.state, &h)).await.unwrap();
    let view = t.settled(&id).await;
    assert_eq!(view["reason"], "permission_expired");
    assert_eq!(view["agent_id"], "writer");
    assert_eq!(t.remote.lock().unwrap().grant_calls, 0);
    let view = Box::pin(review(&t.state, t.p, &id, None)).await.unwrap();
    let accept =
        serde_json::from_value(json!({"review":view["review"],"duration_days":7})).unwrap();
    Box::pin(review(&t.state, t.p, &id, Some(accept)))
        .await
        .unwrap();
    assert_eq!(t.settled(&id).await["status"], "ready");
    assert_eq!(t.remote.lock().unwrap().grant_calls, 1);
}

#[tokio::test]
async fn authority_after_mapping() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(t.start()).await;
    t.remote.lock().unwrap().changed = true;
    let h = t.receipt(&id).await;
    Box::pin(drive(&t.state, &h)).await.unwrap();
    let v = t.settled(&id).await;
    assert_eq!(v["action"], "review");
    assert_eq!(t.remote.lock().unwrap().grant_calls, 0);
    let fresh = Box::pin(review(&t.state, t.p, &id, None)).await.unwrap();
    assert_eq!(fresh["preset"], "autonomous");
    t.remote.lock().unwrap().changed = false;
    let accept =
        serde_json::from_value(json!({"review":fresh["review"],"duration_days":7})).unwrap();
    assert_eq!(
        Box::pin(review(&t.state, t.p, &id, Some(accept))).await,
        Err(Error::Changed)
    );
    assert_eq!(t.remote.lock().unwrap().grant_calls, 0);
}

#[tokio::test]
async fn one_spend() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(t.start()).await;
    let h = t.receipt(&id).await;
    let next = t.leased(&id, doc! {}).await;
    let _ = tokio::join!(
        Box::pin(drive(&t.state, &h)),
        Box::pin(drive(&t.state, &next))
    );
    let view = t.settled(&id).await;
    assert_eq!(view["status"], "ready");
    assert_eq!(t.remote.lock().unwrap().grant_calls, 1);
    let _ = Box::pin(drive(&t.state, &next)).await;
    assert_eq!(t.remote.lock().unwrap().grant_calls, 1);
    assert_eq!(
        Box::pin(get(&t.state, t.p, &id, true)).await,
        Err(Error::Conflict)
    );
}

#[tokio::test]
async fn stopped_and_expired_jobs_fence_a_late_worker() {
    for stopped in [true, false] {
        let t = Box::pin(Case::new()).await;
        let id = Box::pin(t.start()).await;
        let h = t.receipt(&id).await;
        if stopped {
            for _ in 0..2 {
                let v = Box::pin(get(&t.state, t.p, &id, true)).await.unwrap();
                assert_eq!(v["status"], "cancelled");
            }
        } else {
            let expired = t
                .leased(&id, doc! {"created_at":apply::later(-86401)})
                .await;
            Box::pin(drive(&t.state, &expired)).await.unwrap();
            assert_eq!(t.settled(&id).await["reason"], "expired");
        }
        let _ = Box::pin(drive(&t.state, &h)).await;
        assert_eq!(t.remote.lock().unwrap().grant_calls, 0);
    }
}

#[tokio::test]
async fn lost_grant() {
    for hidden in [true, false] {
        let t = Box::pin(Case::new()).await;
        let id = Box::pin(t.start()).await;
        {
            let mut remote = t.remote.lock().unwrap();
            remote.lost = true;
            remote.hide_grant = true;
        }
        let h = t.receipt(&id).await;
        Box::pin(drive(&t.state, &h)).await.unwrap();
        let v = t.settled(&id).await;
        assert_eq!(v["permission"], "unknown");
        assert_eq!(v["can_cancel"], false);
        assert_eq!(
            Box::pin(get(&t.state, t.p, &id, true)).await,
            Err(Error::Conflict)
        );
        let h = t.leased(&id, doc! {}).await;
        assert!(
            parts(&h)
                .unwrap()
                .1
                .spent
                .as_ref()
                .unwrap()
                .get_datetime("at")
                .is_ok()
        );
        Box::pin(drive(&t.state, &h)).await.unwrap();
        let early = t.settled(&id).await;
        assert_eq!(early["status"], "running");
        assert_eq!(early["permission"], "unknown");
        t.remote.lock().unwrap().hide_grant = hidden;
        let aged = if hidden {
            doc! {"cma.spent.at":apply::later(-121)}
        } else {
            doc! {}
        };
        let h = t.leased(&id, aged).await;
        Box::pin(drive(&t.state, &h)).await.unwrap();
        let view = t.settled(&id).await;
        assert_eq!(view["status"], if hidden { "failed" } else { "ready" });
        if hidden {
            assert_eq!(view["reason"], "cma_permission_absent");
            assert_eq!(view["permission"], "none");
        }
        assert_eq!(t.remote.lock().unwrap().grant_calls, 1);
    }
}

#[test]
fn absence_requires_two_minutes_from_the_spend() {
    let at = bson::DateTime::from_millis(1000);
    let spent = doc! {"at":at};
    assert!(!permission::absence_final(
        &spent,
        bson::DateTime::from_millis(120_999)
    ));
    assert!(permission::absence_final(
        &spent,
        bson::DateTime::from_millis(121_000)
    ));
    assert!(!permission::absence_final(
        &doc! {"until":at},
        bson::DateTime::now()
    ));
}

#[test]
fn consent_boundary() {
    let now = Utc::now();
    for (seconds, ok) in [(0, true), (1799, true), (1800, false), (1801, false)] {
        assert_eq!(
            permission::expiry(now, now + chrono::Duration::seconds(seconds), 7).is_some(),
            ok
        );
    }
}

#[tokio::test]
async fn duration_after_creation() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(t.start()).await;
    t.remote.lock().unwrap().lost = true;
    t.receipt(&id).await;
    let h = t
        .leased(&id, doc! {"approved_at":apply::later(-1200)})
        .await;
    Box::pin(drive(&t.state, &h)).await.unwrap();
    let view = t.settled(&id).await;
    assert_eq!(view["status"], "ready");
    let actual: chrono::DateTime<Utc> = serde_json::from_value(view["expires_at"].clone()).unwrap();
    let remote = t.remote.lock().unwrap();
    assert_eq!(remote.grant_calls, 1);
    assert!(
        (actual - remote.grant_time.unwrap() - chrono::Duration::days(7))
            .num_seconds()
            .abs()
            < 5
    );
}

#[tokio::test]
async fn new_sandbox_pins_journal_before_permission() {
    let t = Box::pin(Case::new()).await;
    t.remote.lock().unwrap().quota = Some(json!({"used":0,"limit":8,"available":8}));
    let q = serde_json::from_value(json!({"workspace":WS})).unwrap();
    let initial = Box::pin(options(&t.state, t.p, q, false, true))
        .await
        .unwrap();
    let mut body = form();
    body["parent"] = initial["choices"][0]["parent"].clone();
    body["review"] = initial["choices"][0]["review"].clone();
    assert_eq!(body["parent"], json!({"kind":"new"}));
    let id = Box::pin(t.submit(body)).await;
    let h = t.receipt(&id).await;
    let row = t
        .state
        .db
        .collection::<Document>(crate::models::assistant_cma_creation::COLLECTION_NAME)
        .find_one(doc! {"user_id":&h.user_id,"operation_id":"job"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.get_str("cma_sandbox_id").unwrap(), "box");
    assert_eq!(row.get_str("cma_agent_id").unwrap(), "writer");
    {
        let remote = t.remote.lock().unwrap();
        let post: Value = serde_json::from_slice(&remote.creations[0].1).unwrap();
        assert!(post.get("workspace_id").is_none());
        assert!(post.get("sandbox_id").is_none());
        assert_eq!(remote.grant_calls, 0);
    }
    Box::pin(drive(&t.state, &h)).await.unwrap();
    assert_eq!(t.settled(&id).await["status"], "ready");
    assert_eq!(t.remote.lock().unwrap().grant_calls, 1);
}

#[tokio::test]
async fn membership_loss_after_creation_requires_review() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(t.start()).await;
    let h = t.receipt(&id).await;
    let _guard = Mock::given(path("/v1/me"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"subject":h.user_id,"person_present":true,"memberships":[]})),
        )
        .with_priority(1)
        .mount_as_scoped(&t._ws)
        .await;
    Box::pin(drive(&t.state, &h)).await.unwrap();
    assert_eq!(t.settled(&id).await["action"], "review");
    assert_eq!(t.remote.lock().unwrap().grant_calls, 0);
    assert!(Box::pin(review(&t.state, t.p, &id, None)).await.is_err());
}

#[tokio::test]
async fn ordinary_sweep_error_still_runs_agent_creation() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(t.start()).await;
    let now = bson::DateTime::now();
    // MongoDB assigns an ObjectId. The ordinary phase requires a string ID.
    t.state
        .db
        .collection::<Document>(COLLECTION_NAME)
        .insert_one(doc! {
            "phase":"head", "approved_at":now, "created_at":now,
            "creation":{"complete":false,"paused":false,"due_at":now}
        })
        .await
        .unwrap();
    t.rows()
        .update_one(doc! {"_id":&id}, doc! {"$set":{"creation.due_at":now}})
        .await
        .unwrap();
    assert_eq!(apply::sweep(&t.state).await, Err(Error::Changed));
    assert_eq!(t.settled(&id).await["status"], "ready");
    assert_eq!(t.remote.lock().unwrap().grant_calls, 1);
}

#[tokio::test]
async fn same_key_replays_one_job_and_rejects_a_changed_body() {
    let t = Box::pin(Case::new()).await;
    // submit checks both the identical reply and the changed-body conflict.
    let id = Box::pin(t.start()).await;
    let q = serde_json::from_value(json!({"workspace":WS})).unwrap();
    let list = jobs(&t.state, t.p, q).await.unwrap();
    assert_eq!(list["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(list["jobs"][0]["job"], id);
    assert_eq!(t.remote.lock().unwrap().creations.len(), 1);
}

#[tokio::test]
async fn cancel_between_mapping_and_dispatch_leaves_no_permission() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(t.start()).await;
    let h = t.receipt(&id).await;
    t.remote.lock().unwrap().changed = true;
    Box::pin(drive(&t.state, &h)).await.unwrap();
    assert_eq!(t.settled(&id).await["action"], "review");
    let cancelled = Box::pin(get(&t.state, t.p, &id, true)).await.unwrap();
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(cancelled["permission"], "none");
    assert_eq!(
        Box::pin(review(&t.state, t.p, &id, None)).await,
        Err(Error::Conflict)
    );
    let remote = t.remote.lock().unwrap();
    assert_eq!(remote.share.as_ref().unwrap()["state"], "active");
    assert_eq!(remote.grant_calls, 0);
}

mod repairs;
