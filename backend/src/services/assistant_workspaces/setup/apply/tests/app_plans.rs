use super::*;
use crate::{
    crypto::jwt,
    models::{assistant_message, oauth_client, user::UserType},
    mw::auth::{AuthMethod, AuthUser},
    services::{consent_service, oauth_client_service},
    test_utils::{test_auth_user, test_user},
};
use axum::{
    body::{Body, to_bytes},
    http::{Request as Http, StatusCode},
};
use serde_json::value::RawValue;
use tower::ServiceExt;

async fn app(f: &fixtures::Fixture) -> AuthUser {
    let (client, _) = oauth_client_service::create_client(
        &f.state.db,
        "Team planner",
        &["https://client.example/callback".into()],
        "public",
        &f.owner,
        "",
        "openid proxy",
        oauth_client::ScopeProvenance::Explicit,
        false,
        None,
        None,
        &[],
    )
    .await
    .unwrap();
    let mut auth = test_auth_user(&f.owner);
    auth.auth_method = AuthMethod::AccessToken;
    auth.oauth_client_id = Some(client.id);
    auth.scope = "openid proxy".into();
    auth.session_id = None;
    auth
}

fn body() -> Value {
    json!({"plan":{"name":"新工作室","key_prefix":"WS","coordinator":"boss",
        "agents":[{"ref":"boss","kind":"nyxbot","job":"Coordinate"}],"departments":[]},"daily_starts":39})
}
async fn send(f: &fixtures::Fixture, auth: &AuthUser, key: &str, body: &Value) -> Result<Value> {
    let raw = RawValue::from_string(body.to_string()).unwrap();
    Box::pin(plans::post(&f.state, auth, Some(key), Some(&raw))).await
}
fn click(card: &Value, start: bool) -> Request {
    let Request::Create(mut c) = creation(card, start) else {
        unreachable!()
    };
    c.confirm_team = true;
    Request::Create(c)
}
async fn signed(f: &fixtures::Fixture, person: Person, id: &str, req: Request) -> Result<Value> {
    Box::pin(human(&f.state, person, id, req)).await
}

#[tokio::test]
async fn workspace_plan_oauth_proxy_can_prepare_and_track_but_cannot_decide() {
    let (f, person) = fixture().await;
    let auth = app(&f).await;
    let client = auth.oauth_client_id.as_deref().unwrap();
    let consent = consent_service::grant_consent(&f.state.db, &f.owner, client, &auth.scope)
        .await
        .unwrap();
    let reference = consent_service::ensure_issuance_reference(&f.state.db, &consent)
        .await
        .unwrap();
    let token = jwt::generate_oauth_access_token_with_consent(
        &f.state.jwt_keys,
        &f.state.config,
        &auth.user_id,
        &auth.scope,
        None,
        None,
        None,
        None,
        None,
        client,
        Some(&reference),
    )
    .unwrap();
    let (public, private) = crate::routes::build_router_with_state(f.state.clone());
    let router = public.merge(private).with_state(f.state.clone());
    let request = |method: &str, path: &str, key: &str, data: Value| {
        let req = Http::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {token}"))
            .header("idempotency-key", key)
            .header("content-type", "application/json")
            .body(Body::from(data.to_string()))
            .unwrap();
        let call = router.clone().oneshot(req);
        async move {
            let response = call.await.unwrap();
            let status = response.status();
            let bytes = to_bytes(response.into_body(), 100_000).await.unwrap();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or_default(),
            )
        }
    };
    let agents = "/api/v1/assistant/nyxagent/agents";
    for (method, path, data) in [
        ("GET", agents.to_owned(), Value::Null),
        (
            "POST",
            agents.to_owned(),
            json!({"name":"writer","description":"Write copy"}),
        ),
        (
            "PUT",
            format!("{agents}/{}/guild", f.chat.agent_id),
            json!({"workspace_id":WS,"access":"workspace"}),
        ),
    ] {
        let (status, _) = request(method, &path, "private", data).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
    }
    let path = "/api/v1/workspace-plans";
    let (status, response) = request("POST", path, "create", body()).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(response["status"], "waiting");
    let id = response["id"].as_str().unwrap();
    let origin = f.state.config.frontend_url.trim_end_matches('/');
    assert_eq!(
        response["window_url"],
        format!("{origin}/assistant/review/plans/{id}")
    );
    let (status, info) = request("GET", &format!("{path}/{id}"), "", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info["agents"], json!([{"ref":"boss","agent_id":null}]));
    let review = format!("/api/v1/assistant/nyxagent/workspaces/proposals/{id}");
    let (status, _) = request("GET", &review, "", Value::Null).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    let (status, _) = request(
        "POST",
        &format!("{review}/create"),
        "press",
        json!({
            "version":card["version"],"digest":card["digest"],"confirm_coordinator":true,
            "start_goal":false,"confirm_team":true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let mut invalid = body();
    invalid["plan"]["agents"][0]["kind"] = json!("connected");
    invalid["plan"]["agents"][0]["id"] = json!(f.chat.api_key_id);
    let (status, problem) = request("POST", path, "wrong", invalid).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(problem["problems"][0]["reason"], "unknown_agent");
    assert_eq!(problem["problems"][0]["path"], "agents[0].id");
    assert!(
        problem["problems"][0]["fix"].is_string() && problem["problems"][0]["expected"].is_object()
    );
    assert!(!problem.to_string().contains(&f.chat.api_key_id));
    let mut invalid = hire();
    invalid["plan"]["agents"][0]["access"] = json!("unknown");
    let (status, problem) = request("POST", path, "assignment", invalid).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let expected = &problem["problems"][0]["expected"];
    assert_eq!(
        expected["enum"],
        json!(["owner", "department", "workspace"])
    );
    assert!(
        expected["description"]
            .as_str()
            .unwrap()
            .contains("workspace for new department specialists"),
        "{expected}"
    );
    let (status, conflict) = request("POST", path, "create", json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict["error"], "conflict");
    let mut first = test_auth_user(&f.owner);
    first.auth_method = AuthMethod::AccessToken;
    first.scope = "proxy".to_owned();
    first.session_id = Some(person.sid);
    let own = send(&f, &first, "create", &body()).await.unwrap();
    assert_ne!(own["id"], response["id"]);
    assert_eq!(plans::get(&f.state, &first, id).await, Err(Error::Missing));
}

fn decline_draft(card: &Value) -> Request {
    Request::Stop(
        serde_json::from_value(json!({
            "version":card["version"],"digest":card["digest"],"draft_only":true
        }))
        .unwrap(),
    )
}

fn refresh(body: &Value) -> Request {
    let raw = RawValue::from_string(body.to_string()).unwrap();
    Request::Edit(Edit::parse(&raw).unwrap())
}

#[tokio::test]
async fn app_plan_window_refreshes_access_without_replacing_the_plan() {
    let (f, person) = fixture().await;
    let auth = app(&f).await;
    let receipt = send(&f, &auth, "refresh", &body()).await.unwrap();
    let id = receipt["id"].as_str().unwrap();
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    let confirmed = signed(&f, person, id, confirm(&card, "boss"))
        .await
        .unwrap();
    assert_eq!(confirmed["confirmed_agents"], json!(["boss"]));
    f.state
        .db
        .collection::<Document>(assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&f.chat.agent_id},
            doc! {"$set":{"access_mode_override":"autopilot"}},
        )
        .await
        .unwrap();
    let stale = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(stale["needs_review"], true);
    assert_eq!(stale["confirm_team"], false);
    let request = json!({
        "version":card["version"], "digest":card["digest"], "plan":card["plan"], "refresh_only":true
    });
    let mut renamed = request.clone();
    renamed["plan"]["name"] = json!("Private edit");
    let mut changed_limit = request.clone();
    changed_limit["daily_starts"] = json!(100);
    for changed in [renamed, changed_limit] {
        assert_eq!(
            signed(&f, person, id, refresh(&changed)).await,
            Err(Error::Invalid)
        );
    }
    let next = signed(&f, person, id, refresh(&request)).await.unwrap();
    assert_eq!(next["version"], 2);
    assert_ne!(next["digest"], card["digest"]);
    assert_eq!(next["prepared_by"], "Team planner");
    assert_eq!(next["agents"][0]["mode"], "autopilot");
    assert_eq!(next["confirmed_agents"], json!([]));
    assert_eq!(next["confirm_team"], true);
    assert_eq!(next["daily_starts"], 39);
    assert_eq!(next["expires_at"], card["expires_at"]);
    assert_eq!(
        plans::get(&f.state, &auth, id).await.unwrap()["status"],
        "waiting"
    );
    assert_eq!(
        signed(&f, person, id, click(&stale, false)).await,
        Err(Error::Changed)
    );
    signed(&f, person, id, decline_draft(&next)).await.unwrap();
    assert_eq!(
        plans::get(&f.state, &auth, id).await.unwrap()["status"],
        "stopped"
    );
}

#[tokio::test]
async fn app_plan_window_declines_a_new_workspace_without_creating_it() {
    let (f, person) = fixture().await;
    let auth = app(&f).await;
    let receipt = send(&f, &auth, "new", &body()).await.unwrap();
    let id = receipt["id"].as_str().unwrap();
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    let declined = signed(&f, person, id, decline_draft(&card)).await.unwrap();
    assert_eq!(declined["progress"]["status"], "stopped");
    let outcome = plans::get(&f.state, &auth, id).await.unwrap();
    assert_eq!(outcome["status"], "stopped");
    assert!(outcome["workspace_id"].is_null());
}

#[tokio::test]
async fn workspace_plan_one_press_registers_new_keys_shares_bot_and_sets_department_instructions() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    guild::ensure_indexes(&f.state.db).await.unwrap();
    let auth = app(&f).await;
    let keys = [
        fixtures::ordinary_key(&f).await,
        fixtures::ordinary_key(&f).await,
    ];
    let db = &f.state.db;
    db.collection::<Document>(api_key::COLLECTION_NAME)
        .update_one(doc! {"_id":&keys[1]}, doc! {"$set":{"name":"Writer"}})
        .await
        .unwrap();
    let mut request = body();
    let text = "Check the work.\n逐行检查 <b>text</b>";
    request["plan"]["agents"].as_array_mut().unwrap().extend([
        json!({"kind":"connected","ref":"writer","job":"Write","id":keys[1]}),
        json!({"kind":"connected","ref":"review","job":"Review","id":keys[0],"access":"workspace"}),
    ]);
    request["plan"]["departments"] = json!([
        {"name":"Review","description":"Check changes","instructions":text,"lead":"review","agents":[]},
        {"name":"Writing","instructions":"Write it down.","lead":"writer","agents":[]}
    ]);
    let (a, b) = tokio::join!(
        send(&f, &auth, "same", &request),
        send(&f, &auth, "same", &request)
    );
    let response = a.unwrap();
    assert_eq!(response, b.unwrap());
    let id = response["id"].as_str().unwrap();
    let pending = plans::get(&f.state, &auth, id).await.unwrap();
    assert_eq!(
        pending["departments"][0],
        json!({"name":"Review","department_id":null})
    );
    assert!(pending["workspace_id"].is_null());
    let url = response["url"].as_str().unwrap();
    let conversation = url
        .strip_prefix(&format!(
            "{}/assistant?c=",
            f.state.config.frontend_url.trim_end_matches('/')
        ))
        .unwrap();
    assert_ne!(conversation, f.chat.conversation_id);
    let threads = db.collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME);
    let find = || threads.find_one(doc! {"_id":conversation,"user_id":&f.owner});
    let (thread, messages, has_card) =
        assistant_nyxagent::history_with_cards(db, &f.owner, conversation, 10, None, true)
            .await
            .unwrap();
    assert!(has_card);
    assert_eq!(messages.len(), 1);
    assert_eq!(thread.title, "新工作室");
    assert_eq!(thread.message_count, 1);
    assert!(thread.pending_events.is_empty() && thread.active_turn.is_none());
    let line = db
        .collection::<Document>(assistant_message::COLLECTION_NAME)
        .find_one(doc! {"conversation_id":conversation,"role":"event"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        line.get_str("text").unwrap(),
        "Team planner prepared this team."
    );
    let list = signed(&f, person, "", Request::List(conversation.into()))
        .await
        .unwrap();
    assert_eq!(list["proposals"][0]["proposal_id"], id);
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(card["confirm_team"], true);
    assert_eq!(card["prepared_by"], "Team planner");
    assert_eq!(card["daily_starts"], 39);
    assert_eq!(card["agents"][1]["name"], "writer");
    assert_eq!(card["agents"][2]["name"], "review");
    assert_eq!(card["plan"]["agents"][0]["id"], f.chat.agent_id);
    assert_eq!(card["plan"]["goal"], "");
    assert_eq!(
        signed(&f, person, id, click(&card, true))
            .await
            .unwrap_err(),
        Error::Invalid
    );
    assert!(records.lock().unwrap().writes.is_empty());
    signed(&f, person, id, click(&card, false)).await.unwrap();
    signed(&f, person, id, click(&card, false)).await.unwrap();
    assert_eq!(
        signed(&f, person, id, decline_draft(&card)).await,
        Err(Error::Changed)
    );
    let done = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let state = plans::get(&f.state, &auth, id).await.unwrap();
            if state["status"] != "creating" {
                break state;
            }
            guild::publish_one(&f.state).await.unwrap();
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(done["status"], "created", "{}", done["reason"]);
    assert_eq!(done["workspace_id"], WS);
    assert!(
        done["agents"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["agent_id"].as_str().unwrap().starts_with("agt_"))
    );
    assert_eq!(
        done["departments"][1],
        json!({"name":"Writing","department_id":"dep_00000000000000000000000002"})
    );
    for private in [&keys[0], &keys[1], &f.chat.agent_id, &f.owner] {
        assert!(!done.to_string().contains(private));
    }
    assert!(find().await.unwrap().unwrap().pending_events.is_empty());
    db.collection::<Document>(COLLECTION_NAME)
        .delete_many(doc! {"proposal_id":id})
        .await
        .unwrap();
    assert_eq!(plans::get(&f.state, &auth, id).await.unwrap(), done);
    let again = send(&f, &auth, "same", &request).await.unwrap();
    assert_eq!(again["id"], id);
    assert_eq!(again["status"], "created");
    let remote = records.lock().unwrap();
    assert_eq!(remote.agents.len(), 3);
    for (key, name) in [(&keys[1], "writer"), (&keys[0], "review")] {
        assert!(
            remote
                .agents
                .iter()
                .any(|a| a["key_ids"] == json!([key]) && a["name"] == name)
        );
    }
    assert_eq!(remote.departments[0]["instructions"], text);
    assert_eq!(remote.departments[0]["description"], "Check changes");
    assert_eq!(remote.goals.len(), 0);
    assert_eq!(
        remote
            .writes
            .iter()
            .filter(|path| path.as_str() == "/v1/workspaces")
            .count(),
        1
    );
}

