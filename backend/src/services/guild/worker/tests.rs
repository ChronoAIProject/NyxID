use super::*;
use crate::services::{
    assistant_acknowledgement_service as acks, assistant_steering as steering, guild,
};
use axum::{
    Json,
    extract::Request,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use guild_client::contract::{
    event::SCHEMA_BASE,
    signing::{ID_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER},
};
use serde_json::{Value, json};
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering::SeqCst},
};
use uuid::Uuid;

#[derive(Default)]
pub(in crate::services::guild) struct Remote {
    pub agent: Mutex<String>,
    claims: Mutex<Vec<String>>,
    status: AtomicUsize,
    finish_unavailable: std::sync::atomic::AtomicBool,
    ended: std::sync::atomic::AtomicBool,
    heartbeat_unavailable: std::sync::atomic::AtomicBool,
    taken: AtomicUsize,
    reads: AtomicUsize,
    beats: AtomicUsize,
    finishes: Mutex<Vec<(String, Value)>>,
}
fn id(prefix: &str) -> String {
    format!("{prefix}_{:026}", 1)
}
fn party() -> Value {
    json!({"type":"agent","id":id("agt")})
}
fn run(runtime: &str) -> Value {
    json!({"id":id("run"),"work_item_id":id("wrk"),"fence":1,"holder":party(),"runtime_id":runtime,
        "state":"active","accepts_guidance":true,"usage":{},"started_at":Utc::now().to_rfc3339(),
        "lease_expires_at":(Utc::now()+chrono::TimeDelta::seconds(120)).to_rfc3339()})
}
fn work() -> Value {
    let now = Utc::now().to_rfc3339();
    json!({"id":id("wrk"),"key":"T-1","workspace_id":id("wsp"),"revision":2,
        "title":"Example","goal":"Untrusted test input","acceptance_criteria":[],"status":"working",
        "holds":[],"priority":"normal","labels":[],"root_id":id("wrk"),"depth":0,"blocked_by":[],
        "assignee":party(),"originator":id("mem"),"created_by":{"type":"member","id":id("mem")},
        "review":{"type":"none"},"resources":[],"limits":{},"run_id":id("run"),"fence":1,"attempts":0,
        "revisions_requested":0,"returns":0,"handoffs":0,"usage":{},"created_at":now,"updated_at":now})
}

