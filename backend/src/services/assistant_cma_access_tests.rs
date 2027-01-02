use super::*;
use crate::models::assistant_conversation::{AssistantConversation, TurnOrigin};
use crate::services::{assistant_cma_gateway::access, assistant_nyxagent as engine};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

const LIST: &str = "list_cma_access_requests";
const APPROVE: &str = "approve_cma_access_request";
const DENY: &str = "deny_cma_access_request";
const AGENT: &str = "/api/v1/agents/agt_worker";
const REQUESTS: &str = "/api/v1/agents/agt_worker/access-requests";

async fn owner(name: &str) -> Fixture {
    let mut f = orchestrator_fixture(name).await;
    f.finish_turn(&f.row).await;
    let request: engine::TurnRequest = serde_json::from_value(json!({
        "conversation_id":f.row.id,"text":"Review my Agent's access request"
    }))
    .unwrap();
    let mut start = engine::TurnStart::from(&request);
    start.owner_instruction_source = Some(engine::OwnerInstructionSource::FirstPartyOwner);
    f.row = engine::begin_turn(&f.state.db, &f.owner, start, &f.state.encryption_keys)
        .await
        .unwrap();
    f.chat = acks::for_key(&f.state.db, &f.owner, Some(&f.row.credential_api_key_id))
        .await
        .unwrap()
        .unwrap();
    f.auth.api_key_id = Some(f.chat.api_key_id.clone());
    f
}

#[tokio::test]
async fn exchange_spends_only_the_exact_running_owner_turn() {
    use crate::{
        models::{downstream_service, oauth_client, user},
        services::{
            consent_service,
            identity_service::{self, Principal, PrincipalClaims},
            oauth_broker_service::caller as access_grant,
            oauth_client_service, security_readiness_service,
        },
    };
    let f = owner("caller_owner_turn").await;
    let db = &f.state.db;
    security_readiness_service::ready_test_replica(db).await;
    let mut catalog = crate::test_utils::test_auto_connected_catalog_service();
    catalog.slug = "cma".into();
    catalog.identity_propagation_mode = "jwt".into();
    catalog.identity_include_principal = true;
    db.collection::<downstream_service::DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_one(&catalog)
        .await
        .unwrap();
    let (mut app, _) = oauth_client_service::create_client(
        db,
        "App",
        &[],
        "confidential",
        &f.owner,
        "",
        access_grant::SCOPE,
        oauth_client::ScopeProvenance::Explicit,
        false,
        None,
        None,
        &[],
    )
    .await
    .unwrap();
    app.client_key_renewal_enabled = true;
    app.caller_service_id = Some(catalog.id.clone());
    db.collection::<oauth_client::OauthClient>(oauth_client::COLLECTION_NAME)
        .replace_one(doc! {"_id":&app.id}, &app)
        .await
        .unwrap();
    consent_service::grant_consent_with_services(
        db,
        &f.owner,
        &app.id,
        access_grant::SCOPE,
        Some(vec![]),
    )
    .await
    .unwrap();
    let principal = Principal::from(&crate::test_utils::test_user(
        &f.owner,
        user::UserType::Person,
    ));
    let caller = PrincipalClaims::authenticated(
        &crate::mw::auth::AuthMethod::ApiKey,
        &f.owner,
        Some(&f.chat.api_key_id),
        Some(&f.chat),
        None,
    );
    let prepare = async || {
        let token = identity_service::generate_identity_assertion(
            &f.state.jwt_keys,
            &f.state.config,
            &principal,
            &caller,
            &catalog,
            db,
        )
        .await
        .unwrap();
        let subject = Box::pin(access_grant::Subject::read(
            &f.state,
            &app,
            "urn:nyxid:params:oauth:token-type:identity-assertion",
            &token,
        ))
        .await
        .unwrap();
        access_grant::Request::new(&f.state, &app, "test-proof".into(), subject)
    };
    let req = prepare().await;
    assert!(Box::pin(req.issue()).await.is_ok());
    let rows =
        db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME);
    for (field, blocked, restored) in [
        ("guest_turn", true, false),
        ("shared_agent_thread", true, false),
        ("automation_thread", true, false),
        ("active_turn.first_party_owner", false, true),
    ] {
        let req = prepare().await;
        rows.update_one(doc! {"_id":&f.row.id}, doc! {"$set":{(field):blocked}})
            .await
            .unwrap();
        assert!(matches!(
            Box::pin(req.issue()).await,
            Err(access_grant::Refusal::Person)
        ));
        rows.update_one(doc! {"_id":&f.row.id}, doc! {"$set":{(field):restored}})
            .await
            .unwrap();
    }
    let req = prepare().await;
    rows.update_one(
        doc! {"_id":&f.row.id},
        doc! {"$set":{"active_turn.trigger_run_id":"webhook"}},
    )
    .await
    .unwrap();
    assert!(matches!(
        Box::pin(req.issue()).await,
        Err(access_grant::Refusal::Person)
    ));
    f.finish_turn(&f.row).await;
    assert!(matches!(
        Box::pin(req.issue()).await,
        Err(access_grant::Refusal::Person)
    ));
    db.drop().await.unwrap();
}