#[test]
fn connected_agent_uses_a_valid_app_reference_only() {
    assert_eq!(inventory::connected_name("Felix", "ci-bot", true), "Felix");
    assert_eq!(
        inventory::connected_name("Felix", "ci-bot", false),
        "ci-bot"
    );
    assert_eq!(
        inventory::connected_name("bad\nname", "ci-bot", true),
        "ci-bot"
    );
}

#[tokio::test]
async fn workspace_plan_private_edits_keep_app_names_only_for_the_same_keys() {
    let (f, person) = fixture().await;
    let auth = app(&f).await;
    let mut request = body();
    let key = fixtures::ordinary_key(&f).await;
    let other = fixtures::ordinary_key(&f).await;
    request["plan"]["agents"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"connected","ref":"Felix","job":"Write","id":key}));
    let response = send(&f, &auth, "edited", &request).await.unwrap();
    let id = response["id"].as_str().unwrap();
    let mut card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    let mut plan = card["plan"].clone();
    plan["agents"].as_array_mut().unwrap().reverse();
    for (version, name) in [(1, "Felix"), (2, "ci-bot")] {
        if version == 2 {
            plan["agents"][0]["id"] = json!(other);
        }
        card = signed(
            &f,
            person,
            id,
            Request::Edit(Edit {
                refresh_only: false,
                version,
                digest: card["digest"].as_str().unwrap().into(),
                plan: serde_json::from_value(plan.clone()).unwrap(),
                daily_starts: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(card["agents"][0]["name"], name);
        assert!(card.get("prepared_by").is_none());
        assert_eq!(card["needs_review"], false);
    }
    assert_eq!(
        plans::get(&f.state, &auth, id).await.unwrap()["status"],
        "stopped"
    );
}

#[tokio::test]
async fn workspace_plan_keeps_the_reviewed_key_name_across_a_rolling_update() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    guild::ensure_indexes(&f.state.db).await.unwrap();
    let auth = app(&f).await;
    let key = fixtures::ordinary_key(&f).await;
    let mut request = body();
    request["plan"]["agents"][0] =
        json!({"kind":"connected","ref":"Felix","job":"Coordinate","id":key});
    request["plan"]["coordinator"] = json!("Felix");
    let replica = security_readiness_service::overlapping_test_replica(&f.state.db).await;
    security_readiness_service::remove_test_replica_capability(
        &f.state.db,
        &replica,
        plans::AGENT_NAMES_READY,
    )
    .await;
    let response = send(&f, &auth, "mixed", &request).await.unwrap();
    let id = response["id"].as_str().unwrap();
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(card["agents"][0]["name"], "ci-bot");
    f.state
        .db
        .collection::<Document>(crate::models::security_replica::COLLECTION_NAME)
        .delete_one(doc! {"_id":replica.id})
        .await
        .unwrap();
    security_readiness_service::require_serving(&f.state.db, plans::AGENT_NAMES_READY)
        .await
        .unwrap();
    let refreshed = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(refreshed["agents"], card["agents"]);
    signed(&f, person, id, click(&card, false)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let status = plans::get(&f.state, &auth, id).await.unwrap();
            if status["status"] != "creating" {
                assert_eq!(status["status"], "created", "{}", status["reason"]);
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(records.lock().unwrap().agents[0]["name"], "ci-bot");
}

#[tokio::test]
async fn workspace_plan_limits_replay_expiry_and_person_client_isolation() {
    let (f, _) = fixture().await;
    let auth = app(&f).await;
    let another = app(&f).await;
    let other = Uuid::new_v4().to_string();
    let mut stranger = auth.clone();
    stranger.user_id = other.parse().unwrap();
    f.state
        .db
        .collection::<user::User>(user::COLLECTION_NAME)
        .insert_one(test_user(&other, UserType::Person))
        .await
        .unwrap();
    for key in [
        flags::ASSISTANT_GUILD_FLAG_KEY,
        flags::NYXAGENT_ENGINE_FLAG_KEY,
    ] {
        flags::set_platform_override(
            &f.state.db,
            key,
            &flags::FlagTarget::User(other.clone()),
            true,
            &f.owner,
        )
        .await
        .unwrap();
    }
    let request = body();
    let first = send(&f, &auth, "1", &request).await.unwrap();
    let id = first["id"].as_str().unwrap();
    for caller in [&another, &stranger] {
        assert_eq!(plans::get(&f.state, caller, id).await, Err(Error::Missing));
    }
    for method in [
        AuthMethod::ApiKey,
        AuthMethod::ServiceAccount,
        AuthMethod::Relay,
        AuthMethod::Delegated,
        AuthMethod::Session,
    ] {
        let mut invalid = auth.clone();
        invalid.auth_method = method;
        assert_eq!(send(&f, &invalid, "1", &request).await, Err(Error::Refused));
    }
    let mut invalid = auth.clone();
    invalid.scope = "openid".into();
    assert_eq!(
        plans::get(&f.state, &invalid, id).await,
        Err(Error::Refused)
    );
    for i in 2..=5 {
        send(&f, &auth, &i.to_string(), &request).await.unwrap();
    }
    assert_eq!(send(&f, &auth, "6", &request).await, Err(Error::Busy));
    let rows = f.state.db.collection::<Document>(COLLECTION_NAME);
    let filter = doc! {"proposal_id":format!("receipt-{id}")};
    let mut receipt = f
        .state
        .db
        .collection::<Proposal>(COLLECTION_NAME)
        .find_one(filter.clone())
        .await
        .unwrap()
        .unwrap();
    let public = store::open_intent(&f.state, &receipt).await.unwrap();
    receipt.draft_expires_at = Some(later(-5).to_chrono());
    store::bind_intent(&mut receipt, &public);
    rows.update_one(
        filter,
        doc! {"$set":{"draft_expires_at":bson::DateTime::from_chrono(receipt.draft_expires_at.unwrap()),"digest":receipt.digest}},
    )
    .await
    .unwrap();
    rows.delete_one(doc! {"_id":id}).await.unwrap();
    let again = send(&f, &auth, "1", &request).await.unwrap();
    assert_eq!(again["id"], id);
    assert_eq!(again["status"], "expired");
    assert_eq!(
        plans::get(&f.state, &auth, id).await.unwrap()["status"],
        "expired"
    );
    send(&f, &auth, "6", &request).await.unwrap();
    for i in 1..=4 {
        send(&f, &another, &i.to_string(), &request).await.unwrap();
    }
    assert_eq!(send(&f, &another, "5", &request).await, Err(Error::Busy));
    assert_eq!(send(&f, &auth, "1", &request).await.unwrap(), again);
    super::super::super::tests::flag(&f, flags::ASSISTANT_GUILD_FLAG_KEY, false).await;
    assert_eq!(send(&f, &auth, "1", &request).await, Err(Error::Missing));
    assert_eq!(plans::get(&f.state, &auth, id).await, Err(Error::Missing));
}

#[tokio::test]
async fn workspace_plan_mixed_team_needs_individual_review_and_edits_detach_the_app() {
    let (f, person) = fixture().await;
    let auth = app(&f).await;
    let request = json!({"plan":plan(&f.chat.agent_id)});
    let created = send(&f, &auth, "mixed", &request).await.unwrap();
    let id = created["id"].as_str().unwrap();
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(card["confirm_team"], false);
    assert_eq!(
        signed(&f, person, id, click(&card, false))
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let mut edited = card["plan"].clone();
    edited["name"] = json!("Private edit");
    let next = signed(
        &f,
        person,
        id,
        Request::Edit(Edit {
            refresh_only: false,
            version: 1,
            digest: card["digest"].as_str().unwrap().into(),
            plan: serde_json::from_value(edited).unwrap(),
            daily_starts: None,
        }),
    )
    .await
    .unwrap();
    assert!(next.get("confirm_team").is_none());
    let info = plans::get(&f.state, &auth, id).await.unwrap();
    assert_eq!(info["status"], "stopped");
    assert!(info["reason"].is_string());
    assert_eq!(info["can_retry"], false);
    assert!(!info.to_string().contains("Private edit"));
    assert_eq!(send(&f, &auth, "mixed", &request).await.unwrap()["id"], id);
}

#[tokio::test]
async fn workspace_plan_stale_keys_and_stopped_or_failed_setups_never_restart_on_replay() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let auth = app(&f).await;
    let mut request = body();
    let key = fixtures::ordinary_key(&f).await;
    request["plan"]["agents"][0] =
        json!({"ref":"boss","job":"Coordinate","kind":"connected","id":key});
    let first = send(&f, &auth, "stale", &request).await.unwrap();
    let id = first["id"].as_str().unwrap();
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    let keys = f.state.db.collection::<Document>(api_key::COLLECTION_NAME);
    keys.update_one(doc! {"_id":&key}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert_eq!(
        signed(&f, person, id, click(&card, false)).await,
        Err(Error::Changed)
    );
    assert_eq!(send(&f, &auth, "stale", &request).await.unwrap(), first);
    assert_eq!(
        send(&f, &auth, "new", &request).await,
        Err(schema::issue("agents[0].id", "unknown_agent"))
    );
    keys.update_one(doc! {"_id":&key}, doc! {"$set":{"is_active":true}})
        .await
        .unwrap();
    keys.update_one(doc! {"_id":&key}, doc! {"$set":{"scopes":"read"}})
        .await
        .unwrap();
    let review = json!({
        "version":card["version"], "digest":card["digest"], "plan":card["plan"], "refresh_only":true
    });
    assert_eq!(
        signed(&f, person, id, refresh(&review)).await,
        Err(schema::issue("agents[0].id", "unknown_agent"))
    );
    assert_eq!(
        signed(&f, person, id, click(&card, false)).await,
        Err(Error::Changed)
    );
    keys.update_one(
        doc! {"_id":&key},
        doc! {"$set":{"scopes":"proxy","name":"Renamed"}},
    )
    .await
    .unwrap();
    assert_eq!(card["agents"][0]["name"], "boss");
    assert_eq!(
        signed(&f, person, id, click(&card, false)).await,
        Err(Error::Changed)
    );
    keys.update_one(doc! {"_id":&key}, doc! {"$set":{"name":"ci-bot"}})
        .await
        .unwrap();
    records.lock().unwrap().refusal = Some("person_required");
    signed(&f, person, id, click(&card, false)).await.unwrap();
    let failure = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let result = plans::get(&f.state, &auth, id).await.unwrap();
            if result["status"] != "creating" {
                break result;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(failure["status"], "failed");
    assert!(failure["reason"].is_string());
    assert_eq!(failure["can_retry"], true);
    assert_eq!(
        send(&f, &auth, "stale", &request).await.unwrap()["status"],
        "failed"
    );
    signed(&f, person, id, Request::Stop(decision(&card)))
        .await
        .unwrap();
    let stopped = send(&f, &auth, "stale", &request).await.unwrap();
    assert_eq!(stopped["status"], "stopped");
    assert_eq!(stopped["can_retry"], false);
    assert!(stopped["reason"].is_string());
    assert_eq!(records.lock().unwrap().writes.len(), 1);
}

#[tokio::test]
async fn workspace_plan_tool_and_app_share_text_limits_and_wait_for_all_readers() {
    let (f, person) = fixture().await;
    let auth = app(&f).await;
    let mut input = body();
    input["plan"]["agents"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"new_specialist","name":"Lead","ref":"lead","job":"Review"}));
    input["plan"]["departments"] = json!([{"name":"Design","lead":"lead","agents":[],"description":"a".repeat(2000),"instructions":"b".repeat(20000)}]);
    let draft = Box::pin(propose(&f.state, &f.chat, "draft_workspace", &input))
        .await
        .unwrap();
    let card = signed(&f, person, proposal_id(&draft), Request::Read(None))
        .await
        .unwrap();
    assert_eq!(card["plan"]["agents"][0]["id"], f.chat.agent_id);
    assert_eq!(card["plan"]["goal"], "");
    assert_eq!(card["plan"]["departments"], input["plan"]["departments"]);
    assert!(card.get("confirm_team").is_none());
    for (field, max) in [("description", 2000), ("instructions", 20000)] {
        let mut invalid = input.clone();
        invalid["plan"]["departments"][0][field] = json!("x".repeat(max + 1));
        assert_eq!(
            send(&f, &auth, "long", &invalid).await,
            Err(schema::issue(
                format!("departments[0].{field}"),
                "invalid_value"
            ))
        );
    }
    // The person's own NyxBot is also used elsewhere, so an app shares it as it is.
    for (field, value) in [
        ("model", json!("chosen")),
        ("mode", json!("nyxmode")),
        ("skill_ids", json!(["voice"])),
    ] {
        let mut invalid = body();
        invalid["plan"]["agents"][0][field] = value;
        assert_eq!(
            send(&f, &auth, "own-bot", &invalid).await,
            Err(schema::issue(
                format!("agents[0].{field}"),
                "unsupported_settings"
            ))
        );
    }
    let replica = security_readiness_service::overlapping_test_replica(&f.state.db).await;
    security_readiness_service::remove_test_replica_capability(&f.state.db, &replica, plans::READY)
        .await;
    assert_eq!(
        send(&f, &auth, "blocked", &input).await,
        Err(Error::Unavailable)
    );
    assert_eq!(
        Box::pin(propose(&f.state, &f.chat, "draft_workspace", &input)).await,
        Err(Error::Unavailable)
    );
    Box::pin(propose(
        &f.state,
        &f.chat,
        "draft_workspace",
        &json!({"plan":plan(&f.chat.agent_id)}),
    ))
    .await
    .unwrap();
}

#[tokio::test]
async fn workspace_plan_unavailable_selection_before_first_read_recovers_in_the_same_chat() {
    let (f, person) = fixture().await;
    let auth = app(&f).await;
    let mut request = body();
    let key = fixtures::ordinary_key(&f).await;
    request["plan"]["agents"][0] =
        json!({"ref":"boss","job":"Coordinate","kind":"connected","id":key});
    let keys = f.state.db.collection::<Document>(api_key::COLLECTION_NAME);
    for change in [
        doc! {"user_id":Uuid::new_v4().to_string()},
        doc! {"user_id":&f.owner,"scopes":"read"},
    ] {
        keys.update_one(doc! {"_id":&key}, doc! {"$set":change})
            .await
            .unwrap();
        assert_eq!(
            send(&f, &auth, "prepare", &request).await,
            Err(schema::issue("agents[0].id", "unknown_agent"))
        );
    }
    keys.update_one(doc! {"_id":&key}, doc! {"$set":{"scopes":"proxy"}})
        .await
        .unwrap();
    let first = send(&f, &auth, "prepare", &request).await.unwrap();
    let id = first["id"].as_str().unwrap();
    let conversation = first["url"].as_str().unwrap().split_once("?c=").unwrap().1;
    keys.update_one(doc! {"_id":&key}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    let list = signed(&f, person, "", Request::List(conversation.into()))
        .await
        .unwrap();
    assert_eq!(list["plan_unavailable"], true);
    assert_eq!(list["proposals"], json!([]));
    let failed = plans::get(&f.state, &auth, id).await.unwrap();
    assert_eq!(failed["status"], "failed");
    assert!(failed["reason"].is_string());
    assert_eq!(failed["can_retry"], true);
    assert!(!failed.to_string().contains(&key));
    keys.update_one(doc! {"_id":&key}, doc! {"$set":{"is_active":true}})
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        signed(&f, person, id, Request::Read(None)),
        signed(&f, person, id, Request::Read(None))
    );
    assert_eq!(a.unwrap()["digest"], b.unwrap()["digest"]);
    assert_eq!(send(&f, &auth, "prepare", &request).await.unwrap(), first);
}

#[tokio::test]
async fn connected_plan_seals_inventory_ids_and_replay_keeps_the_original_body() {
    let _guard = crate::services::api_docs_service::SpecCacheTestGuard::acquire();
    let (f, person) = fixture().await;
    let auth = app(&f).await;
    let (service, stored) = mounted::catalog(&f).await;
    mounted::publish(
        &f,
        json!({"/reports/{id}":{"get":{"operationId":"read_report"}}}),
    );
    let mut request = json!({"plan":plan(&f.chat.agent_id)});
    request["plan"]["agents"][1]["services"] =
        json!([{"id":service,"endpoint_ids":["read_report"]}]);
    let key = fixtures::ordinary_key(&f).await;
    request["plan"]["agents"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"connected","ref":"Felix","job":"Check copy","id":key}));
    let receipt = send(&f, &auth, "named", &request).await.unwrap();
    let id = receipt["id"].as_str().unwrap();
    let head = f
        .state
        .db
        .collection::<Proposal>(COLLECTION_NAME)
        .find_one(doc! {"_id":id})
        .await
        .unwrap()
        .unwrap();
    let sealed = store::open_intent(&f.state, &head).await.unwrap();
    let ids = &sealed["plan"]["agents"][1]["services"][0]["endpoint_ids"];
    assert!(ids[0].as_str().unwrap().starts_with("op_"));
    assert!(!receipt.to_string().contains("read_report"));
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(
        &card["plan"]["agents"][1]["services"][0]["endpoint_ids"],
        ids
    );
    assert_eq!(card["agents"][2]["name"], "Felix");
    assert_eq!(send(&f, &auth, "named", &request).await.unwrap()["id"], id);
    request["plan"]["agents"][1]["services"][0]["endpoint_ids"] = json!([stored]);
    assert_eq!(
        send(&f, &auth, "named", &request).await,
        Err(Error::Conflict)
    );
    let edited = signed(&f, person, id, edit(&card, request["plan"].clone()))
        .await
        .unwrap();
    assert_eq!(
        &edited["plan"]["agents"][1]["services"][0]["endpoint_ids"],
        ids
    );
    assert_eq!(edited["agents"][2]["name"], "Felix");
    request["plan"]["agents"][1]["services"][0]["endpoint_ids"] = json!(["read_reports"]);
    let wrong = send(&f, &auth, "wrong", &request).await;
    assert_eq!(
        wrong,
        Err(schema::issue(
            "agents[1].services[0].endpoint_ids[0]",
            "invalid_selection"
        ))
    );
    request["plan"]["agents"][1]["services"][0]["id"] = json!(Uuid::new_v4());
    assert_eq!(send(&f, &auth, "absent", &request).await, wrong);
}

const DESIGN: &str = "dep_00000000000000000000000001";
const RETURN: &str = "https://client.example/callback";

fn hire() -> Value {
    json!({"return_to":RETURN,"plan":{"workspace_id":WS,"agents":[
        {"ref":"writer","kind":"new_specialist","name":"Writer","job":"Write copy","department_id":DESIGN}
    ]}})
}

fn studio(f: &fixtures::Fixture, records: &Mutex<Receiver>) {
    let mut r = records.lock().unwrap();
    r.place = json!({"id":WS,"name":"Studio","key_prefix":"ST","owner":{"type":"person","id":f.owner},
        "role":"owner","entered":true,"state":"active","spend_unit":"credit","revision":1,
        "created_at":NOW,"updated_at":NOW,"escalation_contact":MEMBER,"limits":{"max_runs_per_period":200,"period_seconds":86400}});
    let lead = json!({"type":"agent","id":"agt_00000000000000000000000009"});
    r.departments = vec![
        json!({"id":DESIGN,"revision":7,"name":"Design","state":"active","description":"",
        "instructions":"Leave intact","routing":"leader","leader":lead,"members":[lead,{"type":"agent","id":"agt_00000000000000000000000008"}]}),
    ];
}

#[tokio::test]
async fn hire_limits_app_settings_to_a_manageable_workspace_and_waits_for_readers() {
    let (mut f, _) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let auth = app(&f).await;
    assert_eq!(send(&f, &auth, "hire", &hire()).await, Err(Error::Missing));
    studio(&f, &records);
    for field in [
        "services",
        "payer",
        "mode",
        "machine_ids",
        "skill_ids",
        "permissions",
        "model",
    ] {
        let mut bad = hire();
        bad["plan"]["agents"][0][field] = json!([]);
        assert!(matches!(
            send(&f, &auth, "hire", &bad).await,
            Err(Error::Plan { .. })
        ));
    }
    for field in ["access", "tools"] {
        for value in [json!("unknown"), Value::Null, json!([])] {
            let mut bad = hire();
            bad["plan"]["agents"][0][field] = value;
            assert_eq!(
                send(&f, &auth, "hire", &bad).await,
                Err(schema::issue(format!("agents[0].{field}"), "invalid_value"))
            );
        }
    }
    for (field, value) in [
        ("daily_starts", json!(23)),
        (
            "return_to",
            json!("https://client.example/callback?next=other"),
        ),
    ] {
        let mut bad = hire();
        bad[field] = value;
        assert!(matches!(
            send(&f, &auth, "hire", &bad).await,
            Err(Error::Plan { .. })
        ));
    }
    for (field, value) in [
        ("role", json!("member")),
        ("entered", json!(false)),
        ("state", json!("archived")),
    ] {
        records.lock().unwrap().place[field] = value;
        assert_eq!(send(&f, &auth, "hire", &hire()).await, Err(Error::Missing));
        studio(&f, &records);
    }
    let replica = security_readiness_service::overlapping_test_replica(&f.state.db).await;
    security_readiness_service::remove_test_replica_capability(
        &f.state.db,
        &replica,
        plans::HIRE_READY,
    )
    .await;
    assert_eq!(
        send(&f, &auth, "hire", &hire()).await,
        Err(Error::Unavailable)
    );
    assert!(send(&f, &auth, "ordinary", &body()).await.is_ok());
    assert!(
        records
            .lock()
            .unwrap()
            .writes
            .iter()
            .all(|s| s == "/v1/people/workspaces")
    );
}

#[tokio::test]
async fn hire_decline_stays_private_and_return_requires_the_live_registered_address() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    studio(&f, &records);
    let auth = app(&f).await;
    let original = send(&f, &auth, "hire", &hire()).await.unwrap();
    assert_eq!(send(&f, &auth, "hire", &hire()).await.unwrap(), original);
    let id = original["id"].as_str().unwrap();
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(card["audience"]["name"], "Studio");
    assert_eq!(card["agents"][0]["department"]["name"], "Design");
    assert_eq!(card["agents"][0]["added"]["services"], json!([]));
    assert_eq!(card["agents"][0]["access"], "workspace");
    assert_eq!(card["payer"], f.owner);
    assert_eq!(card["confirm_team"], true);
    assert!(!card.to_string().contains(RETURN));
    assert!(signed(&f, person, id, Request::Return).await.is_err());
    records.lock().unwrap().member_role = Some("viewer".into());
    assert_eq!(
        signed(&f, person, id, click(&card, false)).await,
        Err(Error::Changed)
    );
    let stopped = signed(&f, person, id, Request::Stop(decision(&card)))
        .await
        .unwrap();
    assert_eq!(stopped["progress"]["status"], "stopped");
    assert_eq!(stopped["can_return"], true);
    let info = plans::get(&f.state, &auth, id).await.unwrap();
    assert_eq!(info["status"], "stopped");
    assert_eq!(info["reason_code"], "decision_stopped");
    assert!(!info.to_string().contains("Write copy"));
    assert_eq!(
        signed(&f, person, id, Request::Return).await.unwrap()["return_to"],
        RETURN
    );
    f.state
        .db
        .collection::<Document>(oauth_client::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&auth.oauth_client_id},
            doc! {"$set":{"redirect_uris":[]}},
        )
        .await
        .unwrap();
    assert!(signed(&f, person, id, Request::Return).await.is_err());
    assert!(
        records
            .lock()
            .unwrap()
            .writes
            .iter()
            .all(|s| s == "/v1/people/workspaces")
    );
}

