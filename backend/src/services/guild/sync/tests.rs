use super::*;
use crate::{
    errors::AppError,
    models::{
        assistant_agent::AssistantAgent,
        guild_share::{Assignment, Tools},
        user::{self, UserType},
    },
    mw::auth::AuthMethod,
    services::{
        assistant_team_service as team, feature_flag_service as flags, guild,
        personal_erasure_service::local, service_account_service,
    },
    test_utils::{connect_transaction_test_database, test_app_state, test_auth_user, test_user},
};
use axum::{
    Json, Router,
    extract::{Request, State},
};
use serde_json::{Value, json};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

fn workspace() -> String {
    format!("wsp_{:026}", 1)
}
fn choice() -> registration::Choice {
    serde_json::from_value(json!({"workspace_id":workspace()})).unwrap()
}

pub(in crate::services::guild) async fn setup() -> (AppState, String, AssistantAgent) {
    let db = connect_transaction_test_database("guild_registration").await;
    guild::ensure_indexes(&db).await.unwrap();
    let owner = Uuid::new_v4().to_string();
    db.collection::<user::User>(user::COLLECTION_NAME)
        .insert_one(test_user(&owner, UserType::Person))
        .await
        .unwrap();
    let agent = team::ensure_nyxbot(&db, &owner).await.unwrap();
    (test_app_state(db), owner, agent)
}