#[tokio::test]
async fn full_access_still_requires_a_live_personal_owner_turn_for_both_decisions() {
    use crate::models::assistant_agent::AgentKind;
    let f = owner("cma_personal_turn").await;
    let db = &f.state.db;
    set_mode(&f, AccessMode::Autopilot).await;
    assert_eq!(
        acks::effective_access_mode(db, &f.chat).await.unwrap(),
        AccessMode::Autopilot
    );
    let agent = team::agent(db, &f.owner, &f.chat.agent_id).await.unwrap();
    assert!(access::owner_turn(&f.row, &agent, &f.chat));
    let cases: &[fn(&mut AssistantConversation)] = &[
        |r| r.automation_thread = true,
        |r| r.active_turn.as_mut().unwrap().origin = TurnOrigin::Trigger,
        |r| r.active_turn.as_mut().unwrap().trigger_run_id = Some("webhook".into()),
        |r| r.active_turn.as_mut().unwrap().artifact_watch_id = Some("watch".into()),
        |r| r.active_turn.as_mut().unwrap().origin = TurnOrigin::Event,
        |r| r.guest_turn = true,
        |r| r.group_id = Some("group".into()),
        |r| r.guild_run_id = Some("workspace".into()),
        |r| r.active_turn.as_mut().unwrap().first_party_owner = false,
        |r| r.active_turn.as_mut().unwrap().stop_requested = true,
        |r| r.active_turn.as_mut().unwrap().turn_id.push('x'),
    ];
    for change in cases {
        let mut row = f.row.clone();
        change(&mut row);
        assert!(!access::owner_turn(&row, &agent, &f.chat));
    }
    let mut specialist = agent.clone();
    specialist.kind = AgentKind::Specialist;
    assert!(!access::owner_turn(&f.row, &specialist, &f.chat));
    let mut chat = f.chat.clone();
    chat.guest = true;
    assert!(!access::owner_turn(&f.row, &agent, &chat));
    let mut workspace = f.chat.clone();
    workspace.execution_group_id = Some("workspace".into());
    assert!(!access::owner_turn(&f.row, &agent, &workspace));
    db.drop().await.unwrap();
}

#[tokio::test]
async fn decisions_bind_the_listed_rights_and_sign_only_the_final_post() {
    for mode in [
        AccessMode::AskEveryTime,
        AccessMode::Nyxmode,
        AccessMode::Autopilot,
    ] {
        for name in [APPROVE, DENY] {
            decision(mode, name).await;
        }
    }
}