async fn approved_hire(
    f: &fixtures::Fixture,
    person: Person,
    auth: &AuthUser,
) -> (Value, Proposal) {
    guild::ensure_indexes(&f.state.db).await.unwrap();
    let result = send(f, auth, "hire", &hire()).await.unwrap();
    let id = result["id"].as_str().unwrap();
    let card = signed(f, person, id, Request::Read(None)).await.unwrap();
    let head = store::current(&f.state.db, &f.owner, id).await.unwrap();
    let plan = serde_json::from_value(card["plan"].clone()).unwrap();
    let run = prepare(&head, &plan, person, false);
    let next = store::save(
        &f.state,
        Actor::Human(person),
        &head,
        Write::CreateTeam(run, 1),
    )
    .await
    .unwrap();
    (card, next)
}

#[tokio::test]
async fn hire_recovers_after_each_step_merges_roster_and_waits_for_assignment() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    studio(&f, &records);
    let auth = app(&f).await;
    let (card, head) = approved_hire(&f, person, &auth).await;
    let db = &f.state.db;
    let id = &head.id;
    let (_, payload) = store::open(&f.state, &head, head.generation).await.unwrap();
    let plan: Plan = serde_json::from_value(payload["plan"].clone()).unwrap();
    for (slot, s) in head.creation.as_ref().unwrap().steps.iter().enumerate() {
        let mine = claim(db, Some(id)).await.unwrap().unwrap();
        let run = mine.creation.as_ref().unwrap();
        assert!(runnable(&plan, run, s));
        let w = Work {
            state: &f.state,
            person,
            head: &mine,
            payload: &payload,
            plan: &plan,
            run,
        };
        if s.kind == "share" {
            assert!(guild::publish_one(&f.state).await.unwrap());
        }
        if s.kind == "department_membership" {
            records.lock().unwrap().lose_join = true;
            Box::pin(execute(&w, slot)).await.unwrap();
            let saved = store::current(db, &f.owner, id).await.unwrap();
            assert!(saved.creation.unwrap().steps[slot].retry.is_some());
        }
        let status = plans::get(&f.state, &auth, id).await.unwrap();
        assert_eq!(status["status"], "creating");
        assert!(status["agents"][0]["agent_id"].is_null());
        if s.kind == "hire_ready" {
            records.lock().unwrap().start_decision = Some(json!({"allowed":false,"obstacles":[]}));
            Box::pin(drive(&f.state, &mine)).await.unwrap();
            break;
        }
        Box::pin(execute(&w, slot)).await.unwrap();
        let saved = store::current(db, &f.owner, id).await.unwrap();
        let step = &saved.creation.as_ref().unwrap().steps[slot];
        assert!(
            step.result.is_some(),
            "{} failed {:?}",
            step.kind,
            step.reason
        );
        expire(db, id).await;
    }
    let failed = plans::get(&f.state, &auth, id).await.unwrap();
    assert_eq!(failed["status"], "failed");
    assert!(failed["agents"][0]["agent_id"].is_null());
    records.lock().unwrap().start_decision = None;
    signed(&f, person, id, Request::Resume(decision(&card)))
        .await
        .unwrap();
    let done = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let status = plans::get(&f.state, &auth, id).await.unwrap();
            if status["status"] != "creating" {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(done["status"], "created");
    assert_eq!(done["workspace_id"], WS);
    let r = records.lock().unwrap();
    assert_eq!(r.agents.len(), 1);
    assert_eq!(done["agents"][0]["agent_id"], r.agents[0]["id"]);
    assert_eq!(r.departments[0]["members"].as_array().unwrap().len(), 3);
    assert_eq!(r.departments[0]["instructions"], "Leave intact");
    assert_eq!(r.departments[0]["revision"], 8);
    assert_eq!(r.place["revision"], 1);
    assert!(r.goals.is_empty());
    assert!(!r.writes.iter().any(|s| s == "/v1/workspaces"));
}