impl Remote {
    pub(in crate::services::guild) fn handles(&self, req: &Request) -> bool {
        let path = req.uri().path();
        path.contains("/work-items/") || path.contains("/runs/") || path.ends_with(&id("agt"))
    }
    pub(in crate::services::guild) async fn respond(
        &self,
        req: Request,
        runtime: &str,
    ) -> Response {
        let path = req.uri().path().to_string();
        let headers = req.headers();
        if path.ends_with(&id("agt")) {
            let now = Utc::now().to_rfc3339();
            return Json(json!({"id":id("agt"),"runtime_id":runtime,"revision":1,
                "external_id":self.agent.lock().unwrap().clone(),"name":"agent","description":"",
                "owner":{"type":"member","id":id("mem")},"access":"owner","state":"active","enabled":true,
                "max_concurrent_runs":1,"active_runs":0,"capabilities":[],"skills":[],"created_at":now,"updated_at":now})).into_response();
        }
        assert_eq!(headers["acting-as"], id("agt"));
        let key = headers
            .get("idempotency-key")
            .map(|v| v.to_str().unwrap().to_string());
        if path.ends_with("/claim") {
            self.claims.lock().unwrap().push(key.unwrap());
            let request: Value =
                serde_json::from_slice(&axum::body::to_bytes(req.into_body(), 4096).await.unwrap())
                    .unwrap();
            assert_eq!(
                request,
                json!({"lease_seconds":120,"accepts_guidance":true})
            );
            let status = StatusCode::from_u16(self.status.load(SeqCst) as u16)
                .unwrap_or(StatusCode::CREATED);
            return (status,Json(json!({"run":run(runtime),"work_item":work(),"inherited_resources":[],
                "skills":[],"agent_resources":[],"related":[],"asks":[],"comments":[],"guidance":[],"earlier_runs":[]}))).into_response();
        }
        let mut message = json!({"id":id("gdn"),"from":{"type":"member","id":id("mem")},"work_item_id":id("wrk"),
            "text":"Additional data","state":"pending","created_at":Utc::now().to_rfc3339()});
        if path.ends_with("/guidance") {
            self.reads.fetch_add(1, SeqCst);
            return Json(json!({"items":[message]})).into_response();
        }
        if path.ends_with("/take") {
            assert_eq!(headers["acting-run"], id("run"));
            self.taken.fetch_add(1, SeqCst);
            message["state"] = json!("taken");
            message["taken_by"] = json!(id("run"));
            return Json(message).into_response();
        }
        assert_eq!(headers["fencing-token"], "1");
        if path.ends_with("/heartbeat") {
            self.beats.fetch_add(1, SeqCst);
            if self.heartbeat_unavailable.swap(false, SeqCst) {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            let mut r = run(runtime);
            if self.ended.load(SeqCst) {
                r["state"] = json!("revoked")
            }
            return Json(r).into_response();
        }
        let request =
            serde_json::from_slice(&axum::body::to_bytes(req.into_body(), 8192).await.unwrap())
                .unwrap();
        self.finishes.lock().unwrap().push((key.unwrap(), request));
        if self.finish_unavailable.swap(false, SeqCst) {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        Json(work()).into_response()
    }
}

async fn push(state: &AppState, n: u64, kind: &str, data: Value) {
    let ws = id("wsp");
    let bytes = serde_json::to_vec(&json!([{
        "id":format!("evt_{n:026}"),"type":kind,"source":format!("/v1/workspaces/{ws}"),
        "subject":id("wrk"),"workspaceid":ws,"specversion":"1.0","sequence":format!("{n:019}"),
        "actortype":"system","time":"2026-12-23T01:00:00Z","datacontenttype":"application/json",
        "dataschema":format!("{SCHEMA_BASE}/{kind}.json"),"data":data
    }]))
    .unwrap();
    let config = state.guild.as_ref().unwrap();
    let timestamp = Utc::now().timestamp();
    let delivery = id("dlv");
    let signature = config.signing_secrets[0].sign(&delivery, timestamp, &bytes);
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(ID_HEADER, delivery.parse().unwrap());
    headers.insert(TIMESTAMP_HEADER, timestamp.into());
    headers.insert(SIGNATURE_HEADER, signature.parse().unwrap());
    assert!(
        guild::ingress::receive(&state.db, config, &headers, &bytes)
            .await
            .is_ok()
    );
}
async fn offer(state: &AppState) {
    push(
        state,
        1,
        "work_item.offered",
        json!({"work_item":work(),"offer":1,"candidates":[party()]}),
    )
    .await;
}
async fn guidance(state: &AppState) {
    push(
        state,
        2,
        "guidance.sent",
        json!({"id":id("gdn"),"run_id":id("run"),"state":"pending","work_item_id":id("wrk")}),
    )
    .await;
}
async fn acquire(state: &AppState) -> Run {
    store::acquire(&state.db, &state.guild.as_ref().unwrap().runtime_id)
        .await
        .unwrap()
        .unwrap()
}

#[derive(Default)]
struct Driver {
    starts: AtomicUsize,
    steers: AtomicUsize,
}
#[async_trait::async_trait]
impl Engine for Driver {
    async fn start(
        &self,
        state: &AppState,
        row: &Run,
        claim: ClaimInput,
        text: String,
    ) -> AppResult<bool> {
        let mut start = crate::handlers::assistant_team::event_turn("");
        start.origin = assistant_conversation::TurnOrigin::Trigger;
        start.conversation_id = None;
        start.agent_id = Some(row.agent_id.clone());
        start.title = Some("Workspace task".into());
        start.text = text;
        start.guild = Some(claim);
        let thread = Box::pin(engine::begin_turn(
            &state.db,
            &row.user_id,
            start,
            &state.encryption_keys,
        ))
        .await?;
        self.starts.fetch_add(1, SeqCst);
        assert_eq!(thread.guild_run_id.as_ref(), Some(&row.id));
        assert!(
            thread
                .active_turn
                .as_ref()
                .unwrap()
                .trigger_run_id
                .is_none()
        );
        Ok(true)
    }
    async fn steer(
        &self,
        state: &AppState,
        row: &Run,
        input: crate::models::guild_turn::Input,
        text: String,
    ) -> AppResult<bool> {
        assert!(text.contains("Untrusted workspace update"));
        let key = format!("guild-{}", input.receipt_id);
        let receipt = steering::reserve_input(
            &state.db,
            &row.user_id,
            row.conversation_id.as_ref().unwrap(),
            row.turn_id.as_ref().unwrap(),
            &key,
            &text,
            None,
            Some((input, 20)),
        )
        .await?;
        match receipt {
            steering::Admission::Dispatch(message) => {
                assert_eq!(message.role, "event");
                assert!(message.author.is_none());
                self.steers.fetch_add(1, SeqCst);
                steering::settle(&state.db, &message, "applied", None, 200).await?;
                Ok(true)
            }
            steering::Admission::Replay(m) => Ok(m.steering.unwrap().outcome == "applied"),
            _ => Ok(false),
        }
    }
}

async fn ready(state: &AppState) -> (Run, remote::Session) {
    let db = &state.db;
    let runtime = &state.guild.as_ref().unwrap().runtime_id;
    offer(state).await;
    offer(state).await;
    let (a, b) = tokio::join!(store::acquire(db, runtime), store::acquire(db, runtime));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_ne!(a.is_some(), b.is_some());
    let row = store::reserve(db, &a.or(b).unwrap())
        .await
        .unwrap()
        .unwrap();
    let directory = Directory::connect(state).await.ok().unwrap();
    assert!(remote::eligible(db, &row, &directory).await.unwrap());
    let row = remote::claim(state, db, &row, &directory)
        .await
        .unwrap()
        .unwrap();
    let session = remote::Session::resume(state, db, &row)
        .await
        .unwrap()
        .unwrap();
    (row, session)
}

async fn start(
    state: &AppState,
    driver: &Driver,
    row: &Run,
    session: &remote::Session,
) -> (Run, AssistantConversation) {
    let db = &state.db;
    assert!(
        Box::pin(input::start(state, db, row, session, driver))
            .await
            .unwrap()
    );
    let current = jobs(db).find_one(store::local(row)).await.unwrap().unwrap();
    assert_eq!(current.phase, "running");
    assert!(current.sealed.is_none() && current.admitted_at.is_some());
    let thread = engine::get(db, &row.user_id, current.conversation_id.as_ref().unwrap())
        .await
        .unwrap();
    (current, thread)
}
async fn response(db: &Database, thread: &AssistantConversation) {
    assert!(
        steering::set_running_response(
            db,
            thread,
            Some(&assistant_conversation::RunningResponse {
                credential_api_key_id: thread.credential_api_key_id.clone(),
                session_id: "test-session".into(),
                response_id: "test-response".into(),
            })
        )
        .await
        .unwrap()
    );
}

#[tokio::test]
async fn only_201_admits_and_changed_live_access_denies_claim() {
    registration::TEST_READY.scope((),async{
        let (state,_,stub,server)=guild::sync::tests::fixture().await;
        let db=&state.db;
        let driver=Driver::default();
        for status in [200,202,201]{
            stub.status.store(status,SeqCst);
            push(&state,status as u64,"work_item.offered",json!({"work_item":work(),"offer":status,"candidates":[party()]})).await;
            let row=acquire(&state).await;
            if status==201{
                db.collection::<Document>("feature_flag_overrides").update_one(doc!{"_id":crate::services::feature_flag_service::ASSISTANT_GUILD_FLAG_KEY},doc!{"$set":{"enabled":false}}).await.unwrap();
            }
            let mut wake=state.guild.as_ref().unwrap().wake.subscribe();
            Box::pin(drive(&state,db,row,&driver,&mut wake)).await.unwrap();
        }
        assert_eq!(stub.claims.lock().unwrap().len(),2);
        assert_eq!(driver.starts.load(SeqCst),0);
        server.abort();db.drop().await.unwrap();
    }).await;
}

#[tokio::test]
async fn duplicate_offer_input_before_response_and_fenced_settlement() {
    registration::TEST_READY.scope((),async {
        let (state,owner,stub,server)=guild::sync::tests::fixture().await;
        let db=&state.db;
        let (held,session)=ready(&state).await;
        guidance(&state).await;
        let driver=Driver::default();
        let (row,thread)=start(&state,&driver,&held,&session).await;
        assert_eq!(row.delivered,vec![id("gdn")]);
        assert_eq!(stub.taken.load(SeqCst),0);
        assert_eq!(stub.claims.lock().unwrap().len(),1);
        assert!(db.collection::<Document>(crate::models::assistant_message::COLLECTION_NAME)
            .find_one(doc!{"conversation_id":&thread.id,"role":"event","text":{"$regex":"Additional data"}}).await.unwrap().is_some());
        response(db,&thread).await;
        input::deliver(&state,db,&row,&session,&driver).await.unwrap();
        assert_eq!(stub.taken.load(SeqCst),1);
        let result=engine::TurnResult{text:"Final answer".into(),session_id:None,response_id:None,error:None};
        Box::pin(engine::finish_turn(db,&thread,&thread.credential_api_key_id,&Uuid::new_v4().to_string(),&result)).await.unwrap();
        let row=jobs(db).find_one(store::local(&row)).await.unwrap().unwrap();
        assert_eq!(row.phase,"settled");
        remote::settle(&state,db,&row,None).await.unwrap();
        assert!(acks::chat_for_conversation(db,&thread).await.ok().flatten().is_none());
        assert_eq!(stub.finishes.lock().unwrap()[0].1["result"]["summary"],"Final answer");
        assert_eq!(driver.starts.load(SeqCst),1);
        assert_eq!(owner,thread.user_id);
        server.abort();db.drop().await.unwrap();
    }).await
}

#[tokio::test]
async fn live_guidance_waits_for_response_and_confirmation_closes_authority() {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            let (held, session) = ready(&state).await;
            let driver = Driver::default();
            let (row, thread) = start(&state, &driver, &held, &session).await;
            guidance(&state).await;
            guidance(&state).await;
            input::deliver(&state, db, &row, &session, &driver)
                .await
                .unwrap();
            assert_eq!(stub.reads.load(SeqCst), 0);
            response(db, &thread).await;
            input::deliver(&state, db, &row, &session, &driver)
                .await
                .unwrap();
            let current = jobs(db)
                .find_one(store::local(&row))
                .await
                .unwrap()
                .unwrap();
            input::deliver(&state, db, &current, &session, &driver)
                .await
                .unwrap();
            assert_eq!(stub.taken.load(SeqCst), 1);
            assert_eq!(stub.reads.load(SeqCst), 1);
            assert_eq!(driver.steers.load(SeqCst), 1);
            let chat = acks::chat_for_conversation(db, &thread)
                .await
                .unwrap()
                .unwrap();
            assert!(acks::webhook_confirmation_required(&chat, false, false));
            assert!(matches!(
                acks::confirmation_needed(
                    db,
                    &chat,
                    acks::ActionFacts::of(acks::OwnerActionClass::Read),
                    false
                )
                .await,
                Ok(acks::Gate::Proceed)
            ));
            assert!(matches!(
                acks::confirmation_needed(
                    db,
                    &chat,
                    acks::ActionFacts::of(acks::OwnerActionClass::Change),
                    false
                )
                .await,
                Err(AppError::ApprovalUnsupported)
            ));
            assert!(check_turn(db, &thread).await.is_err());
            assert_eq!(
                db.collection::<Document>(
                    crate::models::assistant_acknowledgement::COLLECTION_NAME
                )
                .count_documents(doc! {})
                .await
                .unwrap(),
                0
            );
            remote::settle(&state, db, &row, Some("confirmation_required"))
                .await
                .unwrap();
            assert_eq!(
                stub.finishes.lock().unwrap()[0].1["failure"]["code"],
                "confirmation_required"
            );
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}

#[tokio::test]
async fn takeover_never_repeats_an_admitted_turn() {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            let (held, session) = ready(&state).await;
            let driver = Driver::default();
            let (row, thread) = start(&state, &driver, &held, &session).await;
            store::defer(db, &row, Duration::ZERO).await.unwrap();
            let next = acquire(&state).await;
            assert!(next.epoch > row.epoch);
            assert!(store::renew(db, &row).await.is_err());
            assert!(check_turn(db, &thread).await.is_err());
            let mut wake = state.guild.as_ref().unwrap().wake.subscribe();
            Box::pin(drive(&state, db, next, &driver, &mut wake))
                .await
                .unwrap();
            assert_eq!(driver.starts.load(SeqCst), 1);
            assert_eq!(
                stub.finishes.lock().unwrap()[0].1["failure"]["code"],
                "turn_lost"
            );
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}

#[tokio::test]
async fn revoked_move_preceding_claim_binding_blocks_the_turn() {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            offer(&state).await;
            let row = acquire(&state).await;
            let mut r = run(&row.runtime_id);
            r["state"] = json!("expired");
            push(
                &state,
                3,
                "work_item.updated",
                json!({"work_item":work(),"fields":["assignee"]}),
            )
            .await;
            push(
                &state,
                2,
                "work_item.moved",
                json!({"work_item":work(),"run":r,"from":"working","cause":"expire"}),
            )
            .await;
            let mut wake = state.guild.as_ref().unwrap().wake.subscribe();
            let driver = Driver::default();
            Box::pin(drive(&state, db, row, &driver, &mut wake))
                .await
                .unwrap();
            assert_eq!(driver.starts.load(SeqCst), 0);
            assert_eq!(stub.beats.load(SeqCst), 0);
            assert!(stub.finishes.lock().unwrap().is_empty());
            assert_eq!(
                jobs(db)
                    .find_one(doc! {})
                    .await
                    .unwrap()
                    .unwrap()
                    .reason
                    .as_deref(),
                Some("lost")
            );
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}

#[tokio::test]
async fn remote_deadline_and_non_active_heartbeat_stop_a_live_turn() {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            let (held, session) = ready(&state).await;
            let driver = Driver::default();
            let (row, thread) = start(&state, &driver, &held, &session).await;
            check_turn(db, &thread).await.unwrap();
            jobs(db)
                .update_one(
                    store::local(&row),
                    doc! {"$set":{"remote_until":DateTime::now()}},
                )
                .await
                .unwrap();
            assert!(check_turn(db, &thread).await.is_err());
            stub.ended.store(true, SeqCst);
            assert!(
                remote::Session::resume(&state, db, &row)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(stub.finishes.lock().unwrap().is_empty());
            let thread = db
                .collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
                .find_one(doc! {"_id":&thread.id})
                .await
                .unwrap()
                .unwrap();
            assert!(thread.active_turn.is_none());
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}

#[tokio::test]
async fn same_key_after_unknown_claim_and_finish_replies() {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            offer(&state).await;
            let row = store::reserve(db, &acquire(&state).await)
                .await
                .unwrap()
                .unwrap();
            let directory = Directory::connect(&state).await.ok().unwrap();
            stub.status.store(503, SeqCst);
            assert!(
                remote::claim(&state, db, &row, &directory)
                    .await
                    .unwrap()
                    .is_none()
            );
            jobs(db)
                .update_one(doc! {"_id":&row.id}, doc! {"$currentDate":{"due_at":true}})
                .await
                .unwrap();
            let retry = acquire(&state).await;
            assert_eq!(row.sent_at, retry.sent_at);
            stub.status.store(201, SeqCst);
            let held = remote::claim(&state, db, &retry, &directory)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                *stub.claims.lock().unwrap(),
                vec![row.id.clone(), row.id.clone()]
            );
            assert!(store::open::<Value>(&state, &held, "finish").await.is_err());
            let raw = db
                .collection::<Document>(COLLECTION_NAME)
                .find_one(doc! {"_id":&row.id})
                .await
                .unwrap()
                .unwrap();
            let keys = &state.encryption_keys;
            guild::record::verify(keys, &raw).await.unwrap();
            assert!(!guild::record::rewrap(db, keys, &raw).await.unwrap());
            for change in [
                doc! {"phase":"finishing"},
                doc! {"user_id":"other"},
                doc! {"generation":held.generation + 1},
                doc! {"sealed":null},
            ] {
                let mut wrong = raw.clone();
                wrong.extend(change);
                assert!(guild::record::verify(keys, &wrong).await.is_err());
                assert!(guild::record::rewrap(db, keys, &wrong).await.is_err());
            }
            stub.finish_unavailable.store(true, SeqCst);
            remote::settle(&state, db, &held, Some("shutdown"))
                .await
                .unwrap();
            jobs(db)
                .update_one(doc! {"_id":&row.id}, doc! {"$currentDate":{"due_at":true}})
                .await
                .unwrap();
            let retry = acquire(&state).await;
            assert_eq!(retry.phase, "finishing");
            remote::finish(&state, db, &retry).await.unwrap();
            {
                let attempts = stub.finishes.lock().unwrap();
                assert_eq!(attempts.len(), 2);
                assert_eq!(attempts[0], attempts[1]);
                assert_eq!(attempts[0].1["counts"], false);
            }
            assert!(
                jobs(db)
                    .find_one(doc! {"_id":row.id,"phase":"ended","sealed":null})
                    .await
                    .unwrap()
                    .is_some()
            );
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}

#[tokio::test]
async fn leader_ask_and_requester_guidance_never_claim_or_steer_a_worker() {
    registration::TEST_READY.scope((), requester_only()).await;
}

async fn requester_only() {
    let (state, _, stub, server) = guild::sync::tests::fixture().await;
    push(
        &state,
        1,
        "ask.created",
        json!({"id":id("ask"),"kind":"routing","state":"open","revision":1,
        "from":{"type":"member","id":id("mem")},"to":party(),"work_item_id":id("wrk")}),
    )
    .await;
    push(
        &state,
        2,
        "guidance.sent",
        json!({"id":id("gdn"),"to":id("agt"),"run_id":id("run"),
        "creator_ref":"opaque","state":"pending","work_item_id":id("wrk")}),
    )
    .await;
    let receipts = state
        .db
        .collection::<Document>(guild_event::COLLECTION_NAME);
    assert_eq!(
        receipts
            .count_documents(doc! {"route.ask":id("ask")})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        receipts
            .count_documents(doc! {"route.requester":true, "route.creator_hash":{"$type":"string","$ne":"opaque"}, "route.recipient_hash":{"$type":"string"}})
            .await
            .unwrap(),
        1
    );
    assert_eq!(jobs(&state.db).count_documents(doc! {}).await.unwrap(), 0);
    assert!(stub.claims.lock().unwrap().is_empty());
    assert_eq!(stub.reads.load(SeqCst), 0);
    server.abort();
    state.db.drop().await.unwrap();
}

#[test]
fn kit_status_and_run_loss_are_independent() {
    let error = |code, run_ended| guild_client::Error::Status {
        status: StatusCode::from_u16(code).unwrap(),
        run_ended,
        retry_after: None,
        request_id: None,
    };
    for code in [403, 404] {
        assert!(remote::ends(&error(code, false)))
    }
    for code in [409, 429, 503] {
        assert!(!remote::ends(&error(code, false)));
        assert!(remote::ends(&error(code, true)));
    }
}

#[tokio::test]
async fn late_guidance_is_not_hidden_by_a_newer_update() {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            let (held, session) = ready(&state).await;
            let driver = Driver::default();
            let (row, thread) = start(&state, &driver, &held, &session).await;
            response(db, &thread).await;
            push(
                &state,
                3,
                "work_item.updated",
                json!({"work_item":work(),"fields":["assignee"]}),
            )
            .await;
            input::deliver(&state, db, &row, &session, &driver)
                .await
                .unwrap();
            assert_eq!(stub.reads.load(SeqCst), 0);
            guidance(&state).await;
            for _ in 0..2 {
                let current = store::owned(db, &row).await.unwrap();
                input::deliver(&state, db, &current, &session, &driver)
                    .await
                    .unwrap();
            }
            assert_eq!(driver.steers.load(SeqCst), 2);
            assert_eq!(stub.reads.load(SeqCst), 1);
            assert_eq!(stub.taken.load(SeqCst), 1);
            assert_eq!(store::owned(db, &row).await.unwrap().inputs.len(), 2);
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}

#[tokio::test]
async fn transient_heartbeat_keeps_the_live_worker_epoch() {
    registration::TEST_READY.scope((), async {
        let (state,_,stub,server)=guild::sync::tests::fixture().await;
        let db = &state.db;
        let (held,mut session) = ready(&state).await;
        let (row,thread) = start(&state,&Driver::default(),&held,&session).await;
        session.next=tokio::time::Instant::now();
        stub.heartbeat_unavailable.store(true,SeqCst);
        let (tx,mut rx)=tokio::sync::watch::channel(session);
        tokio::select! {
            result=Box::pin(remote::Session::maintain(&state,db,&row,tx)) => panic!("renewal stopped, error {}",result.is_err()),
            result=tokio::time::timeout(Duration::from_secs(10),rx.changed())=>result.unwrap().unwrap(),
        }
        assert_eq!(stub.beats.load(SeqCst),3);
        check_turn(db,&thread).await.unwrap();
        assert_eq!(store::owned(db,&row).await.unwrap().epoch,row.epoch);
        server.abort();
        db.drop().await.unwrap();
    }).await
}

#[tokio::test]
async fn usage_sums_only_this_owner_and_turn_before_rounding() {
    use crate::models::{credits::Credits, usage_meter};
    registration::TEST_READY.scope((), async {
        let (state,owner,_,server)=guild::sync::tests::fixture().await;
        let db=&state.db;
        let (held,session)=ready(&state).await;
        let (row,thread)=start(&state,&Driver::default(),&held,&session).await;
        let turn=row.turn_id.as_deref().unwrap();
        let now=DateTime::now();
        let meter=|person:&str,turn_id:&str,pico| {
            let cost=Credits::from_pico(pico).unwrap();
            let id=Uuid::new_v4().to_string();
            doc!{"_id":&id,"transaction_id":&id,"billing_request_id":&id,
                "actor_user_id":person,"billing_owner_id":person,"service_id":"service","service_slug":"service",
                "turn_usage":{"conversation_id":&thread.id,"turn_id":turn_id,"agent_id":&row.agent_id},
                "layer":"platform","credential_class":"user_owned","metric":"tokens","lago_metric_code":"tokens",
                "status":"finalized","forwarded":true,"quantity":4_i64,"released":true,"attempt":1,"lago_acked":false,
                "created_at":now,"updated_at":now,"token_breakdown":{"prompt_tokens":3_i64,"completion_tokens":1_i64},
                "funding":{"settled":true,"total_charge":cost,"wallet_funded":cost,
                    "grant_funded":Credits::ZERO,"allowance_funded":Credits::ZERO}}
        };
        let rows = db.collection::<Document>(usage_meter::COLLECTION_NAME);
        rows.insert_many([meter(&owner,turn,1),meter(&owner,turn,999_999),
            meter("other",turn,2_000_000),meter(&owner,"other",4_000_000)]).await.unwrap();
        for _ in 0..2 {
            let usage=usage::snapshot(db,&row).await.unwrap().unwrap();
            assert_eq!((usage.input_tokens,usage.output_tokens,usage.spend_micros),(6,2,1));
        }
        assert_eq!(rows.count_documents(doc!{}).await.unwrap(),4);
        server.abort();
        db.drop().await.unwrap();
    }).await;
}