pub(in crate::services::guild) async fn flags_on(db: &Database) {
    for key in [
        flags::NYXAGENT_ENGINE_FLAG_KEY,
        flags::ASSISTANT_GUILD_FLAG_KEY,
    ] {
        let now = bson::DateTime::now();
        db.collection::<bson::Document>("feature_flag_overrides")
            .insert_one(doc! {"_id":key,"flag_key":key,"target_kind":"global",
            "enabled":true,"created_at":now,"updated_at":now,"updated_by":"test"})
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn personal_first_party_only_and_no_implicit_consent() {
    let (mut state, owner, agent) = setup().await;
    state.guild = Some(Arc::new(guild::configured()));
    let auth = test_auth_user(&owner);
    let db = &state.db;
    let status = registration::get(db, &auth, &agent.id)
        .await
        .unwrap()
        .single;
    assert!(!status.enabled && status.tools == Tools::Off && status.workspace_id.is_none());
    let other = Uuid::new_v4().to_string();
    db.collection::<user::User>(user::COLLECTION_NAME)
        .insert_one(test_user(&other, UserType::Person))
        .await
        .unwrap();
    assert!(matches!(
        registration::get(db, &test_auth_user(&other), &agent.id).await,
        Err(AppError::NotFound(_))
    ));
    assert!(matches!(
        registration::update(&state, &test_auth_user(&other), &agent.id, Some(choice())).await,
        Err(AppError::NotFound(_))
    ));
    for method in [AuthMethod::ApiKey, AuthMethod::Delegated] {
        let mut caller = test_auth_user(&owner);
        caller.auth_method = method;
        assert!(
            registration::update(&state, &caller, &agent.id, None)
                .await
                .is_err()
        );
    }
    assert!(!registration::enabled(db, &owner).await.unwrap());
    flags_on(db).await;
    assert!(!registration::enabled(db, &owner).await.unwrap());
    assert!(matches!(
        registration::update(&state, &auth, &agent.id, Some(choice())).await,
        Err(AppError::NotFound(_))
    ));
    db.collection::<bson::Document>(user::COLLECTION_NAME)
        .update_one(doc! {"_id":&owner}, doc! {"$set":{"user_type":"org"}})
        .await
        .unwrap();
    assert!(matches!(
        registration::get(db, &auth, &agent.id).await,
        Err(AppError::NotFound(_))
    ));
    assert_eq!(
        db.collection::<Share>(COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    assert!(
        serde_json::from_value::<registration::Choice>(
            json!({"workspace_id":workspace(),"owner":"other"})
        )
        .is_err()
    );
    db.drop().await.unwrap();
}

#[derive(Default)]
pub(crate) struct Stub {
    pub(in crate::services::guild) worker: Arc<guild::worker::tests::Remote>,
    owner: String,
    second: Mutex<Option<String>>,
    principal: String,
    runtime: String,
    puts: Mutex<Vec<Value>>,
    archived: Mutex<Vec<String>>,
    started: Notify,
    resume: Notify,
    hold: AtomicBool,
    pub(crate) active: AtomicBool,
    manage_only: AtomicBool,
    requests: std::sync::atomic::AtomicUsize,
    manage: AtomicBool,
    pub(crate) enabled: AtomicBool,
    organization: AtomicBool,
    wrong_owner: AtomicBool,
    removed: AtomicBool,
    members_read: AtomicBool,
    second_workspace: AtomicBool,
    streaming: AtomicBool,
    pub(crate) wrong_identity: AtomicBool,
    pub(crate) lose_reply: AtomicBool,
    suspended: AtomicBool,
    resumed: Mutex<Vec<String>>,
}

impl Stub {
    pub(crate) fn stop_workspace(&self, stopped: bool) {
        self.worker.stopped.store(stopped, Ordering::SeqCst);
    }

    pub(crate) fn list_specialist(&self, agent: &str, access: Assignment, state: &str) {
        self.worker
            .shared
            .store(access == Assignment::Workspace, Ordering::SeqCst);
        let now = Utc::now().to_rfc3339();
        *self.worker.agent.lock().unwrap() = agent.to_owned();
        self.worker
            .archived_agent
            .store(state == "archived", Ordering::SeqCst);
        self.worker.part_data.lock().unwrap().insert(
            format!("/v1/workspaces/{}/agents",workspace()),
            json!({"items":[{"id":format!("agt_{:026}",1),"revision":1,"runtime_id":self.runtime,"external_id":agent,
                "name":"editor","description":"","owner":{"type":"member","id":self.worker.owner_member()},
                "access":access,"state":state,"enabled":state == "active","max_concurrent_runs":1,"active_runs":0,
                "capabilities":[],"skills":[],"created_at":now,"updated_at":now}]}),
        );
    }
}

// Use the pinned kit over loopback. The stub accepts locally issued test
// tokens, splits both directory scans across pages and can hold a PUT open.
async fn respond(State(stub): State<Arc<Stub>>, req: Request) -> Json<Value> {
    let other = format!("wsp_{:026}", 2);
    let wsp = if req.uri().path().contains(&other) {
        other.clone()
    } else {
        workspace()
    };
    let runtime = &stub.runtime;
    let member = stub.worker.owner_member();
    let active = stub.active.load(Ordering::SeqCst) && !stub.worker.departed.load(Ordering::SeqCst);
    let role = if stub.worker.viewer.load(Ordering::SeqCst) {
        "viewer"
    } else {
        "member"
    };
    let state = if stub.worker.archived_workspace.load(Ordering::SeqCst) {
        "archived"
    } else {
        "active"
    };
    let now = "2026-12-22T10:00:00Z";
    let path = req.uri().path().to_owned();
    let next = req.uri().query().is_some_and(|q| q.contains("cursor=next"));
    assert!(req.headers().get("authorization").is_some());
    let result = if path == "/v1/people/workspaces" {
        let mut places = if active && !stub.worker.organization_lost.load(Ordering::SeqCst) {
            let owner = if let Some(org) = stub.worker.workspace_org.lock().unwrap().as_deref() {
                json!({"type":"organization","id":org})
            } else if stub.worker.organization_owner.load(Ordering::SeqCst) {
                json!({"type":"organization","id":stub.owner})
            } else {
                json!({"type":"person","id":stub.owner})
            };
            vec![
                json!({"id":wsp,"name":"Test","state":state,"role":role,"entered":true,
                "owner":owner}),
            ]
        } else {
            vec![]
        };
        if stub.second_workspace.load(Ordering::SeqCst) {
            places.push(json!({"id":other,"name":"Studio","state":"active","role":role,"entered":true,"owner":{"type":"person","id":stub.owner}}));
        }
        json!({"can_create_for":[],"workspaces":places})
    } else if path == "/v1/me" {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let claims = req.headers()["authorization"]
            .to_str()
            .ok()
            .and_then(|s| s.split('.').nth(1))
            .and_then(|s| URL_SAFE_NO_PAD.decode(s).ok())
            .and_then(|v| serde_json::from_slice::<Value>(&v).ok());
        if claims.is_some_and(|c| c["purpose"] == "workspace_facts" && c["sub"] == stub.owner) {
            let mut memberships = vec![];
            if active && !stub.worker.organization_lost.load(Ordering::SeqCst) {
                memberships.push(json!({"workspace_id":wsp,"workspace_name":"Test","member_id":member,"role":role}));
            }
            if stub.second_workspace.load(Ordering::SeqCst) {
                memberships.push(json!({"workspace_id":other,"workspace_name":"Studio","member_id":member,"role":role}));
            }
            json!({"subject":stub.owner,"person_present":false,"memberships":memberships})
        } else {
            json!({"subject":stub.principal,"person_present":false,"memberships":[],"runtimes":[runtime]})
        }
    } else if path == format!("/v1/runtimes/{runtime}") {
        json!({"id":runtime,"principal":stub.principal,"owner_subject":stub.owner,"revision":1,"name":"Test",
            "state":"active","visibility":"public","delivery":if stub.streaming.load(Ordering::SeqCst) {
                json!({"type":"stream"})
            } else {json!({"type":"push","url":"https://example.test/events"})},
            "created_at":now,"updated_at":now})
    } else {
        assert_eq!(req.headers()["acting-as"].to_str().unwrap(), runtime);
        if path == format!("/v1/runtimes/{runtime}/connections") {
            if !next {
                return Json(json!({"items":[],"next_cursor":"next"}));
            }
            let mut scopes = if stub.manage_only.load(Ordering::SeqCst) {
                vec![]
            } else {
                vec!["work_perform", "work_create"]
            };
            if stub.manage.load(Ordering::SeqCst) {
                scopes.push("agents_manage");
            }
            let items: Vec<_> = [wsp, other]
                .into_iter()
                .map(|ws| {
                    json!({"workspace_id":ws,"runtime_id":runtime,"revision":1,"scopes":scopes,
                "delivery_state":if ws==workspace() && stub.suspended.load(Ordering::SeqCst) {"suspended"}else{"healthy"},
                "acknowledged":"0000000000000000000","created_at":now})
                })
                .collect();
            json!({"items":items})
        } else if path == format!("/v1/workspaces/{wsp}") {
            if wsp == other && stub.worker.other_unreadable.load(Ordering::SeqCst) {
                return Json(json!({"malformed":true}));
            }
            let stopped = stub
                .worker
                .stopped
                .load(Ordering::SeqCst)
                .then(|| json!({"at":now,"reason":"Maintenance"}));
            let owner = match stub
                .worker
                .workspace_org
                .lock()
                .unwrap()
                .as_deref()
                .filter(|_| wsp != other)
            {
                Some(id) => json!({"type":"organization","id":id}),
                None if stub.organization.load(Ordering::SeqCst)
                    || stub.worker.organization_owner.load(Ordering::SeqCst) =>
                {
                    json!({"type":"organization","id":stub.owner})
                }
                None => json!({"type":"person","id":stub.owner}),
            };
            json!({"id":wsp,"revision":1,"name":if wsp==other{"Studio"}else{"Test"},"owner":owner,"stopped":stopped,
                "coordinator":if wsp == other && stub.worker.split_coordinator.load(Ordering::SeqCst) { Some(format!("agt_{:026}", 2)) } else { stub.worker.coordinator.lock().unwrap().clone() },
                "state":state,"key_prefix":"T","escalation_contact":member,"spend_unit":"credit",
                "limits":{},"created_at":now,"updated_at":now})
        } else if path == format!("/v1/workspaces/{wsp}/members") {
            if req.uri().query().is_some_and(|q| q.contains("cursor=tail")) {
                return Json(json!({"malformed":true}));
            }
            stub.members_read.store(true, Ordering::SeqCst);
            if !next {
                stub.worker.member_reads.fetch_add(1, Ordering::SeqCst);
                return Json(json!({"items":[],"next_cursor":"next"}));
            }
            let mut items = vec![
                json!({"id":member,"revision":1,"subject":stub.owner,"display_name":"Test",
                "role":role,"effective_role":role,"active":active,"created_at":now}),
            ];
            if let Some(subject) = stub.second.lock().unwrap().as_deref() {
                items.push(json!({"id":format!("mem_{:026}",2),"revision":1,"subject":subject,"display_name":"Second","role":"member","effective_role":"member","active":true,"created_at":now}));
            }
            for (index, subject) in stub.worker.reviewers.lock().unwrap().iter().enumerate() {
                items.push(
                    json!({"id":format!("mem_{:026}",index+3),"revision":1,"subject":subject,
                    "display_name":"Reviewer","role":"member","effective_role":"member","active":true,"created_at":now}),
                );
            }
            if let Some(name) = stub.worker.owner_display.lock().unwrap().as_deref() {
                items.push(json!({"id":format!("mem_{:026}",2),"revision":1,"subject":"other","display_name":name,"role":"member","effective_role":"member","active":true,"created_at":now}));
            }
            json!({"items":items,"next_cursor":stub.worker.fail_member_tail.load(Ordering::SeqCst).then_some("tail")})
        } else {
            assert_eq!(req.method(), "PUT");
            let external = path
                .strip_prefix(&format!("/v1/workspaces/{wsp}/runtimes/{runtime}/agents/"))
                .unwrap();
            let body: Value = serde_json::from_slice(
                &axum::body::to_bytes(req.into_body(), 64 * 1024)
                    .await
                    .unwrap(),
            )
            .unwrap();
            if wsp == other {
                stub.second_workspace.store(true, Ordering::SeqCst);
            }
            stub.puts.lock().unwrap().push(body.clone());
            if body["owner"]["id"] == stub.owner || body["owner"]["type"] == "workspace" {
                stub.worker
                    .archived_agent
                    .store(body["state"] == "archived", Ordering::SeqCst);
            }
            if stub.hold.swap(false, Ordering::SeqCst) {
                stub.started.notify_one();
                stub.resume.notified().await;
            }
            let index = if body["owner"]["id"] == stub.owner
                || (body["owner"]["type"] == "workspace"
                    && stub.worker.organization_owner.load(Ordering::SeqCst))
            {
                1
            } else {
                2
            };
            let member = if index == 1 {
                member
            } else {
                format!("mem_{index:026}")
            };
            let owner = if body["owner"]["type"] == "workspace"
                && !stub.wrong_owner.load(Ordering::SeqCst)
            {
                json!({"type":"workspace"})
            } else {
                json!({"type":"member","id":member})
            };
            json!({"id":format!("agt_{index:026}"),"revision":1,"runtime_id":runtime,
                "external_id":if stub.wrong_identity.load(Ordering::SeqCst) {"other"} else {external},
                "name":body["name"],"description":body["description"],"owner":owner,
                "access":body["access"],"state":if stub.removed.load(Ordering::SeqCst){json!("archived")}else{body["state"].clone()},"enabled":stub.enabled.load(Ordering::SeqCst),
                "removed":stub.removed.load(Ordering::SeqCst).then(||json!({"at":now,"on_restore":body["state"]})),
                "max_concurrent_runs":body["max_concurrent_runs"],"active_runs":0,"capabilities":[],"supports":body.get("supports").cloned().unwrap_or(json!([])),"model":body["model"],"skills":body["skills"],"created_at":now,"updated_at":now})
        }
    };
    Json(result)
}

pub(crate) async fn serve(
    state: &mut AppState,
    owner: &str,
) -> (Arc<Stub>, tokio::task::JoinHandle<()>) {
    let (sa, secret) = service_account_service::create_service_account(
        &state.db,
        "Guild test",
        None,
        "openid",
        &[],
        None,
        owner,
    )
    .await
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = guild::config::tests::service_config(
        sa.client_id,
        secret,
        format!("http://{}", listener.local_addr().unwrap())
            .parse()
            .unwrap(),
    );
    let stub = Arc::new(Stub {
        owner: owner.into(),
        principal: sa.id,
        runtime: config.runtime_id.clone(),
        active: AtomicBool::new(true),
        enabled: AtomicBool::new(true),
        manage: AtomicBool::new(true),
        ..Default::default()
    });
    state.guild = Some(Arc::new(config));
    let app = Router::new().fallback(dispatch).with_state(stub.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    flags_on(&state.db).await;
    (stub, server)
}

async fn dispatch(State(stub): State<Arc<Stub>>, req: Request) -> axum::response::Response {
    use axum::response::IntoResponse;
    stub.requests.fetch_add(1, Ordering::SeqCst);
    if req.method() == "GET" {
        if req.uri().path().ends_with("/members") && stub.manage_only.load(Ordering::SeqCst) {
            return (axum::http::StatusCode::FORBIDDEN,Json(json!({"type":"about:blank","title":"Forbidden","status":403,"code":"forbidden","detail":"","request_id":"test"}))).into_response();
        }
        let status = stub.worker.workspace_read_status.load(Ordering::SeqCst);
        if status != 0 && req.uri().path().ends_with(&format!("wsp_{:026}", 3)) {
            stub.worker
                .failed_workspace_reads
                .fetch_add(1, Ordering::SeqCst);
            return axum::http::StatusCode::from_u16(status as u16)
                .unwrap()
                .into_response();
        }
        let mut fault = stub.worker.fail_read.lock().unwrap();
        if let Some((suffix, status)) = fault.as_ref()
            && req.uri().path().ends_with(suffix)
            && (suffix == "/connections"
                || req
                    .headers()
                    .get("acting-as")
                    .is_some_and(|actor| actor == &guild::worker::tests::id("agt")))
        {
            let status = *status;
            *fault = None;
            return axum::http::StatusCode::from_u16(status)
                .unwrap()
                .into_response();
        }
    }
    if req.method() == "POST"
        && req.uri().path().ends_with("/resume")
        && req.uri().path().contains(&stub.runtime)
    {
        assert_eq!(req.headers()["acting-as"], stub.runtime);
        assert!(req.headers().contains_key("idempotency-key"));
        stub.resumed
            .lock()
            .unwrap()
            .push(req.uri().path().to_owned());
        stub.resume.notify_one();
        return Json(
            json!({"workspace_id":workspace(),"runtime_id":stub.runtime,"revision":2,
            "scopes":["work_perform","work_create"],"delivery_state":"healthy",
            "acknowledged":"0000000000000000000","created_at":"2026-12-22T10:00:00Z"}),
        )
        .into_response();
    }
    if stub.worker.handles(&req) {
        return stub.worker.respond(req, &stub.runtime).await;
    }
    if req.method() == "DELETE" {
        stub.archived
            .lock()
            .unwrap()
            .push(req.uri().path().to_string());
        return axum::http::StatusCode::NO_CONTENT.into_response();
    }
    let put = req.method() == "PUT";
    let reply = respond(State(stub.clone()), req).await;
    if put && stub.lose_reply.swap(false, Ordering::SeqCst) {
        return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    reply.into_response()
}

pub(in crate::services::guild) async fn fixture() -> (
    AppState,
    String,
    Arc<guild::worker::tests::Remote>,
    tokio::task::JoinHandle<()>,
) {
    let (mut state, owner, agent) = setup().await;
    let (remote, server) = publish_fixture(&mut state, &owner, &agent.id).await;
    (state, owner, remote, server)
}

pub(in crate::services::guild) async fn publish_fixture(
    state: &mut AppState,
    owner: &str,
    agent: &str,
) -> (
    Arc<guild::worker::tests::Remote>,
    tokio::task::JoinHandle<()>,
) {
    let (stub, server) = serve(state, owner).await;
    registration::update(state, &test_auth_user(owner), agent, Some(choice()))
        .await
        .unwrap();
    assert!(one(state, &stub.runtime).await.unwrap());
    let remote = stub.worker.clone();
    *remote.agent.lock().unwrap() = agent.into();
    (remote, server)
}

#[tokio::test]
async fn person_removal_racing_publication_settles_without_a_retry() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (mut state, owner, agent) = setup().await;
                let (stub, server) = serve(&mut state, &owner).await;
                stub.removed.store(true, Ordering::SeqCst);
                registration::update(&state, &test_auth_user(&owner), &agent.id, Some(choice()))
                    .await
                    .unwrap();
                assert!(one(&state, &stub.runtime).await.unwrap());
                let row: Share = state
                    .db
                    .collection(COLLECTION_NAME)
                    .find_one(doc! {"agent_id":&agent.id})
                    .await
                    .unwrap()
                    .unwrap();
                assert!(row.status == Status::Disabled && row.may_be_live && row.due_at.is_none());
                assert!(!one(&state, &stub.runtime).await.unwrap());
                assert_eq!(stub.puts.lock().unwrap().len(), 1);
                *stub.worker.agent.lock().unwrap() = agent.id.clone();
                stub.worker.archived_agent.store(true, Ordering::SeqCst);
                stub.worker.removed_agent.store(true, Ordering::SeqCst);
                let shares = state.db.collection::<Share>(COLLECTION_NAME);
                shares
                    .update_one(doc! {"agent_id":&agent.id}, dirty())
                    .await
                    .unwrap();
                assert!(one(&state, &stub.runtime).await.unwrap());
                let current = shares
                    .find_one(doc! {"agent_id":&agent.id})
                    .await
                    .unwrap()
                    .unwrap();
                assert!(
                    current.status == Status::Disabled
                        && current.may_be_live
                        && current.due_at.is_none()
                );
                assert_eq!(stub.puts.lock().unwrap().len(), 1);
                stub.worker.archived_agent.store(false, Ordering::SeqCst);
                stub.worker.removed_agent.store(false, Ordering::SeqCst);
                stub.removed.store(false, Ordering::SeqCst);
                shares
                    .update_one(doc! {"agent_id":&agent.id}, dirty())
                    .await
                    .unwrap();
                assert!(one(&state, &stub.runtime).await.unwrap());
                let restored = shares
                    .find_one(doc! {"agent_id":&agent.id})
                    .await
                    .unwrap()
                    .unwrap();
                assert!(restored.status == Status::Active);
                assert_eq!(stub.puts.lock().unwrap().len(), 2);
                server.abort();
                state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn workspace_sharing_rechecks_a_lost_connection_but_never_replays_stale_consent() {
    registration::TEST_READY.scope((), Box::pin(async {
        let (state, owner, remote, server) = fixture().await;
        let agent = remote.agent.lock().unwrap().clone();
        let auth = test_auth_user(&owner);
        let edit = || serde_json::from_value(json!({"workspace_id":workspace(),"generation":1,"description":"Updated"})).unwrap();
        *remote.fail_read.lock().unwrap() = Some(("/connections".into(),401));
        registration::update(&state,&auth,&agent,Some(edit())).await.unwrap();
        assert!(remote.fail_read.lock().unwrap().is_none());
        assert!(matches!(registration::update(&state,&auth,&agent,Some(edit())).await,
            Err(AppError::Conflict(reason)) if reason.contains("Reopen sharing and review the new settings")));
        let saved = registration::get(&state.db,&auth,&agent).await.unwrap().single;
        assert_eq!(saved.generation,2);
        assert_eq!(saved.description.as_deref(),Some("Updated"));
        server.abort();
        state.db.drop().await.unwrap();
    })).await;
}

#[tokio::test]
async fn workspace_tool_listing_is_local_and_skips_unavailable_coordinator_questions() {
    use crate::services::{assistant_acknowledgement_service as acks, assistant_nyxagent as chat};
    registration::TEST_READY
        .scope((), async {
            crate::test_utils::init_test_audit_chain_hmac_key();
            let (mut state, owner, agent) = setup().await;
            let (stub, server) = serve(&mut state, &owner).await;
            registration::update(&state, &test_auth_user(&owner), &agent.id, Some(choice()))
                .await
                .unwrap();
            assert!(one(&state, &stub.runtime).await.unwrap());
            *stub.worker.agent.lock().unwrap() = agent.id;
            *stub.worker.coordinator.lock().unwrap() = Some(format!("agt_{:026}", 2));
            let mut input = crate::handlers::assistant_team::event_turn("");
            input.origin = crate::models::assistant_conversation::TurnOrigin::User;
            input.conversation_id = None;
            input.text = "List workspaces".into();
            input.owner_instruction_source = Some(chat::OwnerInstructionSource::FirstPartyOwner);
            let thread = Box::pin(chat::begin_turn(
                &state.db,
                &owner,
                input,
                &state.encryption_keys,
            ))
            .await
            .unwrap();
            let auth = acks::chat_for_conversation(&state.db, &thread)
                .await
                .unwrap()
                .unwrap();
            stub.requests.store(0, Ordering::SeqCst);
            let tools = Box::pin(crate::handlers::mcp_transport::chat_tool_service(
                &state.db, &auth, false,
            ))
            .await;
            assert_eq!(stub.requests.load(Ordering::SeqCst), 0);
            assert!(
                tools
                    .endpoints
                    .iter()
                    .any(|e| e.name == "guild_list_contacts")
            );
            assert!(
                !tools
                    .endpoints
                    .iter()
                    .any(|e| e.name == "guild_ask_coordinator")
            );

            let (list, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
                &state,
                &auth,
                "nyxid__guild_list_workspaces",
                &json!({}),
            ))
            .await;
            assert!(!error);
            assert_eq!(list["workspaces"][0]["name"], "Test");
            let advice = list["communication"].as_str().unwrap();
            assert!(advice.contains("nyxid__guild_list_contacts"));
            assert!(!advice.contains("nyxid__guild_ask_coordinator"));
            server.abort();
            state.db.drop().await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn organization_binding_uses_only_the_matching_workspace_owner() {
    use crate::models::guild_share::{Assignment, OrganizationConsent, OwnerKind};
    use guild_client::contract::runtime::AgentOwner;

    let (mut state, subject, agent) = setup().await;
    let (stub, server) = serve(&mut state, &subject).await;
    let directory = Directory::connect(&state).await.ok().unwrap();
    let ws = WorkspaceId::try_from(workspace()).unwrap();
    let verify = |subject: String| {
        let directory = &directory;
        let ws = ws.clone();
        async move {
            directory
                .binding(ws, &subject, OwnerKind::Organization)
                .await
        }
    };
    // Matching a person ID, even exactly, does not establish organization ownership.
    assert!(verify(subject.clone()).await.is_err());
    stub.organization.store(true, Ordering::SeqCst);
    assert!(verify(Uuid::new_v4().to_string()).await.is_err());
    let binding = verify(subject.clone()).await.ok().flatten().unwrap();
    assert!(binding.publish && binding.owner == AgentOwner::Workspace);
    assert!(!stub.members_read.load(Ordering::SeqCst));

    let now = bson::DateTime::now();
    let mut share: Share = bson::from_document(doc! {"_id":"share","agent_id":agent.id,
    "user_id":&subject,"workspace_id":workspace(),"runtime_id":&stub.runtime,
    "member_id":format!("mem_{:026}",1),"desired":true,"status":"pending","generation":1_i64,"may_be_live":false,
    "created_at":now,"updated_at":now})
    .unwrap();
    assert_eq!(share.owner_kind(), OwnerKind::Person);
    assert!(
        !bson::to_document(&share)
            .unwrap()
            .contains_key("organization")
    );
    assert!(!binding.matches(&share));
    share.organization = Some(OrganizationConsent {
        model_route: None,
        mode: Default::default(),
        requires_confirmation: false,
        grant_digest: None,
        publication_id: None,
        public_skills: vec![],
    });
    assert!(!binding.matches(&share));
    share.member_id.clear();
    share.access = Assignment::Workspace;
    let stored = bson::to_document(&share).unwrap();
    assert_eq!(stored.get_str("member_id").unwrap(), "");
    assert_eq!(
        stored
            .get_document("organization")
            .unwrap()
            .get_str("mode")
            .unwrap(),
        "nyxmode"
    );
    let mut share: Share = bson::from_document(stored).unwrap();
    assert!(binding.matches(&share));
    // A reader alone cannot make the existing personal publisher expose it.
    assert!(local_card(&state.db, &share).await.unwrap().is_none());
    let profile = Card {
        name: "Atlas".into(),
        description: "Research".into(),
        model: None,
        skills: vec![],
    };
    assert!(
        directory
            .put(&share, &binding, Some(&profile), false, 1)
            .await
            .is_ok()
    );
    let body = stub.puts.lock().unwrap()[0].clone();
    assert_eq!(body["owner"], json!({"type":"workspace"}));
    assert_eq!(body["access"], "workspace");
    assert!(body["resources"].is_null() || body["resources"] == json!([]));
    assert!(!body.to_string().contains(&subject));
    stub.wrong_owner.store(true, Ordering::SeqCst);
    assert!(
        directory
            .put(&share, &binding, Some(&profile), false, 1)
            .await
            .is_err()
    );
    stub.wrong_owner.store(false, Ordering::SeqCst);
    share.organization.as_mut().unwrap().requires_confirmation = true;
    assert!(
        directory
            .put(&share, &binding, Some(&profile), false, 1)
            .await
            .is_err()
    );
    share.organization.as_mut().unwrap().requires_confirmation = false;
    stub.worker.stopped.store(true, Ordering::SeqCst);
    let stopped = verify(subject).await.ok().flatten().unwrap();
    assert!(
        directory
            .put(&share, &stopped, Some(&profile), false, 1)
            .await
            .is_err()
    );
    assert_eq!(stub.puts.lock().unwrap().len(), 2);
    assert!(directory.archive(&share, &stopped).await.is_ok());
    assert_eq!(stub.archived.lock().unwrap().len(), 1);
    server.abort();
    state.db.drop().await.unwrap();
}

#[test]
fn legacy_receipts_are_personal_and_preserve_their_wire_format() {
    use crate::models::{guild_answer::Job, guild_run::Run, guild_share::OwnerKind};
    let mut row = doc! {"_id":"job","user_id":"owner","agent_id":"agent","runtime_id":"runtime",
    "workspace_id":"workspace","remote_id":"remote","generation":1_i64,"ask":"ask","revision":1_i64,
    "item":"item","root":"root","offer":1_i64,"event_id":"event","sequence":1_i64,
    "created_at":bson::DateTime::now(),"phase":"pending","epoch":0_i64};
    let run: Run = bson::from_document(row.clone()).unwrap();
    let job: Job = bson::from_document(row.clone()).unwrap();
    assert!(run.owner_kind.is_person() && job.owner_kind.is_person());
    for d in [
        bson::to_document(&job).unwrap(),
        bson::to_document(&run).unwrap(),
    ] {
        assert!(!d.contains_key("owner_kind"));
    }
    row.insert("owner_kind", "organization");
    assert_eq!(
        bson::from_document::<Job>(row.clone()).unwrap().owner_kind,
        OwnerKind::Organization
    );
    assert_eq!(
        bson::from_document::<Run>(row.clone()).unwrap().owner_kind,
        OwnerKind::Organization
    );
    row.insert("owner_kind", "unsupported");
    assert!(bson::from_document::<Job>(row.clone()).is_err());
    assert!(bson::from_document::<Run>(row).is_err());
}

#[tokio::test]
async fn workspace_organization_records_are_outside_a_members_export_and_erasure() {
    use crate::models::{guild_answer, guild_link, guild_run};
    use crate::services::{account_export_service, personal_data_registry};

    let (state, member, _) = setup().await;
    let db = &state.db;
    let organization = Uuid::new_v4().to_string();
    for name in [
        COLLECTION_NAME,
        guild_run::COLLECTION_NAME,
        guild_answer::COLLECTION_NAME,
        guild_link::COLLECTION_NAME,
    ] {
        let rows = db.collection::<bson::Document>(name);
        let mut row =
            doc! {"_id":"organization","user_id":&organization,"workspace_id":"w","agent_id":"a"};
        if name == COLLECTION_NAME {
            row.extend(
                doc! {"organization":{"mode":"nyxmode","requires_confirmation":false},
                "member_id":"","may_be_live":true},
            );
        } else {
            row.insert("owner_kind", "organization");
        }
        rows.insert_one(row).await.unwrap();
        rows.insert_one(doc! {"_id":"personal","user_id":&member,"agent_id":"b","workspace_id":"w2",
            "runtime_id":"other","ask":"other","creator_ref":"other","conversation_id":"other","turn_id":"other"}).await.unwrap();
        let export = account_export_service::owner_filter(
            personal_data_registry::find(name).unwrap(),
            &member,
        )
        .unwrap();
        let erase = local::inventory(&member)
            .into_iter()
            .find(|(n, _)| *n == name)
            .unwrap()
            .1;
        for selector in [export, erase] {
            let selected = rows
                .find(selector)
                .await
                .unwrap()
                .try_collect::<Vec<_>>()
                .await
                .unwrap();
            assert_eq!(selected.len(), 1);
            assert_eq!(selected[0].get_str("_id").unwrap(), "personal");
        }
    }
    assert!(cleanup_clear(db, &member).await);
    assert!(!cleanup_clear(db, &organization).await);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn fleet_support_does_not_replace_local_configuration_or_consent() {
    use crate::services::security_readiness_service as readiness;

    let (mut configured, owner, agent) = setup().await;
    let mut offline = configured.clone();
    offline.guild = None;
    let (stub, server) = serve(&mut configured, &owner).await;
    let db = &configured.db;
    let auth = test_auth_user(&owner);
    readiness::ready_test_replica(db).await;
    let older = readiness::overlapping_test_replica(db).await;
    readiness::remove_test_replica_capability(db, &older, guild::VALUES_READINESS).await;
    readiness::remove_test_replica_capability(db, &older, guild::CARD_READINESS).await;
    readiness::remove_test_replica_capability(db, &older, guild::ASSIGNMENT_READINESS).await;
    assert!(
        !registration::get(db, &auth, &agent.id)
            .await
            .unwrap()
            .single
            .can_choose_access
    );
    let wider = serde_json::from_value(
        json!({"workspace_id":workspace(),"generation":0,"access":"workspace"}),
    )
    .unwrap();
    assert!(
        registration::update(&configured, &auth, &agent.id, Some(wider))
            .await
            .is_err()
    );
    assert!(registration::enabled(db, &owner).await.unwrap());
    assert!(
        !registration::get(db, &auth, &agent.id)
            .await
            .unwrap()
            .single
            .can_describe
    );
    let edit =
        serde_json::from_value(json!({"workspace_id":workspace(),"description":"Role"})).unwrap();
    assert!(matches!(
        registration::update(&configured, &auth, &agent.id, Some(edit)).await,
        Err(AppError::Conflict(_))
    ));
    assert!(matches!(
        registration::update(&offline, &auth, &agent.id, Some(choice())).await,
        Err(AppError::NotFound(_))
    ));
    let initial = registration::get(db, &auth, &agent.id)
        .await
        .unwrap()
        .single;
    assert!(!initial.enabled);
    assert!(!one(&configured, &stub.runtime).await.unwrap());
    registration::update(&configured, &auth, &agent.id, Some(choice()))
        .await
        .unwrap();
    assert!(one(&configured, &stub.runtime).await.unwrap());
    let shared = registration::get(db, &auth, &agent.id)
        .await
        .unwrap()
        .single;
    assert!(shared.enabled && shared.status == Status::Active);
    assert!(!shared.can_show_details);
    assert!(
        stub.puts
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .get("supports")
            .is_none()
    );
    registration::TEST_READY
        .scope((), async {
            check_local(db, &stub.runtime).await.unwrap();
            assert!(one(&configured, &stub.runtime).await.unwrap());
            assert_eq!(
                stub.puts.lock().unwrap().last().unwrap()["supports"],
                json!(["expected_values"])
            );
        })
        .await;
    check_local(db, &stub.runtime).await.unwrap();
    assert!(one(&configured, &stub.runtime).await.unwrap());
    assert!(
        stub.puts
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .get("supports")
            .is_none()
    );
    // An earlier decision remains stored if an older reader rejoins.
    db.collection::<Share>(COLLECTION_NAME)
        .update_one(
            doc! {"agent_id":&agent.id},
            doc! {"$set":{"show_model":true,"show_skills":true}},
        )
        .await
        .unwrap();
    db.collection::<AssistantAgent>(assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&agent.id},
            doc! {"$set":{"skills":[{"name":"Design","source":"ornn",
            "skill_id":"private","sha256":"private","version":"1"}]}},
        )
        .await
        .unwrap();
    replay(db, &stub.runtime).await.unwrap();
    assert!(one(&configured, &stub.runtime).await.unwrap());
    let body = stub.puts.lock().unwrap().last().unwrap().clone();
    assert!(body.get("model").is_none());
    assert_eq!(body["skills"], json!([]));
    server.abort();
    readiness::stop_test_replica(db).await;
    db.drop().await.unwrap();
}

#[tokio::test]
async fn token_single_flight_and_late_unauthorized_reply() {
    let (mut state, owner, _) = setup().await;
    let (stub, server) = serve(&mut state, &owner).await;
    let tokens = state
        .db
        .collection::<bson::Document>(crate::models::service_account_token::COLLECTION_NAME);
    let (a, b) = tokio::join!(Directory::connect(&state), Directory::connect(&state));
    let old = a.ok().unwrap();
    assert!(b.is_ok());
    assert_eq!(stub.requests.load(Ordering::SeqCst), 2);
    assert_eq!(tokens.count_documents(doc! {}).await.unwrap(), 1);
    let error = guild_client::Error::Status {
        status: reqwest::StatusCode::UNAUTHORIZED,
        retry_after: None,
        request_id: None,
        run_ended: false,
    };
    old.rejected(&error);
    assert!(Directory::connect(&state).await.is_ok());
    old.rejected(&error);
    assert!(Directory::connect(&state).await.is_ok());
    assert_eq!(stub.requests.load(Ordering::SeqCst), 4);
    assert_eq!(tokens.count_documents(doc! {}).await.unwrap(), 2);
    let config = Arc::get_mut(state.guild.as_mut().unwrap()).unwrap();
    config.service_account_id.push('x');
    assert!(Directory::connect(&state).await.is_err());
    server.abort();
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn workspace_runtime_verification_expires_and_does_not_cache_failures() {
    let (mut state, owner, _) = setup().await;
    let (stub, server) = serve(&mut state, &owner).await;
    assert!(Directory::connect(&state).await.is_ok());
    stub.streaming.store(true, Ordering::SeqCst);
    tokio::time::pause();
    tokio::time::advance(guild::limits::RUNTIME_CHECK_INTERVAL).await;
    tokio::time::resume();
    assert!(Directory::connect(&state).await.is_err());
    stub.streaming.store(false, Ordering::SeqCst);
    assert!(Directory::connect(&state).await.is_ok());
    assert_eq!(stub.requests.load(Ordering::SeqCst), 6);
    server.abort();
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn workspace_client_rechecks_a_changed_runtime_address_or_secret() {
    let (mut state, owner, _) = setup().await;
    let (stub, server) = serve(&mut state, &owner).await;
    assert!(Directory::connect(&state).await.is_ok());
    let config = Arc::get_mut(state.guild.as_mut().unwrap()).unwrap();
    let original = config.runtime_id.clone();
    config.runtime_id = format!("rtm_{:026}", 9);
    assert!(Directory::connect(&state).await.is_err());
    let config = Arc::get_mut(state.guild.as_mut().unwrap()).unwrap();
    config.runtime_id = original;
    assert!(Directory::connect(&state).await.is_ok());
    let config = Arc::get_mut(state.guild.as_mut().unwrap()).unwrap();
    let url = config.url.clone();
    config.url.set_port(Some(0)).unwrap();
    assert!(Directory::connect(&state).await.is_err());
    Arc::get_mut(state.guild.as_mut().unwrap()).unwrap().url = url;
    assert!(Directory::connect(&state).await.is_ok());
    let calls = stub.requests.load(Ordering::SeqCst);
    Arc::get_mut(state.guild.as_mut().unwrap())
        .unwrap()
        .service_account_secret = guild::configured().service_account_secret;
    assert!(Directory::connect(&state).await.is_err());
    assert_eq!(stub.requests.load(Ordering::SeqCst), calls);
    server.abort();
    state.db.drop().await.unwrap();
}

async fn cleanup_clear(db: &Database, owner: &str) -> bool {
    let mut tx = transaction_service::begin_journaled(db).await.unwrap();
    let clear = local::remote_cleanup_clear(db, owner, &mut tx)
        .await
        .unwrap();
    tx.abort_transaction().await.unwrap();
    clear
}

#[tokio::test]
async fn withdrawal_during_publish_serializes_archive_and_holds_erasure() {
    registration::TEST_READY.scope((), held_publish()).await;
}

async fn held_publish() {
    let (mut state, owner, agent) = setup().await;
    let auth = test_auth_user(&owner);
    let (stub, server) = serve(&mut state, &owner).await;
    let runtime = &stub.runtime;
    let id = &agent.id;
    stub.active.store(false, Ordering::SeqCst);
    assert!(matches!(
        registration::update(&state, &auth, id, Some(choice())).await,
        Err(AppError::BadRequest(_))
    ));
    stub.active.store(true, Ordering::SeqCst);
    registration::update(&state, &auth, id, Some(choice()))
        .await
        .unwrap();
    let consent = registration::get(&state.db, &auth, id)
        .await
        .unwrap()
        .single;
    assert!(consent.enabled && consent.tools == Tools::ReadAndCreate);
    assert!(stub.puts.lock().unwrap().is_empty());
    assert_eq!(state.db.collection::<bson::Document>("security_effect_intents").count_documents(doc!{
            "event.event_type":"assistant.guild.consent","event.event_data.requires_assignment_access":true,
            "event.event_data.active_per_agent":3,"event.event_data.active_per_owner":3,"event.event_data.open_goals_per_agent":20,
            "event.event_data.held_parent_only":true,"event.event_data.ask_every_time_wins":true,
            "event.event_data.policy_version":3,"event.event_data.access":"owner","event.event_data.confirmation":"agent_mode",
            "event.event_data.card_required":"authorization_pause","event.event_data.child_without_card":true,"event.event_data.creation_class":"change"
        }).await.unwrap(),1);
    stub.hold.store(true, Ordering::SeqCst);
    let revoke = async {
        tokio::time::timeout(Duration::from_secs(8), stub.started.notified())
            .await
            .unwrap();
        assert!(!one(&state, runtime).await.unwrap());
        let mut offline = state.clone();
        offline.guild = None;
        for _ in 0..2 {
            registration::update(&offline, &auth, id, None)
                .await
                .unwrap();
        }
        assert!(
            !registration::get(&state.db, &auth, id)
                .await
                .unwrap()
                .single
                .enabled
        );
        assert!(!one(&state, runtime).await.unwrap());
        stub.resume.notify_one();
    };
    let (first, ()) = tokio::join!(one(&state, runtime), revoke);
    assert!(first.unwrap());
    assert!(!cleanup_clear(&state.db, &owner).await);
    stub.manage.store(false, Ordering::SeqCst);
    assert!(one(&state, runtime).await.unwrap());
    assert!(!cleanup_clear(&state.db, &owner).await);
    stub.manage.store(true, Ordering::SeqCst);
    replay(&state.db, runtime).await.unwrap();
    assert!(one(&state, runtime).await.unwrap());
    assert!(cleanup_clear(&state.db, &owner).await);
    let status = registration::get(&state.db, &auth, id)
        .await
        .unwrap()
        .single;
    assert!(!status.enabled && status.status == Status::Archived);
    {
        let puts = stub.puts.lock().unwrap();
        assert_eq!(puts.len(), 2);
        let resource = &puts[0]["resources"][0]["uri"];
        assert_eq!(
            puts[0],
            json!({"name":"NyxBot","description":"Personal NyxID agent",
            "owner":{"type":"person","id":owner},"access":"owner","state":"active",
            "max_concurrent_runs":20,"supports":["expected_values"],"capabilities":[],"skills":[],"extensions":{},
            "resources":[{"kind":"memory","name":"Memory","uri":resource}]})
        );
        assert!(puts[1].get("supports").is_none());
        assert_eq!(puts[1]["description"], "");
        assert_eq!(puts[1]["skills"], json!([]));
        assert_eq!(puts[0]["access"], "owner");
        assert_eq!(puts[0]["owner"]["id"], owner);
        assert_eq!(puts[0]["max_concurrent_runs"], 20);
        assert!(
            puts[0]["resources"][0]["uri"]
                .as_str()
                .unwrap()
                .starts_with("urn:uuid:")
        );
        assert!(puts[0].get("enabled").is_none());
        assert_eq!(puts[1]["state"], "archived");
        assert_eq!(puts[1]["resources"], json!([]));
    }
    server.abort();
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn workspace_departure_keeps_a_returning_member_from_republishing() {
    registration::TEST_READY
        .scope((), async {
            let (mut state, owner, agent) = setup().await;
            let (stub, server) = serve(&mut state, &owner).await;
            let db = &state.db;
            let shares = db.collection::<Share>(COLLECTION_NAME);
            registration::update(&state, &test_auth_user(&owner), &agent.id, Some(choice()))
                .await
                .unwrap();
            assert!(one(&state, &stub.runtime).await.unwrap());
            let row = shares.find_one(doc! {}).await.unwrap().unwrap();
            let ws = WorkspaceId::try_from(row.workspace_id).unwrap();
            registration::departed(db, &owner, &ws).await.unwrap();
            // The runtime sees the same active member again even before cleanup.
            assert!(one(&state, &stub.runtime).await.unwrap());
            replay(db, &stub.runtime).await.unwrap();
            assert!(!one(&state, &stub.runtime).await.unwrap());
            let ended = shares.find_one(doc! {}).await.unwrap().unwrap();
            assert!(
                !ended.desired
                    && ended.generation == row.generation + 1
                    && ended.status == Status::Archived
            );
            // The existing withdrawal path can PUT an archived record to
            // clear public fields. It must never republish an active agent.
            {
                let puts = stub.puts.lock().unwrap();
                assert_eq!(puts.len(), 2);
                assert_eq!(puts[0]["state"], "active");
                assert_eq!(puts[1]["state"], "archived");
                assert_eq!(puts[1]["resources"], json!([]));
            }
            server.abort();
            db.drop().await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn manage_only_and_viewer_archive_once_and_republish_when_access_returns() {
    registration::TEST_READY
        .scope((), async {
            let (mut state, owner, agent) = setup().await;
            let (stub, server) = serve(&mut state, &owner).await;
            let db = &state.db;
            let shares = db.collection::<Share>(COLLECTION_NAME);
            registration::update(&state, &test_auth_user(&owner), &agent.id, Some(choice()))
                .await
                .unwrap();
            assert!(one(&state, &stub.runtime).await.unwrap());
            for (i, block) in [&stub.manage_only, &stub.worker.viewer]
                .into_iter()
                .enumerate()
            {
                block.store(true, Ordering::SeqCst);
                replay(db, &stub.runtime).await.unwrap();
                assert!(one(&state, &stub.runtime).await.unwrap());
                let saved = shares.find_one(doc! {}).await.unwrap().unwrap();
                assert!(saved.desired && !saved.may_be_live && saved.status == Status::Blocked);
                assert!(saved.due_at.is_none());
                if i == 1 {
                    let place = json!({"role":"viewer","state":"active","entered":true});
                    assert!(matches!(
                        guild::sharing::check(&state, &owner, &saved, &place).await,
                        Err(guild::sharing::Reason::Viewer)
                    ));
                }
                replay(db, &stub.runtime).await.unwrap();
                assert!(one(&state, &stub.runtime).await.unwrap());
                assert_eq!(stub.archived.lock().unwrap().len(), i + 1);
                block.store(false, Ordering::SeqCst);
                replay(db, &stub.runtime).await.unwrap();
                assert!(one(&state, &stub.runtime).await.unwrap());
                let restored = shares.find_one(doc! {}).await.unwrap().unwrap();
                assert!(
                    restored.status == Status::Active && restored.generation == saved.generation
                );
            }
            server.abort();
            db.drop().await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn restart_rechecks_remote_switch_and_retirement_revokes_the_specialist() {
    registration::TEST_READY
        .scope((), async {
            let (mut state, owner, mut agent) = setup().await;
            let (stub, server) = serve(&mut state, &owner).await;
            let db = &state.db;
            let runtime = &stub.runtime;
            let auth = test_auth_user(&owner);
            agent.kind = assistant_agent::AgentKind::Specialist;
            agent.id = Uuid::new_v4().to_string();
            agent.name = "editor".into();
            agent.description = "private".into();
            db.collection::<AssistantAgent>(assistant_agent::COLLECTION_NAME)
                .insert_one(&agent)
                .await
                .unwrap();
            let id = &agent.id;
            registration::update(&state, &auth, id, Some(choice()))
                .await
                .unwrap();
            assert!(registration::get(db, &auth, id).await.unwrap().single.tools == Tools::Off);
            let shares = db.collection::<Share>(COLLECTION_NAME);
            let stale = claim(db, runtime).await.unwrap().unwrap();
            shares
                .update_one(
                    fence(&stale),
                    doc! {"$set":{"lease_until":bson::DateTime::from_millis(0),"may_be_live":true}},
                )
                .await
                .unwrap();
            stub.wrong_identity.store(true, Ordering::SeqCst);
            replay(db, runtime).await.unwrap();
            assert!(one(&state, runtime).await.unwrap());
            assert!(
                registration::get(db, &auth, id)
                    .await
                    .unwrap()
                    .single
                    .status
                    == Status::Retrying
            );
            stub.wrong_identity.store(false, Ordering::SeqCst);
            stub.enabled.store(false, Ordering::SeqCst);
            replay(db, runtime).await.unwrap();
            assert!(one(&state, runtime).await.unwrap());
            assert!(
                registration::get(db, &auth, id)
                    .await
                    .unwrap()
                    .single
                    .status
                    == Status::Disabled
            );
            stub.enabled.store(true, Ordering::SeqCst);
            let mut tx = transaction_service::begin_journaled(db).await.unwrap();
            workspace_changed(db, &mut tx, runtime, &workspace())
                .await
                .unwrap();
            tx.commit_transaction().await.unwrap();
            assert!(one(&state, runtime).await.unwrap());
            let live = shares.find_one(doc! {}).await.unwrap().unwrap();
            assert!(
                live.status == Status::Active && live.observed_generation == Some(live.generation)
            );
            assert!(
                !stub
                    .puts
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|body| body.to_string().contains("private"))
            );
            db.collection::<AssistantAgent>(assistant_agent::COLLECTION_NAME)
                .update_one(
                    doc! {"_id":&agent.id},
                    doc! {"$set":{"model":"nyxagent/private"},"$inc":{"skills_revision":1}},
                )
                .await
                .unwrap();
            agent_changed(db, &agent.id).await.unwrap();
            assert!(!one(&state, runtime).await.unwrap());
            // No listener is running. Recover a missed rename locally.
            db.collection::<AssistantAgent>(assistant_agent::COLLECTION_NAME)
                .update_one(doc! {"_id":id}, doc! {"$set":{"name":"writer"}})
                .await
                .unwrap();
            check_local(db, runtime).await.unwrap();
            assert!(one(&state, runtime).await.unwrap());
            assert_eq!(stub.puts.lock().unwrap().last().unwrap()["name"], "writer");
            let flags = db.collection::<bson::Document>("feature_flag_overrides");
            for enabled in [false, true] {
                flags
                    .update_one(
                        doc! {"_id":flags::ASSISTANT_GUILD_FLAG_KEY},
                        doc! {"$set":{"enabled":enabled}},
                    )
                    .await
                    .unwrap();
                check_local(db, runtime).await.unwrap();
                assert!(one(&state, runtime).await.unwrap());
                let current = registration::get(db, &auth, id).await.unwrap().single;
                assert!(current.enabled);
                assert!(
                    current.status
                        == if enabled {
                            Status::Active
                        } else {
                            Status::Paused
                        }
                );
                check_local(db, runtime).await.unwrap();
                assert!(!one(&state, runtime).await.unwrap());
            }
            let mut tx = transaction_service::begin_journaled(db).await.unwrap();
            Box::pin(team::retire_specialist_in_session(db, &mut tx, &agent))
                .await
                .unwrap();
            tx.abort_transaction().await.unwrap();
            assert!(
                registration::get(db, &auth, id)
                    .await
                    .unwrap()
                    .single
                    .enabled
            );
            let mut tx = transaction_service::begin_journaled(db).await.unwrap();
            Box::pin(team::retire_specialist_in_session(db, &mut tx, &agent))
                .await
                .unwrap();
            tx.commit_transaction().await.unwrap();
            assert!(matches!(
                registration::get(db, &auth, id).await,
                Err(AppError::NotFound(_))
            ));
            let retired = shares.find_one(doc! {}).await.unwrap().unwrap();
            assert!(!retired.desired && retired.generation > live.generation);
            assert!(one(&state, runtime).await.unwrap());
            assert!(cleanup_clear(db, &owner).await);
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}

#[tokio::test]
async fn account_disable_revokes_the_choice_in_the_security_transaction() {
    let (state, owner, agent) = setup().await;
    let db = &state.db;
    let rows = db.collection::<bson::Document>(COLLECTION_NAME);
    rows.insert_one(
        doc! {"_id":Uuid::new_v4().to_string(), "agent_id":agent.id, "user_id":&owner,
        "desired":true, "may_be_live":true, "tools":"read_and_create", "generation":1_i64},
    )
    .await
    .unwrap();
    let mut tx = transaction_service::begin_journaled(db).await.unwrap();
    Box::pin(
        crate::services::admin_user_service::apply_user_security_state_in_session(
            db,
            &mut tx,
            &owner,
            false,
            None,
            None,
            Some(true),
        ),
    )
    .await
    .unwrap();
    let row = rows
        .find_one(doc! {})
        .session(&mut tx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.get_bool("desired"), Ok(false));
    assert_eq!(row.get_bool("may_be_live"), Ok(true));
    assert_eq!(row.get_i64("generation"), Ok(2));
    assert_eq!(row.get_str("tools"), Ok("off"));
    assert!(row.get_datetime("due_at").is_ok());
    tx.abort_transaction().await.unwrap();
    let original = rows.find_one(doc! {}).await.unwrap().unwrap();
    assert_eq!(original.get_bool("desired"), Ok(true));
    assert_eq!(original.get_i64("generation"), Ok(1));
    db.drop().await.unwrap();
}

#[tokio::test]
async fn eligibility_reads_each_collection_once_per_bounded_page() {
    use mongodb::event::{EventHandler, command::CommandEvent};
    use std::collections::HashMap;
    let reads = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
    let counts = reads.clone();
    let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
        "guild_eligibility",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(e) = event
                && let Ok(collection) = e.command.get_str("find")
            {
                *counts
                    .lock()
                    .unwrap()
                    .entry(collection.to_owned())
                    .or_default() += 1;
            }
        }),
    )
    .await;
    flags_on(&db).await;
    let now = bson::DateTime::now();
    let pages = 0..=limits::ELIGIBILITY_BATCH;
    db.collection::<bson::Document>(user::COLLECTION_NAME)
        .insert_many(
            pages
                .clone()
                .map(|i| doc! {"_id":format!("user-{i}"),"user_type":"person","is_active":i!=2}),
        )
        .await
        .unwrap();
    db.collection::<bson::Document>(assistant_agent::COLLECTION_NAME)
        .insert_many(pages.clone().map(|i| {
            doc! {"_id":format!("agent-{i}"),"user_id":format!("user-{i}"),"kind":"specialist",
            "name":if i==3 {"renamed"} else {"worker"}}
        }))
        .await
        .unwrap();
    db.collection::<bson::Document>("feature_flag_overrides").insert_one(doc!{
        "_id":"off","flag_key":flags::ASSISTANT_GUILD_FLAG_KEY,"target_kind":"user","target_key":"user-1",
        "enabled":false,"created_at":now,"updated_at":now,"updated_by":"test"
    }).await.unwrap();
    let shares = db.collection::<bson::Document>(COLLECTION_NAME);
    let digest = card_hash(
        Some(&Card {
            name: "worker".into(),
            description: card::DEFAULT_DESCRIPTION.into(),
            model: None,
            skills: vec![],
        }),
        true,
        20,
    );
    shares.insert_many(pages.map(|i| doc!{
        "_id":format!("{i:04}"),"user_id":format!("user-{i}"),"agent_id":format!("agent-{i}"),
        "workspace_id":workspace(),"runtime_id":"r","member_id":format!("member-{i}"),
        "desired":true,"generation":1_i64,"sync_revision":0_i64,"status":"active","may_be_live":true,
        "created_at":now,"updated_at":now,"handle_hash":&digest
    })).await.unwrap();
    reads.lock().unwrap().clear();
    registration::TEST_READY
        .scope((), check_local(&db, "r"))
        .await
        .unwrap();
    for collection in [
        COLLECTION_NAME,
        user::COLLECTION_NAME,
        assistant_agent::COLLECTION_NAME,
        crate::models::org_membership::COLLECTION_NAME,
        "feature_flag_overrides",
    ] {
        assert_eq!(
            reads.lock().unwrap().get(collection),
            Some(&2),
            "{collection}"
        );
    }
    let mut pending: Vec<_> = shares
        .find(doc! {"status":"pending"})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    pending.sort_by_key(|s| s.get_str("_id").unwrap().to_owned());
    assert_eq!(
        pending
            .iter()
            .map(|s| s.get_str("_id").unwrap())
            .collect::<Vec<_>>(),
        ["0001", "0002", "0003"]
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn personal_descriptions_are_separate_versioned_and_withdrawable() {
    registration::TEST_READY
        .scope((), async {
            let (mut state, owner, agent) = setup().await;
            let (stub, server) = serve(&mut state, &owner).await;
            let db = &state.db;
            let other = Uuid::new_v4().to_string();
            *stub.second.lock().unwrap() = Some(other.clone());
            db.collection::<user::User>(user::COLLECTION_NAME)
                .insert_one(test_user(&other, UserType::Person))
                .await
                .unwrap();
            let second = team::ensure_nyxbot(db, &other).await.unwrap();
            let auth = test_auth_user(&owner);
            let first = registration::get(db, &auth, &agent.id)
                .await
                .unwrap()
                .single;
            assert!(
                first.can_describe
                    && !first.show_skills
                    && !first.show_model
                    && first.description.is_none()
            );
            let edit = |s: &str, g: i64| {
                serde_json::from_value(
                    json!({"workspace_id":workspace(),"description":s,"generation":g}),
                )
                .unwrap()
            };
            assert!(matches!(
                registration::update(&state, &auth, &agent.id, Some(edit(&"文".repeat(2001), 0)))
                    .await,
                Err(AppError::BadRequest(_))
            ));
            for (user, id, description) in [
                (&owner, &agent.id, "Reviews <scripts>"),
                (&other, &second.id, "Checks quotes"),
            ] {
                registration::update(
                    &state,
                    &test_auth_user(user),
                    id,
                    Some(edit(description, 0)),
                )
                .await
                .unwrap();
                assert!(one(&state, &stub.runtime).await.unwrap());
                let put = stub.puts.lock().unwrap().last().unwrap().clone();
                assert_eq!(put["description"], description);
                assert_eq!(put["name"], "NyxBot");
                assert_eq!(put["owner"]["id"], *user);
            }
            assert!(matches!(
                registration::update(&state, &auth, &agent.id, Some(edit("stale", 0))).await,
                Err(AppError::Conflict(_))
            ));
            registration::update(&state, &auth, &agent.id, Some(choice()))
                .await
                .unwrap();
            let saved = registration::get(db, &auth, &agent.id)
                .await
                .unwrap()
                .single;
            assert_eq!(saved.generation, 2);
            assert_eq!(saved.description.as_deref(), Some("Reviews <scripts>"));
            registration::update(&state, &auth, &agent.id, Some(edit("  ", 2)))
                .await
                .unwrap();
            assert!(one(&state, &stub.runtime).await.unwrap());
            assert_eq!(
                stub.puts.lock().unwrap().last().unwrap()["description"],
                "Personal NyxID agent"
            );
            registration::update(&state, &auth, &agent.id, Some(edit(&"文".repeat(2000), 3)))
                .await
                .unwrap();
            registration::update(&state, &auth, &agent.id, None)
                .await
                .unwrap();
            assert!(one(&state, &stub.runtime).await.unwrap());
            assert!(
                registration::current(db, &owner, &agent.id, &workspace())
                    .await
                    .unwrap()
                    .unwrap()
                    .description
                    .is_none()
            );
            assert_eq!(
                registration::current(db, &other, &second.id, &workspace())
                    .await
                    .unwrap()
                    .unwrap()
                    .description
                    .as_deref(),
                Some("Checks quotes")
            );
            assert_eq!(
                db.collection::<bson::Document>("security_effect_intents")
                    .count_documents(doc! {"event.event_data.description":{"$exists":true}})
                    .await
                    .unwrap(),
                0
            );
            server.abort();
            db.drop().await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn consent_publishes_only_enabled_names_and_replaces_removed_fields() {
    registration::TEST_READY
        .scope((), check_publication())
        .await;
}

async fn check_publication() {
    let (mut state, owner, agent) = setup().await;
    let (stub, server) = serve(&mut state, &owner).await;
    let db = &state.db;
    let auth = test_auth_user(&owner);
    let agents = db.collection::<bson::Document>(assistant_agent::COLLECTION_NAME);
    let pin = |name: &str, disabled: bool| {
        doc! {
            "source":"ornn", "skill_id":"private", "version":"private", "sha256":"private",
            "name":name, "disabled":disabled
        }
    };
    agents
        .update_one(
            doc! {"_id":&agent.id},
            doc! {"$set":{
                "skills":[pin("Reviews",false),pin("Hidden",true)],"persona":"private"
            }},
        )
        .await
        .unwrap();
    let edit = |generation: i64, show: bool| {
        serde_json::from_value(json!({
            "workspace_id":workspace(), "generation":generation, "show_skills":show, "show_model":show
        })).unwrap()
    };
    registration::update(&state, &auth, &agent.id, Some(edit(0, true)))
        .await
        .unwrap();
    assert!(one(&state, &stub.runtime).await.unwrap());
    let saved = registration::get(db, &auth, &agent.id)
        .await
        .unwrap()
        .single;
    assert!(saved.can_show_details && saved.show_model && saved.show_skills);
    assert!(saved.status == Status::Active);
    let last = || stub.puts.lock().unwrap().last().unwrap().clone();
    assert_eq!(last()["model"], "Default model");
    assert_eq!(last()["skills"], json!([{"name":"Reviews"}]));
    assert!(!last().to_string().contains("private"));

    agents
        .update_one(
            doc! {"_id":&agent.id},
            doc! {"$set":{
                "model_choice":"nyxagent/fast-model", "model":"nyxagent/fast-model"
            }},
        )
        .await
        .unwrap();
    agent_changed(db, &agent.id).await.unwrap();
    assert!(one(&state, &stub.runtime).await.unwrap());
    assert_eq!(last()["model"], "Fast model");

    agents
        .update_one(
            doc! {"_id":&agent.id},
            doc! {"$set":{
                "skills":[pin("Outline",false),pin("Reviews",true)]
            }},
        )
        .await
        .unwrap();
    check_local(db, &stub.runtime).await.unwrap();
    assert!(one(&state, &stub.runtime).await.unwrap());
    assert_eq!(last()["skills"], json!([{"name":"Outline"}]));
    assert_eq!(last()["model"], "Fast model");

    registration::update(&state, &auth, &agent.id, Some(edit(1, false)))
        .await
        .unwrap();
    assert!(one(&state, &stub.runtime).await.unwrap());
    assert_eq!(last()["state"], "active");
    assert_eq!(last()["skills"], json!([]));
    assert!(last().get("model").is_none());
    let saved = registration::get(db, &auth, &agent.id)
        .await
        .unwrap()
        .single;
    assert!(!saved.show_model && !saved.show_skills);
    server.abort();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn mixed_servers_keep_both_indexes_and_refuse_the_second_workspace() {
    use crate::services::security_readiness_service as readiness;
    let (mut state, owner, agent) = setup().await;
    let (stub, server) = serve(&mut state, &owner).await;
    let db = &state.db;
    let auth = test_auth_user(&owner);
    let shares = db.collection::<Share>(COLLECTION_NAME);
    let legacy = mongodb::IndexModel::builder()
        .keys(doc! {"agent_id":1})
        .options(
            mongodb::options::IndexOptions::builder()
                .unique(true)
                .build(),
        )
        .build();
    shares.create_index(legacy.clone()).await.unwrap();
    guild::ensure_indexes(db).await.unwrap();
    readiness::ready_test_replica(db).await;
    let old = readiness::overlapping_test_replica(db).await;
    readiness::remove_test_replica_capability(db, &old, guild::MULTI_SHARE_READINESS).await;
    registration::update(&state, &auth, &agent.id, Some(choice()))
        .await
        .unwrap();
    assert!(one(&state, &stub.runtime).await.unwrap());
    let other = || serde_json::from_value(json!({"workspace_id":format!("wsp_{:026}",2)})).unwrap();
    assert!(matches!(
        registration::update(&state, &auth, &agent.id, Some(other())).await,
        Err(AppError::Conflict(_))
    ));
    let available = registration::get(db, &auth, &agent.id).await.unwrap();
    assert!(!available.can_share_multiple && available.shares.len() == 1);
    let names = shares.list_index_names().await.unwrap();
    assert!(
        names.contains(&"agent_id_1".to_string())
            && names.contains(&"agent_id_1_workspace_id_1".to_string())
    );
    db.collection::<bson::Document>(crate::models::security_replica::COLLECTION_NAME)
        .delete_one(doc! {"_id":old.id})
        .await
        .unwrap();
    registration::update(&state, &auth, &agent.id, Some(other()))
        .await
        .unwrap();
    assert!(one(&state, &stub.runtime).await.unwrap());
    assert_eq!(stub.puts.lock().unwrap().len(), 2);
    let available = registration::get(db, &auth, &agent.id).await.unwrap();
    assert!(
        available.can_share_multiple
            && available.shares.len() == 2
            && available.single.workspace_id.is_none()
    );
    assert!(
        !shares
            .list_index_names()
            .await
            .unwrap()
            .contains(&"agent_id_1".to_string())
    );
    assert!(shares.create_index(legacy).await.is_err());
    guild::ensure_indexes(db).await.unwrap();
    assert!(
        registration::update(&state, &auth, &agent.id, None)
            .await
            .is_err()
    );
    assert!(
        registration::withdraw(&state, &auth, &agent.id, workspace().try_into().unwrap(), 0)
            .await
            .is_err()
    );
    assert_eq!(
        shares.count_documents(doc! {"desired":true}).await.unwrap(),
        2
    );
    server.abort();
    readiness::stop_test_replica(db).await;
    db.drop().await.unwrap();
}

#[tokio::test]
async fn independent_publications_retry_rename_and_retire_every_workspace() {
    let work = async {
        let (mut state, owner, mut agent) = setup().await;
        let (stub, server) = serve(&mut state, &owner).await;
        let db = &state.db;
        let auth = test_auth_user(&owner);
        agent.kind = assistant_agent::AgentKind::Specialist;
        agent.id = Uuid::new_v4().to_string();
        agent.name = "editor".into();
        let agents = db.collection::<AssistantAgent>(assistant_agent::COLLECTION_NAME);
        agents.insert_one(&agent).await.unwrap();
        let id = &agent.id;
        let other = format!("wsp_{:026}", 2);
        let first=serde_json::from_value(json!({"workspace_id":workspace(),"description":"Review","show_model":true,"tools":"read"})).unwrap();
        registration::update(&state, &auth, id, Some(first))
            .await
            .unwrap();
        stub.hold.store(true, Ordering::SeqCst);
        let held = async {
            tokio::time::timeout(Duration::from_secs(8), stub.started.notified())
                .await
                .unwrap();
            let second =
                serde_json::from_value(json!({"workspace_id":other,"generation":0})).unwrap();
            registration::update(&state, &auth, id, Some(second))
                .await
                .unwrap();
            assert!(one(&state, &stub.runtime).await.unwrap());
            let b = registration::current(db, &owner, id, &other)
                .await
                .unwrap()
                .unwrap();
            assert!(
                b.status == Status::Active
                    && b.tools == Tools::Off
                    && !b.show_model
                    && b.description.is_none()
            );
            stub.lose_reply.store(true, Ordering::SeqCst);
            stub.resume.notify_one();
        };
        let (lost, ()) = tokio::join!(one(&state, &stub.runtime), held);
        assert!(lost.unwrap());
        let a = registration::current(db, &owner, id, &workspace())
            .await
            .unwrap()
            .unwrap();
        assert!(
            a.status == Status::Retrying
                && a.generation == 1
                && a.tools == Tools::Read
                && a.show_model
        );
        let shares = db.collection::<Share>(COLLECTION_NAME);
        shares
            .update_one(doc! {"_id":a.id}, doc! {"$currentDate":{"due_at":true}})
            .await
            .unwrap();
        assert!(one(&state, &stub.runtime).await.unwrap());
        check_local(db, &stub.runtime).await.unwrap();
        assert!(!one(&state, &stub.runtime).await.unwrap());
        assert_eq!(stub.puts.lock().unwrap().len(), 3);
        let audit = db.collection::<bson::Document>("security_effect_intents");
        for ws in [workspace(), other.clone()] {
            assert_eq!(
                audit
                    .count_documents(doc! {
                        "event.event_type":"assistant.guild.consent",
                        "event.event_data.workspace_id":ws,
                        "event.event_data.agent_id":id
                    })
                    .await
                    .unwrap(),
                1
            );
        }
        agents
            .update_one(doc! {"_id":id}, doc! {"$set":{"name":"writer"}})
            .await
            .unwrap();
        agent_changed(db, id).await.unwrap();
        for _ in 0..2 {
            assert!(one(&state, &stub.runtime).await.unwrap());
            assert_eq!(stub.puts.lock().unwrap().last().unwrap()["name"], "writer");
        }
        for enabled in [false, true] {
            db.collection::<bson::Document>("feature_flag_overrides")
                .update_one(
                    doc! {"_id":flags::ASSISTANT_GUILD_FLAG_KEY},
                    doc! {"$set":{"enabled":enabled}},
                )
                .await
                .unwrap();
            check_local(db, &stub.runtime).await.unwrap();
            for _ in 0..2 {
                assert!(one(&state, &stub.runtime).await.unwrap());
            }
            assert_eq!(
                shares
                    .count_documents(doc! {"status":if enabled{"active"}else{"paused"}})
                    .await
                    .unwrap(),
                2
            );
        }
        let mut tx = transaction_service::begin_journaled(db).await.unwrap();
        Box::pin(team::retire_specialist_in_session(db, &mut tx, &agent))
            .await
            .unwrap();
        tx.commit_transaction().await.unwrap();
        assert_eq!(
            shares
                .count_documents(doc! {"desired":false,"generation":2})
                .await
                .unwrap(),
            2
        );
        assert!(one(&state, &stub.runtime).await.unwrap());
        assert!(!cleanup_clear(db, &owner).await);
        assert!(one(&state, &stub.runtime).await.unwrap());
        assert!(cleanup_clear(db, &owner).await);
        server.abort();
        db.drop().await.unwrap();
    };
    registration::TEST_READY.scope((), Box::pin(work)).await;
}

#[tokio::test]
async fn concurrent_first_consents_cannot_bypass_fleet_support_on_a_fresh_store() {
    use crate::services::security_readiness_service as readiness;
    let (mut state, owner, agent) = setup().await;
    let (_, server) = serve(&mut state, &owner).await;
    let db = &state.db;
    let auth = test_auth_user(&owner);
    readiness::ready_test_replica(db).await;
    let old = readiness::overlapping_test_replica(db).await;
    readiness::remove_test_replica_capability(db, &old, guild::MULTI_SHARE_READINESS).await;
    let other = serde_json::from_value(json!({"workspace_id":format!("wsp_{:026}",2)})).unwrap();
    let (a, b) = tokio::join!(
        Box::pin(registration::update(
            &state,
            &auth,
            &agent.id,
            Some(choice())
        )),
        Box::pin(registration::update(&state, &auth, &agent.id, Some(other))),
    );
    assert!(matches!(
        (a, b),
        (Ok(()), Err(AppError::Conflict(_))) | (Err(AppError::Conflict(_)), Ok(()))
    ));
    assert_eq!(
        registration::all(db, &owner, &agent.id)
            .await
            .unwrap()
            .len(),
        1
    );
    server.abort();
    readiness::stop_test_replica(db).await;
    db.drop().await.unwrap();
}

#[tokio::test]
async fn stopped_workspace_retries_publication_and_allows_withdrawal() {
    registration::TEST_READY
        .scope((), async {
            let (mut state, owner, agent) = setup().await;
            let (stub, server) = serve(&mut state, &owner).await;
            let auth = test_auth_user(&owner);
            let db = &state.db;
            registration::update(&state, &auth, &agent.id, Some(choice()))
                .await
                .unwrap();
            stub.worker.stopped.store(true, Ordering::SeqCst);
            assert!(one(&state, &stub.runtime).await.unwrap());
            assert!(stub.puts.lock().unwrap().is_empty());
            let pending = registration::current(db, &owner, &agent.id, &workspace())
                .await
                .unwrap()
                .unwrap();
            assert!(pending.status == Status::Retrying);
            stub.worker.stopped.store(false, Ordering::SeqCst);
            guild::worker::tests::notice(&state, 1, false).await;
            assert!(one(&state, &stub.runtime).await.unwrap());
            let share = registration::current(db, &owner, &agent.id, &workspace())
                .await
                .unwrap()
                .unwrap();
            assert!(share.status == Status::Active);
            stub.worker.stopped.store(true, Ordering::SeqCst);
            assert!(
                registration::update(&state, &auth, &agent.id, Some(choice()))
                    .await
                    .is_err()
            );
            registration::withdraw(
                &state,
                &auth,
                &agent.id,
                workspace().try_into().unwrap(),
                share.generation,
            )
            .await
            .unwrap();
            assert!(one(&state, &stub.runtime).await.unwrap());
            assert_eq!(stub.puts.lock().unwrap().len(), 1);
            assert_eq!(
                *stub.archived.lock().unwrap(),
                vec![format!(
                    "/v1/workspaces/{}/runtimes/{}/agents/{}",
                    workspace(),
                    stub.runtime,
                    agent.id
                )]
            );
            assert!(cleanup_clear(db, &owner).await);
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}

pub(in crate::services::guild) async fn reviewer(
    db: &Database,
    remote: &guild::worker::tests::Remote,
    org: &str,
    role: &str,
) -> String {
    let actor = Uuid::new_v4().to_string();
    db.collection::<user::User>(user::COLLECTION_NAME)
        .insert_one(test_user(&actor, UserType::Person))
        .await
        .unwrap();
    db.collection::<bson::Document>("org_memberships")
        .insert_one(doc! {"_id":Uuid::new_v4().to_string(),"org_user_id":org,
        "member_user_id":&actor,"role":role,"created_at":bson::DateTime::now()})
        .await
        .unwrap();
    remote.reviewers.lock().unwrap().push(actor.clone());
    actor
}

#[tokio::test]
async fn workspace_lead_creation_requires_an_organization_administrator() {
    Box::pin(publication_change("lead")).await;
}

#[tokio::test]
async fn workspace_publication_requires_an_administrator_and_narrowing_suspends_until_confirmed() {
    publication_change("grants").await;
}

#[tokio::test]
async fn workspace_archive_survives_maintainer_narrowing_before_detection() {
    publication_change("archive").await;
}

#[tokio::test]
async fn workspace_disabled_organization_publication_is_archived() {
    for change in ["flag", "deactivated", "owner", "stopped_owner"] {
        publication_change(change).await;
    }
}

async fn publication_change(change: &str) {
    registration::TEST_READY.scope((),Box::pin(async {
        let (mut state,org,agent)=setup().await;
        let (stub,server)=serve(&mut state,&org).await;
        stub.organization.store(true,Ordering::SeqCst);
        stub.worker.organization_owner.store(true, Ordering::SeqCst);
        *stub.worker.agent.lock().unwrap() = agent.id.clone();
        let db=&state.db;
        guild::organization::configure(&stub.runtime);
        guild::organization::model::default_service(&state).await;
        let now=bson::DateTime::now();
        db.collection::<bson::Document>("feature_flag_overrides").insert_one(doc!{"_id":"org","flag_key":"assistant:org-agents",
            "target_kind":"global","enabled":true,"created_at":now,"updated_at":now,"updated_by":"test"}).await.unwrap();
        db.collection::<bson::Document>("users").update_one(doc!{"_id":&org},doc!{"$set":{"user_type":"org"}}).await.unwrap();
        let id=&agent.id;
        db.collection::<bson::Document>(assistant_agent::COLLECTION_NAME).update_one(doc!{"_id":id},
            doc!{"$set":{"kind":"specialist","name":"atlas","org_user_ids":[]}}).await.unwrap();
        let admin=test_auth_user(&reviewer(db,&stub.worker,&org,"admin").await);
        let editor=test_auth_user(&reviewer(db,&stub.worker,&org,"member").await);
        let outside=test_auth_user(&reviewer(db,&stub.worker,&org,"viewer").await);
        assert!(registration::get(db,&outside,id).await.is_err());
        let policy=registration::get(db,&admin,id).await.unwrap();
        assert!(policy.single.access==crate::models::guild_share::Assignment::Workspace);
        let policy=policy.organization.unwrap();
        assert!(policy.can_publish && policy.available && policy.restricted_chat);
        let choose=|generation,confirm,restricted,mode:&str,access:&str|Some(serde_json::from_value(json!({
            "workspace_id":workspace(),"generation":generation,"access":access,"organization":{
                "version":policy.version,"mode":mode,"confirm_publication":confirm,"confirm_restricted_chat":restricted
            }
        })).unwrap());
        assert!(registration::update(&state,&editor,id,choose(0,true,true,"nyxmode","workspace")).await.is_err());
        assert!(registration::update(&state,&admin,id,choose(0,true,false,"nyxmode","workspace")).await.is_err());
        registration::update(&state,&admin,id,choose(0,true,true,"nyxmode","workspace")).await.unwrap();
        assert!(one(&state,&stub.runtime).await.unwrap());
        assert_eq!(stub.puts.lock().unwrap()[0]["owner"]["type"],"workspace");
        let current=registration::current(db,&org,id,&workspace()).await.unwrap().unwrap();
        assert!(current.status==Status::Active && current.member_id.is_empty());
        if change == "lead" {
            use crate::services::audit_service::AuditActor;
            let edit = |user| registration::grant_creation(&state, user, &current, Some(&policy));
            assert!(edit(AuditActor::from_auth_user(&editor)).await.is_err());
            edit(AuditActor::from_auth_user(&admin)).await.unwrap();
            let after=registration::current(db,&org,id,&workspace()).await.unwrap().unwrap();
            assert!(after.tools==Tools::ReadAndCreate && after.access==current.access);
            assert!(after.organization.unwrap().mode==current.organization.unwrap().mode);
            server.abort();
            db.drop().await.unwrap();
            return;
        }
        if change == "archive" {
            stub.worker.archived_agent.store(true,Ordering::SeqCst);
        } else if change != "grants" {
            match change {
                "flag" => {
                    db.collection::<bson::Document>("feature_flag_overrides").insert_one(doc!{"_id":"off","flag_key":"assistant:workspace-org-agents",
                        "target_kind":"global","enabled":false,"created_at":now,"updated_at":now,"updated_by":"test"}).await.unwrap();
                }
                "owner" | "stopped_owner" => {
                    stub.worker.stopped.store(change=="stopped_owner", Ordering::SeqCst);
                    *stub.worker.workspace_org.lock().unwrap() = Some(Uuid::new_v4().to_string());
                }
                _ => {
                    db.collection::<bson::Document>("users").update_one(doc!{"_id":&org},doc!{"$set":{"is_active":false}}).await.unwrap();
                }
            }
            replay(db,&stub.runtime).await.unwrap();
            assert!(one(&state,&stub.runtime).await.unwrap());
            let after=registration::current(db,&org,id,&workspace()).await.unwrap().unwrap();
            assert!(!after.may_be_live,"{change}");
            if change.ends_with("owner") {
                assert!(after.organization.unwrap().requires_confirmation);
                stub.worker.stopped.store(false, Ordering::SeqCst);
                *stub.worker.workspace_org.lock().unwrap() = None;
                replay(db,&stub.runtime).await.unwrap();
                assert!(one(&state,&stub.runtime).await.unwrap());
                let restored=registration::current(db,&org,id,&workspace()).await.unwrap().unwrap();
                assert!(restored.organization.unwrap().requires_confirmation);
                assert!(!restored.may_be_live);
            }
            assert_eq!(stub.archived.lock().unwrap().len(),1);
            assert_eq!(stub.puts.lock().unwrap().len(),1);
            server.abort();db.drop().await.unwrap();
            return;
        }
        registration::update(&state,&editor,id,choose(1,false,false,"ask_every_time","owner")).await.unwrap();
        if change == "archive" {
            assert!(one(&state,&stub.runtime).await.unwrap());
            let blocked=registration::current(db,&org,id,&workspace()).await.unwrap().unwrap();
            assert_eq!(stub.puts.lock().unwrap().len(),1);
            assert!(blocked.organization.as_ref().unwrap().requires_confirmation);
            assert!(!blocked.may_be_live && blocked.status==Status::Blocked);
            assert!(registration::update(&state,&editor,id,choose(2,false,false,"ask_every_time","owner")).await.is_err());
            registration::update(&state,&admin,id,choose(2,true,true,"nyxmode","workspace")).await.unwrap();
            assert!(one(&state,&stub.runtime).await.unwrap());
            assert_eq!(stub.puts.lock().unwrap().len(),2);
            server.abort();db.drop().await.unwrap();
            return;
        }
        for (mode,access) in [("autopilot","owner"),("nyxmode","owner"),("ask_every_time","workspace")]{
            assert!(registration::update(&state,&editor,id,choose(2,false,false,mode,access)).await.is_err());
        }
        assert!(registration::update(&state,&admin,id,choose(1,true,true,"nyxmode","workspace")).await.is_err());
        let mut tx=db.client().start_session().await.unwrap();
        tx.start_transaction().await.unwrap();
        registration::suspend_in_session(db,&mut tx,&org,id).await.unwrap();
        tx.commit_transaction().await.unwrap();
        assert!(one(&state,&stub.runtime).await.unwrap());
        assert_eq!(stub.archived.lock().unwrap().len(),1);
        assert!(registration::update(&state,&editor,id,choose(3,false,false,"ask_every_time","owner")).await.is_err());
        registration::update(&state,&admin,id,choose(3,true,true,"nyxmode","workspace")).await.unwrap();
        db.collection::<bson::Document>("org_memberships").delete_one(doc!{"member_user_id":admin.user_id.to_string()}).await.unwrap();
        assert!(one(&state,&stub.runtime).await.unwrap());
        assert_eq!(stub.puts.lock().unwrap().len(),2);
        assert!(registration::get(db,&admin,id).await.is_err());
        let replacement=test_auth_user(&reviewer(db,&stub.worker,&org,"admin").await);
        let mut offline=state.clone();
        offline.guild=None;
        assert!(registration::withdraw(&offline,&editor,id,workspace().try_into().unwrap(),4).await.is_err());
        registration::withdraw(&offline,&replacement,id,workspace().try_into().unwrap(),4).await.unwrap();
        assert!(one(&state,&stub.runtime).await.unwrap());
        assert_eq!(stub.archived.lock().unwrap().len(),2);
        server.abort();db.drop().await.unwrap();
    })).await;
}

#[tokio::test]
async fn workspace_eligibility_resumes_only_suspended_connections_at_startup() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (mut state, owner, _) = setup().await;
                let (stub, server) = serve(&mut state, &owner).await;
                assert!(Directory::resume_suspended(&state).await.is_ok());
                assert!(stub.resumed.lock().unwrap().is_empty());
                stub.suspended.store(true, Ordering::SeqCst);
                let observe = async {
                    let _ =
                        tokio::time::timeout(Duration::from_secs(3), stub.resume.notified()).await;
                    state.shutdown.begin_drain().unwrap();
                };
                let (check, ()) = tokio::join!(eligibility(&state, &stub.runtime), observe);
                check.unwrap();
                assert!(Directory::resume_suspended(&state).await.is_ok());
                {
                    let calls = stub.resumed.lock().unwrap();
                    assert_eq!(calls.len(), 1);
                    assert!(calls[0].contains(&workspace()));
                }
                server.abort();
                state.db.drop().await.unwrap();
            }),
        )
        .await
}

#[tokio::test]
async fn workspace_open_goal_limit_preserves_the_old_digest_then_republishes_once() {
    use crate::services::security_readiness_service as readiness;

    let (mut state, owner, agent) = setup().await;
    let (stub, server) = serve(&mut state, &owner).await;
    let db = &state.db;
    readiness::ready_test_replica(db).await;
    let older = readiness::overlapping_test_replica(db).await;
    readiness::remove_test_replica_capability(db, &older, guild::OPEN_GOALS_READINESS).await;
    registration::update(&state, &test_auth_user(&owner), &agent.id, Some(choice()))
        .await
        .unwrap();
    assert!(one(&state, &stub.runtime).await.unwrap());
    let shares = db.collection::<Share>(COLLECTION_NAME);
    let row = shares.find_one(doc! {}).await.unwrap().unwrap();
    let card = local_card(db, &row).await.unwrap().unwrap();
    let legacy = crate::services::assistant_continuation::canonical_digest(
        &json!({"card":card,"expected_values":true}),
    );
    assert_eq!(row.handle_hash, Some(legacy));
    assert_eq!(
        card_hash(Some(&card), false, 1),
        handle_hash(Some(&card.name))
    );
    assert_eq!(stub.puts.lock().unwrap()[0]["max_concurrent_runs"], 1);
    check_local(db, &stub.runtime).await.unwrap();
    assert!(!one(&state, &stub.runtime).await.unwrap());

    registration::TEST_READY
        .scope((), async {
            check_local(db, &stub.runtime).await.unwrap();
            assert!(one(&state, &stub.runtime).await.unwrap());
            assert_eq!(stub.puts.lock().unwrap()[1]["max_concurrent_runs"], 20);
            check_local(db, &stub.runtime).await.unwrap();
            agent_changed(db, &agent.id).await.unwrap();
            assert!(!one(&state, &stub.runtime).await.unwrap());
            assert_eq!(stub.puts.lock().unwrap().len(), 2);
        })
        .await;
    server.abort();
    readiness::stop_test_replica(db).await;
    db.drop().await.unwrap();
}