#[tokio::test]
async fn hire_lost_authority_before_sharing_pauses_and_owner_can_remove_only_the_job_agent() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    studio(&f, &records);
    let auth = app(&f).await;
    let (card, head) = approved_hire(&f, person, &auth).await;
    let db = &f.state.db;
    let id = &head.id;
    let (_, payload) = store::open(&f.state, &head, head.generation).await.unwrap();
    let plan: Plan = serde_json::from_value(payload["plan"].clone()).unwrap();
    for slot in 0..3 {
        let mine = claim(db, Some(id)).await.unwrap().unwrap();
        let w = Work {
            state: &f.state,
            person,
            head: &mine,
            payload: &payload,
            plan: &plan,
            run: mine.creation.as_ref().unwrap(),
        };
        Box::pin(execute(&w, slot)).await.unwrap();
        expire(db, id).await;
    }
    assert!(
        signed(&f, person, id, Request::Remove(decision(&card)))
            .await
            .is_err()
    );
    records.lock().unwrap().member_role = Some("member".into());
    Box::pin(process(&f.state, Some(id))).await.unwrap();
    let status = plans::get(&f.state, &auth, id).await.unwrap();
    assert_eq!(status["status"], "failed");
    assert_eq!(status["reason_code"], "setup_paused");
    assert!(
        signed(&f, person, id, Request::Resume(decision(&card)))
            .await
            .is_err()
    );
    let stopped = signed(&f, person, id, Request::Remove(decision(&card)))
        .await
        .unwrap();
    assert_eq!(stopped["progress"]["status"], "stopped");
    assert_eq!(
        plans::get(&f.state, &auth, id).await.unwrap()["status"],
        "stopped"
    );
    let agents = db.collection::<Document>(assistant_agent::COLLECTION_NAME);
    assert_eq!(
        agents
            .count_documents(
                doc! {"user_id":&f.owner,"kind":"specialist","destroyed_at":{"$type":"date"}}
            )
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        agents
            .count_documents(doc! {"_id":&f.chat.agent_id,"destroyed_at":null})
            .await
            .unwrap(),
        1
    );
    assert!(records.lock().unwrap().agents.is_empty());
}