async fn decision(mode: AccessMode, name: &str) {
    let f = owner("cma_access_modes").await;
    let db = &f.state.db;
    set_mode(&f, mode).await;
    let server = MockServer::start().await;
    let mut catalog = crate::test_utils::test_auto_connected_catalog_service();
    catalog.slug = "cma".into();
    catalog.base_url = server.uri();
    catalog.identity_propagation_mode = "jwt".into();
    catalog.identity_include_principal = true;
    db.collection::<crate::models::downstream_service::DownstreamService>("downstream_services")
        .insert_one(&catalog)
        .await
        .unwrap();
    db.collection::<bson::Document>("api_keys")
        .update_one(
            doc! {"_id":&f.chat.api_key_id},
            doc! {"$set":{"allow_all_services":true}},
        )
        .await
        .unwrap();
    flags::set_platform_override(
        db,
        flags::ASSISTANT_CMA_SANDBOXES_FLAG_KEY,
        &flags::FlagTarget::User(f.owner.clone()),
        true,
        &f.owner,
    )
    .await
    .unwrap();
    let agent = json!({"id":"agt_worker","title":"Worker","sandbox_id":"sbx_one",
        "owner":f.owner,"status":"ready","reach":["existing"]});
    for (url, body) in [
        (AGENT, agent),
        (
            "/api/v1/sandboxes/sbx_one",
            json!({"id":"sbx_one","owner":f.owner,"status":"active"}),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(url))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
    }
    let pending = json!({"id":"req_one","agent_id":"agt_worker","status":"pending",
        "reason":"Read my repository","services":["api-github"]});
    let listing = std::sync::Arc::new(std::sync::Mutex::new(json!({"items":[pending]})));
    let current = listing.clone();
    let next = std::sync::Arc::new(std::sync::Mutex::new(None::<Value>));
    let replacement = next.clone();
    Mock::given(method("GET"))
        .and(path(REQUESTS))
        .respond_with(move |_: &wiremock::Request| {
            let mut page = current.lock().unwrap();
            let response = ResponseTemplate::new(200).set_body_json(&*page);
            if let Some(update) = replacement.lock().unwrap().take() {
                *page = update;
            }
            response
        })
        .mount(&server)
        .await;
    let approve = name == APPROVE;
    let (action, status) = if approve {
        ("approve", "connecting")
    } else {
        ("deny", "denied")
    };
    let mut answered = pending.clone();
    answered["status"] = json!(status);
    Mock::given(method("POST"))
        .and(path(format!("{REQUESTS}/req_one/{action}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(&answered))
        .mount(&server)
        .await;

    let list = account(&f, LIST, &json!({"agent_id":"agt_worker"})).await;
    assert!(!list.is_error);
    let request = &list.value["items"][0];
    assert_eq!(request["reason"], pending["reason"]);
    assert_eq!(request["services"], pending["services"]);
    let mut args =
        json!({"agent_id":"agt_worker","request_id":"req_one","snapshot":request["snapshot"]});
    let asks = mode == AccessMode::AskEveryTime || (approve && mode == AccessMode::Nyxmode);
    if asks {
        let prompt = account(&f, name, &args).await;
        assert!(prompt.is_error);
        let rows = cards(&f).await;
        assert_eq!(rows.len(), 1);
        let card = &rows[0];
        assert_eq!(card.confirmation.as_ref().unwrap().reason, "access_mode");
        for term in [
            "Worker",
            "api-github",
            "Sandbox",
            "no fixed expiry",
            "Read my repository",
        ] {
            assert!(card.summary.contains(term), "{term}");
        }
        args["acknowledgement_id"] = json!(allow(&f, &prompt.value).await);
    }
    let mut changed = pending.clone();
    changed["services"] = json!(["other"]);
    let mut opposite = pending.clone();
    opposite["status"] = json!(if approve { "denied" } else { "applying" });
    let mut changed_answer = answered.clone();
    changed_answer["services"] = changed["services"].clone();
    let mut failed = pending.clone();
    failed["status"] = json!("failed");
    let mut replaced = pending.clone();
    replaced["id"] = json!("req_two");
    for items in [
        json!([changed]),
        json!([]),
        json!([opposite]),
        json!([failed]),
        json!([replaced]),
        json!([changed_answer]),
    ] {
        *listing.lock().unwrap() = json!({"items":items});
        let refused = account(&f, name, &args).await;
        assert!(refused.is_error);
        assert_eq!(refused.value["error"], "cma_access_request_changed");
    }
    if mode == AccessMode::Autopilot {
        // Change the proposal only after the initial review, before signing.
        *listing.lock().unwrap() = json!({"items":[pending]});
        *next.lock().unwrap() = Some(json!({"items":[changed]}));
        let refused = account(&f, name, &args).await;
        assert_eq!(refused.value["error"], "cma_access_request_changed");
    }
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.method.as_str() == "GET")
    );
    *listing.lock().unwrap() = json!({"items":[pending]});
    let result = account(&f, name, &args).await;
    assert!(!result.is_error);
    assert_eq!(result.value["status"], status);
    if asks {
        // A stale read must not let a spent card send another POST.
        assert!(account(&f, name, &args).await.is_error);
    }
    *listing.lock().unwrap() = json!({"items":[answered]});
    let again = account(&f, name, &args).await;
    assert!(!again.is_error);
    assert_eq!(again.value, result.value);
    // A different native POST through the same gateway must still use the chat key.
    use crate::services::assistant_cma_gateway::{CatalogCmaGateway, CmaGateway};
    use sha2::{Digest, Sha256};
    Mock::given(method("POST"))
        .and(path(format!("{AGENT}/files")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "path":"note.txt","size_bytes":1,"sha256":hex::encode(Sha256::digest(b"x"))
        })))
        .mount(&server)
        .await;
    CatalogCmaGateway::from_parts(db, &f.state.jwt_keys, &f.state.config, &catalog.id)
        .with_native_authority(&f.chat, mode)
        .write_agent_file(&f.owner, "agt_worker", "note.txt", b"x")
        .await
        .unwrap();
    let sent = server.received_requests().await.unwrap();
    assert_eq!(
        sent.iter()
            .filter(|r| r.method.as_str() == "POST" && r.url.path().starts_with(REQUESTS))
            .count(),
        1
    );
    for req in sent {
        let claims = crate::services::identity_service::verified_assertion(
            &f.state,
            &req.headers,
            catalog.identity_jwt_audience.as_deref().unwrap(),
        );
        assert_eq!(claims["sub"], f.owner);
        assert_eq!(claims["nyx_service_id"], catalog.id);
        assert!(!req.headers.contains_key("authorization"));
        if req.method.as_str() == "POST" && req.url.path().starts_with(REQUESTS) {
            assert_eq!(req.url.path(), format!("{REQUESTS}/req_one/{action}"));
            assert_eq!(claims["principal_kind"], "person");
            for field in ["owner_sub", "agent_id", "api_key_id", "org_id"] {
                assert!(claims.get(field).is_none());
            }
            assert!(req.headers.contains_key("idempotency-key"));
            assert_eq!(
                req.body_json::<Value>().unwrap(),
                if approve {
                    json!({"services":["api-github","existing"]})
                } else {
                    json!({})
                }
            );
        } else {
            assert_eq!(claims["principal_kind"], "agent");
            assert_eq!(claims["owner_sub"], f.owner);
            assert_eq!(claims["agent_id"], f.chat.agent_id);
            assert_eq!(claims["api_key_id"], f.chat.api_key_id);
        }
    }
    let history = cards(&f).await;
    if mode == AccessMode::Autopilot && approve {
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].decided_by.as_deref(), Some("access_mode"));
    } else if asks {
        assert_eq!(history[0].status, "used");
    } else {
        assert!(history.is_empty());
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn creating_from_chat_requires_the_live_first_party_turn_not_just_chat_fields() {
    use crate::services::oauth_app_consent::card;
    let f = owner("creation_origin").await;
    let db = &f.state.db;
    assert!(card::origin(db, &f.chat).await.is_ok());
    let mut guest = f.chat.clone();
    guest.guest = true;
    assert!(card::origin(db, &guest).await.is_err());
    let rows =
        db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME);
    for update in [
        doc! {"active_turn.first_party_owner":false},
        doc! {"active_turn.first_party_owner":true,"active_turn.trigger_run_id":"timer"},
        doc! {"active_turn.trigger_run_id":null,"active_turn.origin":"event"},
    ] {
        rows.update_one(doc! {"_id":&f.row.id}, doc! {"$set":update})
            .await
            .unwrap();
        assert!(card::origin(db, &f.chat).await.is_err());
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn creation_card_sends_access_only_on_browser_approval_of_the_current_services() {
    use crate::{
        models::{
            assistant_acknowledgement::MandatoryConfirmation, consent, oauth_client, user_service,
        },
        services::{
            assistant_service_execution as execution,
            audit_service::AuditActor,
            oauth_app_consent::{Browser, card},
            oauth_client_service,
            proxy_service::ProxyTarget,
            token_service,
        },
        test_utils::post_cma_consent,
    };
    use axum::http::StatusCode;
    crate::test_utils::init_test_audit_chain_hmac_key();
    let f = owner("creation_card").await;
    set_mode(&f, AccessMode::Autopilot).await;
    let db = &f.state.db;
    let server = MockServer::start().await;
    let mut catalog = crate::test_utils::test_auto_connected_catalog_service();
    catalog.slug = "cma".into();
    catalog.base_url = server.uri();
    catalog.identity_propagation_mode = "jwt".into();
    catalog.identity_include_principal = true;
    db.collection::<crate::models::downstream_service::DownstreamService>("downstream_services")
        .insert_one(&catalog)
        .await
        .unwrap();
    let connection = connected(db, &f.owner, "cma", &server.uri()).await;
    db.collection::<bson::Document>(user_service::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&connection},
            doc! {"$set":{"catalog_service_id":&catalog.id}},
        )
        .await
        .unwrap();
    let catalogs = db
        .collection::<crate::models::downstream_service::DownstreamService>("downstream_services");
    let platform = |slug: &str| {
        let mut service = crate::test_utils::test_auto_connected_catalog_service();
        service.slug = slug.into();
        service
    };
    catalogs
        .insert_many([platform("chrono-llm-public"), platform("ornn-api")])
        .await
        .unwrap();
    db.collection::<bson::Document>("api_keys")
        .update_one(
            doc! {"_id":&f.chat.api_key_id},
            doc! {"$set":{"allow_all_services":true}},
        )
        .await
        .unwrap();
    let target = ProxyTarget {
        platform_binding: false,
        apex_binding: None,
        catalog_is_public: true,
        catalog_slug: Some("cma".into()),
        execution_request: None,
        execution_permission: None,
        credential_deferred: false,
        workspace_destinations_pending: false,
        target_id: None,
        base_url: server.uri(),
        auth_method: "none".into(),
        auth_key_name: String::new(),
        credential: Default::default(),
        service: catalog.clone(),
        catalog_default_headers: Default::default(),
        user_service_default_headers: vec![],
        ws_frame_injections: vec![],
        connection_id: Some(connection.clone()),
    };
    let op = execution::http_operation(&target, "POST", "/api/v1/agents", None, b"{}");
    let config = Some((&f.state.jwt_keys, &f.state.config));
    let conversations =
        db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME);
    conversations
        .update_one(
            doc! {"_id":&f.row.id},
            doc! {"$set":{"active_turn.first_party_owner":false}},
        )
        .await
        .unwrap();
    assert!(
        card::marker(
            db,
            &f.chat,
            Some(&target),
            &f.owner,
            Some(&catalog.id),
            &op,
            config,
            None
        )
        .await
        .unwrap()
        .is_none()
    );
    crate::services::security_readiness_service::ready_test_replica(db).await;
    let (client, _) = oauth_client_service::create_client(
        db,
        "CMA",
        &[],
        "confidential",
        &f.owner,
        "",
        crate::services::oauth_broker_service::caller::SCOPE,
        oauth_client::ScopeProvenance::Explicit,
        false,
        None,
        None,
        &[],
    )
    .await
    .unwrap();
    db.collection::<bson::Document>(oauth_client::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&client.id},
            doc! {"$set":{"client_key_renewal_enabled":true,"caller_service_id":&catalog.id}},
        )
        .await
        .unwrap();
    crate::services::consent_service::grant_consent_with_services(
        db,
        &f.owner,
        &client.id,
        crate::services::oauth_broker_service::caller::SCOPE,
        None,
    )
    .await
    .unwrap();
    assert!(
        card::marker(
            db,
            &f.chat,
            Some(&target),
            &f.owner,
            Some(&catalog.id),
            &op,
            config,
            None
        )
        .await
        .unwrap()
        .is_none()
    );
    crate::services::consent_service::revoke_consent(db, &f.owner, &client.id)
        .await
        .unwrap();
    use crate::services::security_readiness_service as readiness;
    let older = readiness::overlapping_test_replica(db).await;
    readiness::remove_test_replica_capability(db, &older, readiness::APP_CONSENT).await;
    assert!(
        card::marker(
            db,
            &f.chat,
            Some(&target),
            &f.owner,
            Some(&catalog.id),
            &op,
            config,
            None
        )
        .await
        .unwrap()
        .is_none()
    );
    db.collection::<bson::Document>(crate::models::security_replica::COLLECTION_NAME)
        .delete_one(doc! {"_id":older.id})
        .await
        .unwrap();
    conversations
        .update_one(
            doc! {"_id":&f.row.id},
            doc! {"$set":{"active_turn.first_party_owner":true}},
        )
        .await
        .unwrap();
    let defaults = json!(["chrono-llm-public", "cma", "ornn-api"]);
    let services = std::sync::Arc::new(std::sync::Mutex::new(defaults.clone()));
    let current = services.clone();
    Mock::given(method("GET"))
        .and(path("/api/v1/account/quota"))
        .respond_with(move |_: &wiremock::Request| {
            ResponseTemplate::new(200)
                .set_body_json(json!({"sandbox_creation_services":current.lock().unwrap().clone()}))
        })
        .mount(&server)
        .await;
    let prompt = execution::check(
        db,
        &f.state.node_ws_manager,
        &f.chat,
        &connection,
        &f.owner,
        &op,
        acks::ActionFacts::of(acks::OwnerActionClass::Change),
        None,
        "Create Agent",
        false,
        Some(&target),
        false,
        None,
    )
    .await
    .unwrap();
    let refusal = prompt.refusal.unwrap();
    let id = refusal["acknowledgement_id"].as_str().unwrap();
    let rows = cards(&f).await;
    assert_eq!(
        acks::mandatory_confirmation(&rows[0]),
        Some(MandatoryConfirmation::CmaCreation)
    );
    assert!(
        acks::decide(db, &f.owner, &f.row.id, id, true)
            .await
            .is_err()
    );
    let login = token_service::create_session(db, &f.owner, None, None)
        .await
        .unwrap();
    let browser = Browser {
        user: f.owner.parse().unwrap(),
        sid: login.session_id.parse().unwrap(),
    };
    let actor = AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&f.owner));
    let route = format!(
        "conversations/{}/acknowledgements/{id}/cma-consent",
        f.row.id
    );
    let connections = db.collection::<bson::Document>(user_service::COLLECTION_NAME);
    // The action itself needs its original CMA connection. The two other
    // services must only be connected when the owner opens the card.
    let personal = doc! {"user_id":&f.owner,"slug":{"$in":["chrono-llm-public","ornn-api"]}};
    assert_eq!(
        connections.count_documents(personal.clone()).await.unwrap(),
        0
    );
    let view = post_cma_consent(
        &f.state,
        &login.session_token,
        &route,
        json!({}),
        StatusCode::OK,
        None,
    )
    .await;
    assert_eq!(connections.count_documents(personal).await.unwrap(), 2);
    let mut ids = vec![connection.clone()];
    for slug in ["chrono-llm-public", "ornn-api"] {
        let row = connections
            .find_one(doc! {"user_id":&f.owner,"slug":slug,"is_active":true})
            .await
            .unwrap()
            .unwrap();
        ids.push(row.get_str("_id").unwrap().to_owned());
    }
    ids.sort();
    let shown: Vec<_> = view["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(shown, ids);
    let proof = view["review"].as_str().unwrap();
    *services.lock().unwrap() = json!(["cma", "storage"]);
    let Err(missing) = card::prepare_card(&f.state, browser, &f.row.id, id).await else {
        panic!("the review needs every connection");
    };
    let details = missing.response_body().details.unwrap();
    assert_eq!(details["reason"], "cma_connection_required");
    assert_eq!(details["target"], "storage");
    catalogs.insert_one(platform("storage")).await.unwrap();
    assert!(
        Box::pin(card::allow_card(
            &f.state, browser, &f.row.id, id, proof, &actor
        ))
        .await
        .is_err()
    );
    assert_eq!(cards(&f).await[0].status, "pending");
    let storage = doc! {"user_id":&f.owner,"slug":"storage"};
    assert_eq!(
        connections.count_documents(storage.clone()).await.unwrap(),
        0
    );
    connected(db, &f.owner, "tools", &server.uri()).await;
    *services.lock().unwrap() = json!(["cma", "tools"]);
    assert!(
        Box::pin(card::allow_card(
            &f.state, browser, &f.row.id, id, proof, &actor
        ))
        .await
        .is_err()
    );
    let grants = db.collection::<consent::Consent>(consent::COLLECTION_NAME);
    assert_eq!(
        grants
            .count_documents(doc! {"client_id":&client.id})
            .await
            .unwrap(),
        0
    );
    *services.lock().unwrap() = defaults;
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.method.as_str() == "GET")
    );
    Mock::given(method("POST"))
        .and(path("/api/v1/nyxid-access"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    let allowed = post_cma_consent(
        &f.state,
        &login.session_token,
        &route,
        json!({"review":proof}),
        StatusCode::OK,
        Some("ready"),
    )
    .await;
    assert_eq!(allowed["status"], "allowed");
    assert_eq!(
        grants
            .find_one(doc! {"client_id":client.id})
            .await
            .unwrap()
            .unwrap()
            .allowed_service_ids,
        Some(ids)
    );
    assert!(
        card::marker(
            db,
            &f.chat,
            Some(&target),
            &f.owner,
            Some(&catalog.id),
            &op,
            config,
            Some(id)
        )
        .await
        .unwrap()
        .is_some()
    );
    conversations
        .update_one(
            doc! {"_id":&f.row.id},
            doc! {"$set":{"active_turn.first_party_owner":false}},
        )
        .await
        .unwrap();
    assert!(
        card::marker(
            db,
            &f.chat,
            Some(&target),
            &f.owner,
            Some(&catalog.id),
            &op,
            config,
            None
        )
        .await
        .unwrap()
        .is_none()
    );
    *services.lock().unwrap() = json!(["cma", "storage"]);
    let decision = execution::check_mcp(
        db,
        &f.state.node_ws_manager,
        &f.chat,
        &connection,
        &f.owner,
        &op,
        acks::ActionFacts::of(acks::OwnerActionClass::Change),
        None,
        "Create Agent",
        &target,
        None,
        false,
        &Default::default(),
        (&f.state.jwt_keys, &f.state.config),
    )
    .await
    .unwrap();
    assert!(decision.admission.is_none());
    assert_eq!(connections.count_documents(storage).await.unwrap(), 0);
    let details = decision.refusal.unwrap();
    assert_eq!(details["reason"], "cma_connection_required");
    assert_eq!(details["target"], "storage");
    assert!(
        details["instructions"]
            .as_str()
            .unwrap()
            .contains("storage")
    );
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.method.as_str() == "POST")
            .count(),
        1
    );
    db.drop().await.unwrap();
}