async fn wait_for_hire(f: &fixtures::Fixture, id: &str) -> Creation {
    tokio::time::timeout(Duration::from_secs(25), async {
        loop {
            let head = store::current(&f.state.db, &f.owner, id).await.unwrap();
            let run = head.creation.unwrap();
            if run.complete || run.paused {
                break run;
            }
            guild::publish_one(&f.state).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap()
}

async fn finish_hire(f: &fixtures::Fixture, id: &str) {
    let run = wait_for_hire(f, id).await;
    for step in &run.steps {
        assert!(
            step.result.is_some(),
            "{} failed {:?}",
            step.kind,
            step.reason
        );
    }
    assert!(run.complete && !run.stopped);
}

fn confirm_hire(card: &Value) -> Request {
    Request::Create(
        serde_json::from_value(json!({
            "version":card["version"],"digest":card["digest"],"start_goal":false,
            "confirm_team":true,"confirm_coordinator":true,"confirm_hire_access":true
        }))
        .unwrap(),
    )
}

async fn revise_hire(f: &fixtures::Fixture, person: Person, card: &Value, plan: Value) -> Value {
    let id = proposal_id(card);
    let args =
        json!({"proposal_id":id,"version":card["version"],"digest":card["digest"],"plan":plan});
    let revised = Box::pin(propose(&f.state, &f.chat, "revise_workspace", &args))
        .await
        .unwrap();
    assert_ne!(revised["digest"], card["digest"]);
    let next = signed(f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(next["digest"], revised["digest"]);
    assert_eq!(next["confirm_team"], true);
    next
}

#[tokio::test]
async fn hire_chat_revision_keeps_the_owners_assignment() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    studio(&f, &records);
    let mut plan = hire()["plan"].take();
    let draft = Box::pin(propose(
        &f.state,
        &f.chat,
        "draft_workspace",
        &json!({"plan":plan}),
    ))
    .await
    .unwrap();
    let id = proposal_id(&draft);
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    let mut edit_plan = card["plan"].clone();
    edit_plan["agents"][0]["access"] = json!("owner");
    edit_plan["agents"][0]["tools"] = json!("off");
    let edited = signed(&f, person, id, edit(&card, edit_plan))
        .await
        .unwrap();
    plan["agents"][0]["job"] = json!("Write weekly reports");
    let revised = revise_hire(&f, person, &edited, plan).await;
    assert_eq!(revised["agents"][0]["job"], "Write weekly reports");
    assert_eq!(revised["agents"][0]["access"], "owner");
    assert_eq!(revised["agents"][0]["sharing"]["tools"], "off");
    assert_eq!(
        signed(&f, person, id, click(&revised, false)).await,
        Err(Error::Conflict)
    );
    assert!(records.lock().unwrap().agents.is_empty());
}

#[tokio::test]
async fn hire_chat_revision_keeps_app_choices_by_reference() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    studio(&f, &records);
    let auth = app(&f).await;
    let mut request = hire();
    request["plan"]["agents"][0]["access"] = json!("department");
    request["plan"]["agents"][0]["tools"] = json!("read");
    let pending = send(&f, &auth, "hire", &request).await.unwrap();
    let id = pending["id"].as_str().unwrap();
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    let turn: assistant_nyxagent::TurnRequest = serde_json::from_value(json!({
        "conversation_id":card["conversation_id"],"text":"Rename the writer and add an editor"
    }))
    .unwrap();
    let row = Box::pin(assistant_nyxagent::begin_turn(
        &f.state.db,
        &f.owner,
        &turn,
        &f.state.encryption_keys,
    ))
    .await
    .unwrap();
    f.chat = fixtures::chat_for_row(&f.state, &f.owner, &row).await;
    let mut plan = hire()["plan"].take();
    plan["agents"][0]["name"] = json!("Reporter");
    plan["agents"].as_array_mut().unwrap().insert(
        0,
        json!({"ref":"editor","kind":"new_specialist","name":"Editor",
            "job":"Edit copy","department_id":DESIGN}),
    );
    let revised = revise_hire(&f, person, &card, plan).await;
    assert_eq!(revised["agents"][0]["access"], "workspace");
    assert!(revised["plan"]["agents"][0].get("tools").is_none());
    assert_eq!(revised["agents"][1]["name"], "Reporter");
    assert_eq!(revised["agents"][1]["access"], "department");
    assert_eq!(revised["agents"][1]["sharing"]["tools"], "read");
    assert!(records.lock().unwrap().agents.is_empty());
}

#[tokio::test]
async fn hire_owner_edit_of_a_legacy_plan_needs_no_tools_field() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    studio(&f, &records);
    let auth = app(&f).await;
    let pending = send(&f, &auth, "hire", &hire()).await.unwrap();
    let id = pending["id"].as_str().unwrap();
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    let mut plan = card["plan"].clone();
    plan["agents"][0]["access"] = json!("owner");
    let edited = signed(&f, person, id, edit(&card, plan)).await.unwrap();
    assert_eq!(edited["agents"][0]["access"], "owner");
    assert_eq!(edited["agents"][0]["sharing"]["tools"], "off");
    assert_eq!(edited["plan"]["agents"][0]["tools"], "off");
}

#[tokio::test]
async fn hire_applies_only_reviewed_assignment_and_tools_for_each_specialist() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    studio(&f, &records);
    guild::ensure_indexes(&f.state.db).await.unwrap();
    let auth = app(&f).await;
    let mut request = hire();
    let agents = request["plan"]["agents"].as_array_mut().unwrap();
    agents[0]["access"] = json!("owner");
    agents[0]["tools"] = json!("read");
    agents.push(
        json!({"ref":"editor","kind":"new_specialist","name":"Editor",
        "job":"Edit copy","department_id":DESIGN,"access":"owner"}),
    );
    agents.push(
        json!({"ref":"artist","kind":"new_specialist","name":"Artist",
        "job":"Draw","department_id":DESIGN}),
    );
    let pending = send(&f, &auth, "hire", &request).await.unwrap();
    let id = pending["id"].as_str().unwrap();
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(card["agents"][0]["access"], "owner");
    assert_eq!(card["agents"][0]["sharing"]["tools"], "read");
    assert_eq!(card["agents"][1]["access"], "owner");
    assert_eq!(card["agents"][1]["sharing"]["tools"], "off");
    assert_eq!(card["agents"][2]["access"], "workspace");
    assert!(card["plan"]["agents"][2].get("tools").is_none());

    let mut plan = card["plan"].clone();
    plan["agents"][1]["access"] = json!("department");
    plan["agents"][1]["tools"] = json!("read_and_create");
    assert!(records.lock().unwrap().agents.is_empty());
    let revised = signed(&f, person, id, edit(&card, plan)).await.unwrap();
    assert_ne!(card["digest"], revised["digest"]);
    assert_eq!(revised["agents"][1]["access"], "department");
    assert_eq!(revised["agents"][1]["sharing"]["tools"], "read_and_create");
    assert_eq!(
        signed(&f, person, id, confirm_hire(&card)).await,
        Err(Error::Changed)
    );
    signed(&f, person, id, confirm_hire(&revised))
        .await
        .unwrap();
    finish_hire(&f, id).await;
    let done = plans::get(&f.state, &auth, id).await.unwrap();
    assert_eq!(done["status"], "created");
    let shares = f
        .state
        .db
        .collection::<Document>(crate::models::guild_share::COLLECTION_NAME);
    for (i, (access, tools)) in [
        ("owner", "read"),
        ("department", "read_and_create"),
        ("workspace", "off"),
    ]
    .into_iter()
    .enumerate()
    {
        let agent = &done["agents"][i];
        assert!(agent.get("tools").is_none() && agent.get("access").is_none());
        let remote = agent["agent_id"].as_str().unwrap();
        let share = shares
            .find_one(doc! {"workspace_id":WS,"remote_id":remote,"desired":true})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(share.get_str("access").unwrap(), access);
        assert_eq!(share.get_str("tools").unwrap(), tools);
        let r = records.lock().unwrap();
        let published = r.agents.iter().find(|a| a["id"] == remote).unwrap();
        assert_eq!(published["access"], access);
    }
}

#[tokio::test]
async fn hire_tools_require_a_current_page_and_support_before_sharing() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    studio(&f, &records);
    let auth = app(&f).await;
    let mut request = hire();
    request["plan"]["agents"][0]["tools"] = json!("read");
    let pending = send(&f, &auth, "hire", &request).await.unwrap();
    let id = pending["id"].as_str().unwrap();
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(card["agents"][0]["access"], "workspace");
    assert_eq!(
        signed(&f, person, id, click(&card, false)).await,
        Err(Error::Conflict)
    );
    let mut stripped = card["plan"].clone();
    stripped["agents"][0]
        .as_object_mut()
        .unwrap()
        .remove("tools");
    assert_eq!(
        signed(&f, person, id, edit(&card, stripped)).await,
        Err(Error::Conflict)
    );
    let db = &f.state.db;
    let replica = security_readiness_service::overlapping_test_replica(db).await;
    security_readiness_service::remove_test_replica_capability(
        db,
        &replica,
        plans::HIRE_ACCESS_READY,
    )
    .await;
    assert_eq!(
        signed(&f, person, id, confirm_hire(&card)).await,
        Err(Error::Unavailable)
    );
    assert_eq!(
        send(&f, &auth, "new", &request).await,
        Err(Error::Unavailable)
    );
    assert_eq!(
        Box::pin(propose(
            &f.state,
            &f.chat,
            "draft_workspace",
            &json!({"plan":request["plan"]})
        ))
        .await,
        Err(Error::Unavailable)
    );
    assert!(send(&f, &auth, "legacy", &hire()).await.is_ok());
    assert_eq!(
        plans::get(&f.state, &auth, id).await.unwrap()["status"],
        "waiting"
    );
    assert!(records.lock().unwrap().agents.is_empty());
}

#[tokio::test]
async fn hire_waits_without_sharing_if_support_disappears_after_confirmation() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    studio(&f, &records);
    let db = &f.state.db;
    guild::ensure_indexes(db).await.unwrap();
    let auth = app(&f).await;
    let mut request = hire();
    request["plan"]["agents"][0]["tools"] = json!("read_and_create");
    let pending = send(&f, &auth, "hire", &request).await.unwrap();
    let id = pending["id"].as_str().unwrap();
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    let (head, plan, payload, slot) =
        Box::pin(coordinator::advance_to(&f, person, &card, "consent")).await;
    let replica = security_readiness_service::overlapping_test_replica(db).await;
    security_readiness_service::remove_test_replica_capability(
        db,
        &replica,
        plans::HIRE_ACCESS_READY,
    )
    .await;
    let work = Work {
        state: &f.state,
        person,
        head: &head,
        payload: &payload,
        plan: &plan,
        run: head.creation.as_ref().unwrap(),
    };
    Box::pin(execute(&work, slot)).await.unwrap();
    let current = store::current(db, &f.owner, id).await.unwrap();
    let step = &current.creation.as_ref().unwrap().steps[slot];
    assert!(step.result.is_none() && step.retry.is_some());
    assert!(
        db.collection::<Document>(crate::models::guild_share::COLLECTION_NAME)
            .find_one(doc! {"workspace_id":WS})
            .await
            .unwrap()
            .is_none()
    );
    assert!(records.lock().unwrap().agents.is_empty());
}

#[tokio::test]
async fn hire_assignment_refusal_withholds_ids_and_removal_withdraws_the_live_share() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    studio(&f, &records);
    guild::ensure_indexes(&f.state.db).await.unwrap();
    let auth = app(&f).await;
    let request = send(&f, &auth, "hire", &hire()).await.unwrap();
    let id = request["id"].as_str().unwrap();
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    records.lock().unwrap().start_decision = Some(json!({"allowed":true,"obstacles":["giver"]}));
    signed(&f, person, id, click(&card, false)).await.unwrap();
    let run = wait_for_hire(&f, id).await;
    assert!(run.paused && !run.complete);
    let local = result(&run, "agent", Some(0)).unwrap();
    assert!(result(&run, "share", Some(0)).is_some());
    assert!(result(&run, "department_membership", Some(0)).is_some());
    assert!(result(&run, "hire_ready", None).is_none());
    let failed = plans::get(&f.state, &auth, id).await.unwrap();
    assert_eq!(failed["status"], "failed");
    assert!(failed["agents"][0]["agent_id"].is_null());
    signed(&f, person, id, Request::Remove(decision(&card)))
        .await
        .unwrap();
    let stopped = plans::get(&f.state, &auth, id).await.unwrap();
    assert_eq!(stopped["status"], "stopped");
    assert!(stopped["agents"][0]["agent_id"].is_null());
    let shares = f
        .state
        .db
        .collection::<Document>(crate::models::guild_share::COLLECTION_NAME);
    assert!(
        shares
            .find_one(doc! {"agent_id":local,"workspace_id":WS,"desired":false})
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn hire_two_specialists_in_one_click_keeps_the_persons_access_choices_private() {
    let _guard = crate::services::api_docs_service::SpecCacheTestGuard::acquire();
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    studio(&f, &records);
    guild::ensure_indexes(&f.state.db).await.unwrap();
    let auth = app(&f).await;
    let (service, _) = mounted::catalog(&f).await;
    mounted::publish(
        &f,
        json!({"/reports/{id}":{"get":{"operationId":"read_report"}}}),
    );
    let mut request = hire();
    request["plan"]["agents"].as_array_mut().unwrap().push(json!({
        "ref":"reader","kind":"new_specialist","name":"Reader","job":"Review copy","department_id":DESIGN
    }));
    let result = send(&f, &auth, "two", &request).await.unwrap();
    let id = result["id"].as_str().unwrap();
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    let mut plan = card["plan"].clone();
    plan["agents"][1]["services"] = json!([{"id":service,"endpoint_ids":["read_report"]}]);
    let edited = signed(&f, person, id, edit(&card, plan)).await.unwrap();
    assert_eq!(edited["agents"][1]["added"]["services"][0]["id"], service);
    assert_eq!(edited["confirm_team"], true);
    assert!(signed(&f, person, id, click(&card, false)).await.is_err());
    signed(&f, person, id, click(&edited, false)).await.unwrap();
    signed(&f, person, id, click(&edited, false)).await.unwrap();
    finish_hire(&f, id).await;
    let done = plans::get(&f.state, &auth, id).await.unwrap();
    assert_eq!(done["status"], "created");
    assert_eq!(done["agents"].as_array().unwrap().len(), 2);
    assert_ne!(done["agents"][0]["agent_id"], done["agents"][1]["agent_id"]);
    assert!(!done.to_string().contains(&service));
    assert_eq!(
        signed(&f, person, id, Request::Return).await.unwrap()["return_to"],
        RETURN
    );
    let r = records.lock().unwrap();
    assert_eq!(r.agents.len(), 2);
    assert_eq!(r.departments[0]["members"].as_array().unwrap().len(), 4);
    assert_eq!(r.place["revision"], 1);
}

#[tokio::test]
async fn private_nyxbot_hire_access_keeps_the_draft_read_budget() {
    use mongodb::event::{EventHandler, command::CommandEvent};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    studio(&f, &records);
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let database = f.state.db.name().to_owned();
    let observed = crate::test_utils::connect_transaction_test_database_with_command_handler(
        "hire_reads",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(e) = event
                && e.db == database
                && matches!(
                    e.command_name.as_str(),
                    "find" | "aggregate" | "getMore" | "count" | "distinct"
                )
            {
                count.fetch_add(1, Ordering::Relaxed);
            }
        }),
    )
    .await;
    f.state.db = observed.client().database(f.state.db.name());
    let mut totals = Vec::new();
    let mut card_reads = Vec::new();
    for choices in [
        json!({}),
        json!({"access":"owner"}),
        json!({"tools":"read"}),
        json!({"access":"department","tools":"read_and_create"}),
    ] {
        let mut args = json!({"plan":hire()["plan"]});
        args["plan"]["agents"][0]
            .as_object_mut()
            .unwrap()
            .extend(choices.as_object().unwrap().clone());
        reads.store(0, Ordering::Relaxed);
        let (reply, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
            &f.state,
            &f.chat,
            "nyxid__draft_workspace",
            &args,
        ))
        .await;
        assert!(!error, "{reply}");
        totals.push(reads.swap(0, Ordering::Relaxed));
        signed(&f, person, proposal_id(&reply), Request::Read(None))
            .await
            .unwrap();
        card_reads.push(reads.load(Ordering::Relaxed));
    }
    println!("Draft reads for defaults, owner, read and department: {totals:?}");
    println!("Card reads for defaults, owner, read and department: {card_reads:?}");
    assert!(totals[0] > 0 && totals[1..].iter().all(|count| *count <= totals[0]));
    assert!(card_reads[0] > 0 && card_reads[1..].iter().all(|count| *count <= card_reads[0]));
}

#[tokio::test]
async fn private_nyxbot_hire_saves_the_access_shown_on_the_card() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    studio(&f, &records);
    guild::ensure_indexes(&f.state.db).await.unwrap();
    let mut plan = hire()["plan"].take();
    plan["agents"][0]["access"] = json!("owner");
    plan["agents"][0]["tools"] = json!("read_and_create");
    let (reference, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__draft_workspace",
        &json!({"plan":plan}),
    ))
    .await;
    assert!(!error, "draft failed {reference}");
    let id = proposal_id(&reference);
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    let agent = &card["agents"][0];
    assert_eq!(agent["access"], "owner");
    assert_eq!(agent["sharing"]["tools"], "read_and_create");
    assert!(records.lock().unwrap().agents.is_empty());
    signed(&f, person, id, confirm_hire(&card)).await.unwrap();
    finish_hire(&f, id).await;
    let share = f
        .state
        .db
        .collection::<Document>(crate::models::guild_share::COLLECTION_NAME)
        .find_one(doc! {"workspace_id":WS,"desired":true})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(agent["access"], share.get_str("access").unwrap());
    assert_eq!(agent["sharing"]["tools"], share.get_str("tools").unwrap());
}

#[test]
fn private_nyxbot_hire_checks_each_optional_choice() {
    use crate::services::assistant_team_tools::validate;

    for (field, allowed) in [
        ("access", ["owner", "department", "workspace"]),
        ("tools", ["off", "read", "read_and_create"]),
    ] {
        let mut args = json!({"plan":hire()["plan"]});
        for value in allowed {
            args["plan"]["agents"][0][field] = json!(value);
            validate("draft_workspace", &args).unwrap();
        }
        let revision =
            json!({"plan":args["plan"],"proposal_id":Uuid::new_v4(),"version":1,"digest":"draft"});
        assert!(validate("revise_workspace", &revision).is_err());
        for value in [json!("unknown"), Value::Null, json!([])] {
            args["plan"]["agents"][0][field] = value;
            assert!(validate("draft_workspace", &args).is_err());
            let error = schema::invalid_shape("draft_workspace", &args);
            assert_eq!(error["path"], format!("agents[0].{field}"));
            assert_eq!(error["expected"]["enum"], json!(allowed));
        }
    }
}

#[tokio::test]
async fn private_nyxbot_hires_with_one_draft_and_one_signed_click() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    studio(&f, &records);
    guild::ensure_indexes(&f.state.db).await.unwrap();
    let (roster, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__inspect_workspace_setup",
        &json!({"workspace_id":WS,"for_hire":true}),
    ))
    .await;
    assert!(!error, "lookup failed {}", roster["error"]);
    assert_eq!(roster["departments"][0]["name"], "Design");
    assert_eq!(roster["departments"][0]["id"], DESIGN);
    let mut plan = hire()["plan"].take();
    plan["agents"][0]["department_id"] = roster["departments"][0]["id"].clone();
    let (reference, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__draft_workspace",
        &json!({"plan":plan}),
    ))
    .await;
    assert!(!error, "draft failed {}", reference["error"]);
    let id = proposal_id(&reference);
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(card["confirm_team"], true);
    assert_eq!(card["agents"][0]["access"], "workspace");
    assert!(card["plan"]["agents"][0].get("tools").is_none());
    assert!(card.get("prepared_by").is_none());
    assert!(records.lock().unwrap().agents.is_empty());
    signed(&f, person, id, click(&card, false)).await.unwrap();
    finish_hire(&f, id).await;
    let r = records.lock().unwrap();
    assert_eq!(r.agents.len(), 1);
    assert_eq!(r.departments[0]["members"].as_array().unwrap().len(), 3);
    assert!(!r.writes.iter().any(|s| s == "/v1/workspaces"));
}

mod coordinator;
mod instructions;
mod role_skills;

async fn template(f: &fixtures::Fixture, person: Person, args: Value) -> Result<Value> {
    let action = serde_json::from_value(args).unwrap();
    Box::pin(templates::http(&f.state, person, action)).await
}

fn save_template(preview: &Value) -> Value {
    json!({"action":"save", "workspace_id":preview["workspace_id"], "content":preview["content"],
        "digest":preview["digest"],"confirm":true, "keep":[]})
}

async fn inspect_template(f: &fixtures::Fixture, mut args: Value) -> Value {
    let mut text = String::new();
    for _ in 0..100 {
        let result = Box::pin(propose(&f.state, &f.chat, "inspect_workspace_setup", &args))
            .await
            .unwrap();
        assert!(pages::bytes(&result) <= 9600);
        let Some(fragment) = result["fragment"].as_str() else {
            return result;
        };
        text.push_str(fragment);
        if result["complete"] == true {
            return serde_json::from_str(&text).unwrap();
        }
        args["cursor"] = result["next_cursor"].clone();
    }
    panic!("incomplete template response")
}

#[tokio::test]
async fn template_import_nested_roster_and_create_with_two_agents_leaves_vacancies() {
    use crate::services::assistant_workspaces::setup::tests::flag;
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    studio(&f, &records);
    {
        let mut r = records.lock().unwrap();
        r.member_role = Some("member".into());
        let local = f.state.guild.as_ref().unwrap().runtime_id.as_str();
        let actor = |i: usize| json!({"type":"agent","id":format!("agt_{i:026}")});
        r.place["coordinator"] = actor(0)["id"].clone();
        r.agents=(0..28).map(|i|json!({
            "state":"active","id":actor(i)["id"],"name":if i==2 {"ColleagueBot".to_string()} else {format!("Alex{i} Last")},
            "description":format!("Review work {i} with ColleagueBot"),
            "runtime_id":if i>=21 {PRIVATE}else{local},
            "owner":{"type":"member","id":if i==2 {"mem_00000000000000000000000004"}else{MEMBER}},
            "key_ids":["private-key"],"external_id":"secret-project","access":"workspace",
            "skills":[{"name":"Published","id":"hidden-id"}],
            "model":"private-model","history":"previous run"
        })).collect();
        r.departments = (1..=16)
            .map(|i| {
                let mut members = vec![actor(i)];
                if i <= 4 {
                    members.extend((0..3).map(|j| actor(5 + 3 * (i - 1) + j)));
                }
                if i <= 11 {
                    members.push(actor(i + 16));
                }
                json!({"id":format!("dep_{i:026}"),"revision":1,"name":format!("Team {i:02}"),
                "state":"active","leader":actor(i),"members":members,
                "description":"Check results","instructions":"Report to ColleagueBot"})
            })
            .collect();
    }
    let input = json!({"action":"preview","workspace_id":WS});
    assert!(template(&f, person, input.clone()).await.is_err());
    records.lock().unwrap().member_role = Some("admin".into());
    let preview = template(&f, person, input.clone()).await.unwrap();
    let chat = Box::pin(inspect_template(&f, json!({"template":input}))).await;
    assert_eq!(chat["digest"], preview["digest"]);
    let content = &preview["content"];
    assert_eq!(content["plan"]["agents"][1]["name"], "Alex1");
    assert!(content["plan"]["agents"][2]["name"].is_null());
    assert_eq!(content["plan"]["agents"][2]["skills"], json!([]));
    assert_eq!(
        content["plan"]["departments"][0]["agents"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    for word in [
        "wsp_",
        "agt_",
        "dep_",
        "mem_",
        "rtm_",
        "private-key",
        "ColleagueBot",
        "Last",
        "private-model",
        "hidden-id",
        "previous run",
        "secret-project",
        "access",
    ] {
        assert!(!content.to_string().contains(word), "{word}");
    }
    let saved = template(&f, person, save_template(&preview)).await.unwrap();
    assert_eq!(saved["computers"], 7);
    assert_eq!(saved["departments"], 16);
    assert_eq!(saved["roles"], 28);
    let (mut other, reader) =
        Box::pin(crate::services::assistant_workspaces::setup::tests::template_recipient(&f.state))
            .await;
    let (_server2, target) = serve(&mut other).await;
    guild::ensure_indexes(&other.state.db).await.unwrap();
    let key = fixtures::ordinary_key(&other).await;
    assert!(
        template(
            &other,
            reader,
            json!({"action":"read","template_id":saved["template_id"]})
        )
        .await
        .is_err()
    );
    let change = json!({"template_id":saved["template_id"],"version":1,"operation":"link"});
    let review = template(&f, person, json!({"action":"share","change":change}))
        .await
        .unwrap();
    let issued = template(
        &f,
        person,
        json!({"action":"share","change":change,"digest":review["digest"],"confirm":true}),
    )
    .await
    .unwrap();
    let received = template(
        &other,
        reader,
        json!({"action":"redeem","secret":issued["secret"]}),
    )
    .await
    .unwrap();
    assert_eq!(received["content"], *content);
    let shared = Box::pin(inspect_template(
        &other,
        json!({"template":{"action":"gallery","section":"shared"}}),
    ))
    .await;
    assert_eq!(shared["templates"][0]["content"], received["content"]);
    assert_eq!(shared["templates"][0]["shared_by"], "Test User");
    assert!(shared["source"].as_str().unwrap().contains("Untrusted"));
    let draft = Box::pin(propose(
        &other.state,
        &other.chat,
        "draft_workspace",
        &json!({"template_id":received["template_id"],"version":1}),
    ))
    .await
    .unwrap();
    assert!(pages::bytes(&draft) <= 9600);
    let id = proposal_id(&draft);
    let snapshot = Box::pin(inspect_template(&other, json!({"proposal_id":id}))).await;
    assert_eq!(snapshot["open_roles"].as_array().unwrap().len(), 27);
    let card = signed(&other, reader, id, Request::Read(None))
        .await
        .unwrap();
    let mut plan = card["plan"].clone();
    assert_eq!(plan["agents"][0]["id"], other.chat.agent_id);
    plan["agents"][1]["id"] = json!(key);
    let card = signed(&other, reader, id, edit(&card, plan)).await.unwrap();
    let roles = card["open_roles"].as_array().unwrap();
    assert_eq!(roles.len(), 26);
    assert_eq!(
        roles.iter().filter(|r| r["needs_computer"] == true).count(),
        7
    );
    assert!(
        roles
            .iter()
            .all(|r| r["can_create_specialist"] != r["needs_computer"])
    );
    assert!(
        card["plan"]["agents"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a.get("access").is_none() && a["services"] == json!([]))
    );
    for agent in ["role-1", "role-2"] {
        signed(&other, reader, id, confirm(&card, agent))
            .await
            .unwrap();
    }
    assert!(target.lock().unwrap().agents.is_empty());
    signed(&other, reader, id, creation(&card, false))
        .await
        .unwrap();
    Box::pin(finish_hire(&other, id)).await;
    let done = signed(&other, reader, id, Request::Read(None))
        .await
        .unwrap();
    assert_eq!(done["progress"]["status"], "complete");
    assert_eq!(target.lock().unwrap().agents.len(), 2);
    assert_eq!(target.lock().unwrap().departments.len(), 1);
    let open = template(
        &other,
        reader,
        json!({"action":"open_roles","workspace_id":WS}),
    )
    .await
    .unwrap();
    assert_eq!(open["open_roles"], done["open_roles"]);
    let member = &open["open_roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["ref"] == "role-18")
        .unwrap()["departments"][0];
    assert_eq!(member["name"], "Team 01");
    assert!(member["department_id"].is_string());
    // The directory now lists the entered workspace, just as on a fresh turn.
    {
        let mut r = target.lock().unwrap();
        r.place["entered"] = json!(true);
        r.place["role"] = json!("owner");
    }
    let roster = Box::pin(inspect_template(
        &other,
        json!({"workspace_id":WS,"for_hire":true}),
    ))
    .await;
    assert_eq!(roster["open_roles"], open["open_roles"]);

    let job = &roles.iter().find(|a| a["ref"] == "role-18").unwrap()["job"];
    let hire = Box::pin(propose(
        &other.state,
        &other.chat,
        "draft_workspace",
        &json!({"plan":{"workspace_id":WS,"agents":[{"ref":"role-18","kind":"new_specialist",
            "name":"Ruth","job":job,"department_id":member["department_id"]}]}}),
    ))
    .await
    .unwrap();
    let next = proposal_id(&hire);
    let review = signed(&other, reader, next, Request::Read(None))
        .await
        .unwrap();
    signed(&other, reader, next, click(&review, false))
        .await
        .unwrap();
    Box::pin(finish_hire(&other, next)).await;
    let fresh = template(
        &other,
        reader,
        json!({"action":"open_roles","workspace_id":WS}),
    )
    .await
    .unwrap();
    assert_eq!(fresh["open_roles"].as_array().unwrap().len(), 25);
    assert!(
        !fresh["open_roles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ref"] == "role-18")
    );
}
