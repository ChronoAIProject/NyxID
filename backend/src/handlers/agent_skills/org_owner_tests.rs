use super::*;
use crate::{
    models::catalog_skill_revision::SkillReference,
    services::{
        assistant_nyxagent as engine, feature_flag_service as flags, org_agent_tests::Fixture,
        user_api_key_service as keys,
    },
    test_utils::*,
};
use mongodb::bson::{self, doc};
use sha2::{Digest, Sha256};
use std::{
    io::{Cursor, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
};
use uuid::Uuid;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

async fn connection(
    f: &Fixture,
    owner: &str,
    catalog: &str,
    url: &str,
    credential: &str,
) -> String {
    let endpoint = Uuid::new_v4().to_string();
    let id = Uuid::new_v4().to_string();
    let key = keys::create_api_key(
        &f.state.db,
        &f.state.encryption_keys,
        owner,
        keys::CreateApiKeyParams {
            label: "Test Ornn",
            credential_type: "bearer",
            credential,
            access_token: None,
            refresh_token: None,
            token_scopes: None,
            expires_at: None,
            provider_config_id: None,
            connection_id: None,
            oauth_client_id: None,
            oauth_client_secret: None,
            status: "active",
            source: None,
            source_id: None,
        },
    )
    .await
    .unwrap();
    f.state
        .db
        .collection(crate::models::user_endpoint::COLLECTION_NAME)
        .insert_one(test_user_endpoint(
            &endpoint,
            owner,
            "Test Ornn",
            url,
            None,
            Some(catalog),
        ))
        .await
        .unwrap();
    let mut service = test_user_service(&id, owner, "ornn-test", &endpoint, Some(catalog), None);
    service.api_key_id = Some(key.id);
    service.auth_method = "header".into();
    service.auth_key_name = "X-Ornn-Credential".into();
    service.identity_propagation_mode = "jwt".into();
    f.state
        .db
        .collection(crate::models::user_service::COLLECTION_NAME)
        .insert_one(service)
        .await
        .unwrap();
    id
}

async fn preview(f: &Fixture, agent: &str, skill: &str) -> AppResult<Json<SkillTestResponse>> {
    Box::pin(preview_attached(
        State(f.state.clone()),
        test_auth_user(&f.admin),
        Path((agent.into(), skill.into())),
    ))
    .await
    .inspect_err(|error| eprintln!("Attached preview refused: {}", json!(error.response_body())))
}

async fn inspect(
    f: &Fixture,
    agent: &str,
    skill: &str,
) -> AppResult<Json<skills::SkillInstructions>> {
    Box::pin(instructions(
        State(f.state.clone()),
        test_auth_user(&f.admin),
        Path((agent.into(), skill.into())),
    ))
    .await
}

async fn runtime(f: &Fixture, chat: &ChatAuthority, skill: &str) -> (Value, bool) {
    Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        chat,
        "nyxid__skill_read",
        &json!({"skill":skill,"path":"SKILL.md","offset":0}),
    ))
    .await
}

fn assert_reason(error: &Value, reason: &str) {
    assert_eq!(error["details"]["reason"], reason, "{error}");
    let serialized = error.to_string();
    for private in [
        "org-test-token",
        "personal-test-token",
        "private-package-content",
        "Ornn-private-error",
    ] {
        assert!(!serialized.contains(private), "refusal leaked private data");
    }
}

async fn setup_ornn(f: &Fixture, actor: &str) -> (MockServer, String, SkillReference, Vec<u8>) {
    flags::set_platform_override(
        &f.state.db,
        flags::NYXAGENT_ENGINE_FLAG_KEY,
        &flags::FlagTarget::Global,
        true,
        &f.admin,
    )
    .await
    .unwrap();
    let upstream = MockServer::start().await;
    let mut catalog = test_auto_connected_catalog_service();
    catalog.slug = "ornn-api".into();
    catalog.base_url = upstream.uri();
    catalog.identity_propagation_mode = "jwt".into();
    // This fixture uses an org-owned credential. The auto-connected helper's
    // default would classify a non-none injector as a catalog master key.
    catalog.requires_user_credential = true;
    f.state
        .db
        .collection::<crate::models::downstream_service::DownstreamService>(
            crate::models::downstream_service::COLLECTION_NAME,
        )
        .insert_one(&catalog)
        .await
        .unwrap();
    crate::services::approval_service::set_service_approval_config(
        &f.state.db,
        actor,
        &catalog.id,
        &catalog.name,
        Some(false),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    // The actor's own working connection must never shadow or rescue the org.
    connection(
        f,
        actor,
        &catalog.id,
        &upstream.uri(),
        "personal-test-token",
    )
    .await;
    let org_connection =
        connection(f, &f.org, &catalog.id, &upstream.uri(), "org-test-token").await;
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("SKILL.md", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"private-package-content").unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    let pin = SkillReference {
        source: "ornn".into(),
        skill_id: Uuid::new_v4().to_string(),
        name: "private-guide".into(),
        version: "1.0".into(),
        sha256: hex::encode(Sha256::digest(&bytes)),
        dependencies: vec![],
        disabled: false,
    };
    (upstream, org_connection, pin, bytes)
}

async fn member_turn(
    f: &Fixture,
    conversation: &str,
    acknowledgement_id: Option<&str>,
) -> crate::models::assistant_conversation::AssistantConversation {
    Box::pin(engine::begin_turn(
        &f.state.db,
        &f.member,
        &engine::TurnRequest {
            conversation_id: Some(conversation.to_owned()),
            text: "Read the guide".into(),
            agent_id: None,
            model: None,
            access_mode: None,
            acknowledgement_id: acknowledgement_id.map(str::to_owned),
            retry_of: None,
            attachment_ids: vec![],
        },
        &f.state.encryption_keys,
    ))
    .await
    .unwrap()
}

async fn member_read(f: &Fixture, conversation: &str, args: Value, is_error: bool) -> Value {
    use crate::services::billing::{BillingIngress, route_inventory::BillingRoutePolicy};
    let credential = crate::services::assistant_agent_credential_service::load_for_conversation(
        &f.state.db,
        &f.state.encryption_keys,
        &f.member,
        conversation,
    )
    .await
    .unwrap()
    .unwrap();
    let request = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("x-api-key", credential.raw_key.as_str())
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"nyx__call_tool","arguments":{
                "tool_name":"nyxid__skill_read","arguments_json":args.to_string()
            }}})
            .to_string(),
        ))
        .unwrap();
    let response = Box::pin(crate::handlers::mcp_transport::mcp_post(
        State(f.state.clone()),
        axum::Extension(BillingRoutePolicy::Metered(BillingIngress::Mcp)),
        request,
    ))
    .await;
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let envelope: Value = serde_json::from_slice(&bytes).unwrap();
    let result = &envelope["result"];
    assert_eq!(result["isError"], is_error, "{envelope}");
    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
}

async fn member_fixture(auto: bool) -> (Fixture, MockServer, String, SkillReference) {
    let f = Fixture::new("org_bound_skill_3620").await;
    let (mut agent, _) = f.create().await;
    let (upstream, connection, pin, bytes) = setup_ornn(&f, &f.member).await;
    agent.skills = vec![
        pin.clone(),
        SkillReference {
            skill_id: Uuid::new_v4().to_string(),
            name: "other-guide".into(),
            ..pin.clone()
        },
    ];
    f.state
        .db
        .collection::<bson::Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &agent.id},
            doc! {"$set":{"skills":bson::to_bson(&agent.skills).unwrap(),"skills_revision":1}},
        )
        .await
        .unwrap();
    if auto {
        f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_settings::COLLECTION_NAME)
            .update_one(
                doc! {"_id": &f.member},
                doc! {"$set":{"access_mode":"nyxmode"}},
            )
            .await
            .unwrap();
    }
    let row = team::home_thread_for(&f.state.db, &f.state.encryption_keys, &f.member, &agent)
        .await
        .unwrap();
    assert!(!f.key(&row).await.allowed_service_ids.contains(&connection));
    Mock::given(method("GET"))
        .and(wiremock::matchers::path(format!(
            "/api/v1/skills/{}/versions/1.0/download",
            pin.skill_id
        )))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
        .mount(&upstream)
        .await;
    (f, upstream, row.id, pin)
}

async fn finish_member_turn(
    f: &Fixture,
    row: &crate::models::assistant_conversation::AssistantConversation,
) {
    let result = engine::TurnResult {
        text: "Done".into(),
        session_id: None,
        response_id: None,
        error: None,
    };
    assert!(
        Box::pin(engine::finish_turn(
            &f.state.db,
            row,
            &row.credential_api_key_id,
            &Uuid::new_v4().to_string(),
            &result,
        ))
        .await
        .unwrap()
        .is_none()
    );
}

#[tokio::test]
async fn org_bound_skill_first_read_after_allow_with_card_id() {
    first_read_after_allow(true).await;
}

#[tokio::test]
async fn org_bound_skill_first_read_after_allow_without_card_id() {
    first_read_after_allow(false).await;
}

async fn first_read_after_allow(echo_id: bool) {
    let (f, upstream, conversation, pin) = member_fixture(true).await;
    let db = &f.state.db;
    db.collection::<bson::Document>(crate::models::downstream_service::COLLECTION_NAME)
        .update_one(
            doc! {"slug":"ornn-api"},
            doc! {"$set":{"identity_include_principal":true}},
        )
        .await
        .unwrap();
    let row = member_turn(&f, &conversation, None).await;
    let args = json!({"skill":pin.skill_id});
    let pending = member_read(&f, &conversation, args.clone(), true).await;
    assert_eq!(pending["code"], "acknowledgement_required");
    let id = pending["acknowledgement_id"].as_str().unwrap();
    finish_member_turn(&f, &row).await;
    let card = Box::pin(acks::decide(db, &f.member, &conversation, id, true))
        .await
        .unwrap();
    assert_eq!(card.status, "allowed");
    let resumed = member_turn(&f, &conversation, Some(id)).await;
    assert!(upstream.received_requests().await.unwrap().is_empty());

    let mut retry = args.clone();
    if echo_id {
        retry["acknowledgement_id"] = json!(id);
    }
    let page = member_read(&f, &conversation, retry.clone(), false).await;
    assert_eq!(page["content"], "private-package-content");
    let requests = upstream.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert!(
        !requests[0]
            .headers
            .contains_key(crate::services::assistant_service_execution::ACK_HEADER)
    );
    let claims = crate::services::identity_service::verified_assertion(
        &f.state,
        &requests[0].headers,
        &upstream.uri(),
    );
    assert_eq!(claims["principal_kind"], "agent");
    assert_eq!(claims["sub"], f.member);
    assert_eq!(claims["owner_sub"], f.org);
    assert_eq!(claims["org_id"], f.org);
    assert_eq!(claims["api_key_id"], resumed.credential_api_key_id);
    assert_eq!(claims["agent_id"], resumed.agent_id.as_deref().unwrap());
    crate::client_contract::assert_matches("/identity/agent", &claims);
    let replay = member_read(&f, &conversation, retry, true).await;
    assert_eq!(replay["code"], "acknowledgement_used", "{replay}");
    finish_member_turn(&f, &resumed).await;
    member_turn(&f, &conversation, None).await;
    let fresh = member_read(&f, &conversation, args, true).await;
    assert_eq!(fresh["code"], "acknowledgement_required");
    assert_ne!(fresh["acknowledgement_id"], id);
    assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn org_bound_skill_denied_card_refuses_without_dispatch() {
    let (f, upstream, conversation, pin) = member_fixture(true).await;
    let db = &f.state.db;
    let row = member_turn(&f, &conversation, None).await;
    let mut args = json!({"skill":pin.skill_id});
    let pending = member_read(&f, &conversation, args.clone(), true).await;
    let id = pending["acknowledgement_id"].as_str().unwrap();
    finish_member_turn(&f, &row).await;
    Box::pin(acks::decide(db, &f.member, &conversation, id, false))
        .await
        .unwrap();
    member_turn(&f, &conversation, None).await;
    args["acknowledgement_id"] = json!(id);
    let refusal = member_read(&f, &conversation, args, true).await;
    assert_eq!(refusal["code"], "acknowledgement_denied", "{refusal}");
    assert!(upstream.received_requests().await.unwrap().is_empty());
    db.drop().await.unwrap();
}

#[tokio::test]
async fn org_bound_skill_auto_card_resumes_only_the_approved_download_once() {
    use crate::models::assistant_acknowledgement::{AssistantAcknowledgement, COLLECTION_NAME};
    let (f, upstream, conversation, pin) = member_fixture(true).await;
    let db = &f.state.db;
    let row = member_turn(&f, &conversation, None).await;
    let args = json!({"skill":pin.skill_id, "path":"SKILL.md"});
    let pending = member_read(&f, &conversation, args.clone(), true).await;
    assert!(upstream.received_requests().await.unwrap().is_empty());
    assert_eq!(pending["error"], "acknowledgement_required", "{pending}");
    assert_eq!(pending["status"], "pending");
    let id = pending["acknowledgement_id"].as_str().unwrap();
    let cards = db.collection::<AssistantAcknowledgement>(COLLECTION_NAME);
    let card = cards.find_one(doc! {"_id":id}).await.unwrap().unwrap();
    let expected = acks::refusal_with_frontend(&card, &f.state.config.frontend_url);
    for field in [
        "code",
        "expires_at",
        "instructions",
        "review_url",
        "confirm_phrase",
    ] {
        assert!(pending[field].is_string(), "{field}");
        assert_eq!(pending[field], expected[field]);
    }
    let audit = db.collection::<crate::models::audit_log::AuditLog>(
        crate::models::audit_log::COLLECTION_NAME,
    );
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(event) = audit
                .find_one(doc! {"event_type":"assistant_skill_read_refused"})
                .await
                .unwrap()
            {
                assert_eq!(
                    event.event_data,
                    Some(json!({"reason":"acknowledgement_required"}))
                );
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    finish_member_turn(&f, &row).await;
    Box::pin(acks::decide(db, &f.member, &conversation, id, true))
        .await
        .unwrap();
    let approved = member_turn(&f, &conversation, Some(id)).await;
    let mut wrong_card = args.clone();
    wrong_card["acknowledgement_id"] = json!(Uuid::new_v4());
    let refusal = member_read(&f, &conversation, wrong_card, true).await;
    assert_eq!(refusal["code"], "acknowledgement_invalid", "{refusal}");
    let other = member_read(
        &f,
        &conversation,
        json!({"skill":"other-guide","path":"/"}),
        true,
    )
    .await;
    assert_eq!(other["error"], "acknowledgement_required");
    assert_ne!(other["acknowledgement_id"], id);
    assert!(upstream.received_requests().await.unwrap().is_empty());
    let page = member_read(&f, &conversation, args.clone(), false).await;
    assert_eq!(page["content"], "private-package-content");
    assert_eq!(
        cards
            .find_one(doc! {"_id":id})
            .await
            .unwrap()
            .unwrap()
            .status,
        "used"
    );
    finish_member_turn(&f, &approved).await;
    member_turn(&f, &conversation, Some(id)).await;
    let retry = member_read(&f, &conversation, args, true).await;
    assert_eq!(retry["error"], "acknowledgement_invalid", "{retry}");
    assert_eq!(retry["status"], "used");
    assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn org_bound_skill_full_access_bypasses_card_and_sanitizes_ornn_conflict() {
    let (f, upstream, conversation, pin) = member_fixture(false).await;
    member_turn(&f, &conversation, None).await;
    let args = json!({"skill":pin.skill_id});
    let page = member_read(&f, &conversation, args.clone(), false).await;
    assert_eq!(page["content"], "private-package-content");
    assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
    upstream.reset().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({
            "error":"acknowledgement_required","code":"acknowledgement_required","status":"pending",
            "acknowledgement_id":Uuid::new_v4().to_string(), "conversation_id":conversation,
            "review_url":"https://example.invalid/", "instructions":"Ornn-private-error",
            "expires_at":"2099-01-01T00:00:00Z", "confirm_phrase":"yes 1234"
        })))
        .mount(&upstream)
        .await;
    let error = member_read(&f, &conversation, args, true).await;
    assert_eq!(
        error,
        json!({"error":"forbidden","error_code":1002,
        "message":"Skill unavailable or not visible through your Ornn access"})
    );
    assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
    f.state.db.drop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn org_bound_skill_preview_runtime_use_owner_connection_and_refuse_revocation() {
    let f = Fixture::new("org_bound_skill_2361").await;
    let (mut agent, thread) = f.create().await;
    let (upstream, org_connection, pin, bytes) = setup_ornn(&f, &f.admin).await;
    agent.skills = vec![pin.clone()];
    f.state
        .db
        .collection::<bson::Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&agent.id},
            doc! {"$set":{"skills":bson::to_bson(&agent.skills).unwrap(),"skills_revision":1}},
        )
        .await
        .unwrap();
    let allowed = Arc::new(AtomicBool::new(true));
    let corrupt = Arc::new(AtomicBool::new(false));
    let renamed = Arc::new(AtomicBool::new(false));
    let current_name = renamed.clone();
    // Ornn authority: 0 = org-only reader, 1 = creator, 2 = direct user grantee.
    let directly_visible = Arc::new(AtomicU8::new(0));
    let direct = directly_visible.clone();
    let (grant, corrupt_archive) = (allowed.clone(), corrupt.clone());
    let actor = f.admin.clone();
    let identity_key = f.state.jwt_keys.decoding.clone();
    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::RS256);
    validation.set_audience(&[upstream.uri()]);
    validation.set_issuer(&[&f.state.config.jwt_issuer]);
    let reference = pin.clone();
    let expected_org = f.org.clone();
    let callback = axum::Router::new()
        .route("/api/v1/orgs", axum::routing::get(org_membership_lookup))
        .with_state(f.state.clone());
    let callback_runtime = tokio::runtime::Handle::current();
    Mock::given(method("GET")).respond_with(move |request: &wiremock::Request| {
        let signed_actor = request.headers.get("x-nyxid-identity-token")
            .and_then(|header| header.to_str().ok())
            .and_then(|token| jsonwebtoken::decode::<Value>(token, &identity_key, &validation).ok())
            .is_some_and(|token| token.claims["sub"].as_str() == Some(actor.as_str()));
        let org_credential = request.headers.get("x-ornn-credential")
            .is_some_and(|header| header == "org-test-token");
        // Match Ornn's real object ACL: identity alone does not establish an
        // org grant. It calls NyxID /orgs with the forwarded Authorization.
        let membership = request.headers.get("authorization").is_some_and(|bearer| {
            // Wiremock owns a single-thread runtime: run the async callback
            // on the test runtime, then wait for its result on this mock thread.
            let callback = callback.clone();
            let expected_org = expected_org.clone();
            let bearer = bearer.clone();
            futures::executor::block_on(callback_runtime.spawn(async move {
                use tower::ServiceExt;
                let response = callback.clone().oneshot(Request::builder()
                    .uri("/api/v1/orgs").header(http::header::AUTHORIZATION, bearer)
                    .body(Body::empty()).unwrap()).await.unwrap();
                let status = response.status();
                let body = to_bytes(response.into_body(), 4096).await.unwrap();
                let data: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(status, http::StatusCode::OK, "org callback refused: {data}");
                data["orgs"].as_array().is_some_and(|orgs| orgs.len() == 1
                    && orgs[0]["id"] == expected_org && orgs[0]["your_role"] == "member")
            })).unwrap()
        });
        assert!(signed_actor, "Ornn did not receive the expected signed actor");
        assert!(org_credential, "Ornn did not receive the org credential");
        assert!(membership, "Ornn did not receive the expected live org membership");
        if !(direct.load(Ordering::SeqCst) != 0 || (membership && grant.load(Ordering::SeqCst))) {
            return ResponseTemplate::new(403).set_body_json(json!({"detail":"Ornn-private-error"}));
        }
        let root = format!("/api/v1/skills/{}", reference.skill_id);
        if request.url.path() == root && request.url.query_pairs().any(|(k,v)| k == "version" && v == "1.0") {
            ResponseTemplate::new(200).set_body_json(json!({"data":{
                "guid":reference.skill_id,"name":if current_name.load(Ordering::SeqCst) { "renamed-guide" } else { &reference.name },"version":reference.version,
                "description":"Guide", "skillHash":reference.sha256, "isPrivate":true,
                "createdBy":if direct.load(Ordering::SeqCst) == 1 { actor.as_str() } else { "another-person" },
                "grants":if grant.load(Ordering::SeqCst) { json!([{"type":"org","id":expected_org,"level":"read"}]) }
                    else if direct.load(Ordering::SeqCst) == 2 { json!([{"type":"user","id":actor,"level":"read"}]) }
                    else { json!([]) },
            }}))
        } else if request.url.path() == format!("{root}/closure") {
            ResponseTemplate::new(200).set_body_json(json!({"data":{"items":[]}}))
        } else if request.url.path() == format!("{root}/versions/1.0/download") {
            ResponseTemplate::new(200).set_body_bytes(if corrupt_archive.load(Ordering::SeqCst) {
                b"wrong-pinned-version".to_vec()
            } else { bytes.clone() })
        } else {
            ResponseTemplate::new(404)
        }
    }).mount(&upstream).await;
    let thread = engine::begin_turn(
        &f.state.db,
        &f.admin,
        &engine::TurnRequest {
            conversation_id: Some(thread.id),
            text: "Read the guide".into(),
            agent_id: None,
            model: None,
            access_mode: None,
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: vec![],
        },
        &f.state.encryption_keys,
    )
    .await
    .unwrap();
    let chat = acks::for_key(&f.state.db, &f.admin, Some(&thread.credential_api_key_id))
        .await
        .unwrap()
        .unwrap();
    assert!(chat.turn_live);
    // Exercise an ordinary member, not an organization administrator. The
    // existing thread must retain access after demotion and lose it on removal.
    f.state
        .db
        .collection::<bson::Document>("org_memberships")
        .update_one(
            doc! {"org_user_id":&f.org,"member_user_id":&f.admin},
            doc! {"$set":{"role":"member"}},
        )
        .await
        .unwrap();
    assert!(
        !f.key(&thread)
            .await
            .allowed_service_ids
            .contains(&org_connection)
    );
    let Json(result) = preview(&f, &agent.id, &pin.skill_id).await.unwrap();
    assert!(result.readable);
    assert_eq!(result.excerpt, "private-package-content");
    // Inspection uses the same live org authority and never enters authoring.
    let agents = f
        .state
        .db
        .collection::<bson::Document>(crate::models::assistant_agent::COLLECTION_NAME);
    let before_agent = agents
        .find_one(doc! {"_id":&agent.id})
        .await
        .unwrap()
        .unwrap();
    let proposals = f.state.db.collection::<bson::Document>(
        crate::models::assistant_agent_learning::PROPOSALS_COLLECTION_NAME,
    );
    let cards = f
        .state
        .db
        .collection::<bson::Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME);
    let before_proposals = proposals.count_documents(doc! {}).await.unwrap();
    let before_cards = cards.count_documents(doc! {}).await.unwrap();
    let view = inspect(&f, &agent.id, &pin.skill_id).await.unwrap().0;
    assert_eq!(view.reference, pin);
    assert_eq!(view.files[0].path, "SKILL.md");
    assert_eq!(
        view.files[0].content.as_deref(),
        Some("private-package-content")
    );
    assert_eq!(
        proposals.count_documents(doc! {}).await.unwrap(),
        before_proposals
    );
    assert_eq!(cards.count_documents(doc! {}).await.unwrap(), before_cards);
    assert_eq!(
        agents
            .find_one(doc! {"_id":&agent.id})
            .await
            .unwrap()
            .unwrap(),
        before_agent
    );
    let before_refusals = upstream.received_requests().await.unwrap().len();
    let mut key_auth = test_auth_user(&f.admin);
    key_auth.api_key_id = Some(Uuid::new_v4().to_string());
    assert!(
        Box::pin(instructions(
            State(f.state.clone()),
            key_auth,
            Path((agent.id.clone(), pin.skill_id.clone()))
        ))
        .await
        .is_err()
    );
    assert!(
        Box::pin(instructions(
            State(f.state.clone()),
            test_auth_user(&Uuid::new_v4().to_string()),
            Path((agent.id.clone(), pin.skill_id.clone()))
        ))
        .await
        .is_err()
    );
    assert!(
        inspect(&f, &agent.id, &Uuid::new_v4().to_string())
            .await
            .is_err()
    );
    assert_eq!(
        upstream.received_requests().await.unwrap().len(),
        before_refusals
    );
    let before_runtime = upstream.received_requests().await.unwrap().len();
    let (page, error) = runtime(&f, &chat, &pin.skill_id).await;
    assert!(!error, "{page}");
    assert_eq!(page["content"], result.excerpt);
    // Runtime reads only the exact pin; Ornn decides visibility. No extra
    // metadata/ACL fetch is needed before checking the downloaded bytes.
    let calls = upstream.received_requests().await.unwrap();
    assert_eq!(calls.len(), before_runtime + 1);
    assert_eq!(
        calls.last().unwrap().url.path(),
        format!("/api/v1/skills/{}/versions/1.0/download", pin.skill_id)
    );
    // Every call retained the acting person as principal and the org credential.
    assert!(calls.len() >= 5);
    for call in calls {
        assert_eq!(call.headers["x-ornn-credential"], "org-test-token");
        assert!(
            call.headers["authorization"]
                .to_str()
                .unwrap()
                .starts_with("Bearer ey")
        );
        assert!(!call.url.query_pairs().any(|(name, _)| name == "_nyxid_via"));
    }
    // Ornn metadata names are current even on pinned versions. A display-name
    // change must not make preview disagree with an unchanged package read.
    renamed.store(true, Ordering::SeqCst);
    assert!(
        preview(&f, &agent.id, &pin.skill_id)
            .await
            .unwrap()
            .0
            .readable
    );
    let (page, failed) = runtime(&f, &chat, &pin.skill_id).await;
    assert!(!failed, "{page}");
    renamed.store(false, Ordering::SeqCst);
    let before = upstream.received_requests().await.unwrap().len();
    let (error, failed) = runtime(&f, &chat, &Uuid::new_v4().to_string()).await;
    assert!(failed);
    assert_reason(&error, "skill_not_bound");
    let (error, failed) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &chat,
        "nyxid__skill_read",
        &json!({"skill":pin.skill_id,"dependency":Uuid::new_v4().to_string()}),
    ))
    .await;
    assert!(failed);
    assert_reason(&error, "skill_not_bound");
    let mut guest = chat.clone();
    guest.guest = true;
    assert!(runtime(&f, &guest, &pin.skill_id).await.1);
    assert_eq!(upstream.received_requests().await.unwrap().len(), before);

    // No org connection: preview cannot certify the actor's personal fallback.
    let connections = f
        .state
        .db
        .collection::<bson::Document>(crate::models::user_service::COLLECTION_NAME);
    connections
        .update_one(
            doc! {"_id":&org_connection},
            doc! {"$set":{"is_active":false}},
        )
        .await
        .unwrap();
    let error = preview(&f, &agent.id, &pin.skill_id).await.unwrap_err();
    assert_reason(
        &json!(error.response_body()),
        "owner_connection_unavailable",
    );
    let (error, failed) = runtime(&f, &chat, &pin.skill_id).await;
    assert!(failed);
    assert_reason(&error, "owner_connection_unavailable");
    assert_eq!(upstream.received_requests().await.unwrap().len(), before);
    connections
        .update_one(
            doc! {"_id":&org_connection},
            doc! {"$set":{"is_active":true}},
        )
        .await
        .unwrap();

    // A configured Authorization credential must not overwrite the lookup
    // capability or silently substitute its principal.
    connections
        .update_one(
            doc! {"_id":&org_connection},
            doc! {"$set":{"auth_method":"bearer"}},
        )
        .await
        .unwrap();
    let error = preview(&f, &agent.id, &pin.skill_id).await.unwrap_err();
    assert_reason(
        &json!(error.response_body()),
        "owner_connection_unavailable",
    );
    let (error, failed) = runtime(&f, &chat, &pin.skill_id).await;
    assert!(failed);
    assert_reason(&error, "owner_connection_unavailable");
    assert_eq!(upstream.received_requests().await.unwrap().len(), before);
    connections
        .update_one(
            doc! {"_id":&org_connection},
            doc! {"$set":{"auth_method":"header"}},
        )
        .await
        .unwrap();

    // The narrow callback must never cause minting a general delegation token.
    connections
        .update_one(
            doc! {"_id":&org_connection},
            doc! {"$set":{"inject_delegation_token":true}},
        )
        .await
        .unwrap();
    let (error, failed) = runtime(&f, &chat, &pin.skill_id).await;
    assert!(failed);
    assert_reason(&error, "owner_connection_unavailable");
    assert_eq!(upstream.received_requests().await.unwrap().len(), before);
    connections
        .update_one(
            doc! {"_id":&org_connection},
            doc! {"$set":{"inject_delegation_token":false}},
        )
        .await
        .unwrap();

    // Ornn revokes the private object's org read grant. Never try personal auth.
    allowed.store(false, Ordering::SeqCst);
    let error = preview(&f, &agent.id, &pin.skill_id).await.unwrap_err();
    assert_reason(&json!(error.response_body()), "ornn_principal_denied");
    let error = inspect(&f, &agent.id, &pin.skill_id).await.unwrap_err();
    assert_reason(&json!(error.response_body()), "ornn_principal_denied");
    let (error, failed) = runtime(&f, &chat, &pin.skill_id).await;
    assert!(failed);
    assert_reason(&error, "ornn_principal_denied");
    assert_eq!(error["error_code"], 1002);
    assert_eq!(
        upstream.received_requests().await.unwrap().len(),
        before + 3
    );
    // Ornn remains authoritative: creator and direct-user access both keep
    // working through the same org connection without any org grant.
    for access in [1, 2] {
        directly_visible.store(access, Ordering::SeqCst);
        let result = preview(&f, &agent.id, &pin.skill_id).await.unwrap().0;
        assert!(result.readable);
        assert_eq!(result.excerpt, "private-package-content");
        let before_runtime = upstream.received_requests().await.unwrap().len();
        let (page, failed) = runtime(&f, &chat, &pin.skill_id).await;
        assert!(!failed, "access={access}: {page}");
        assert_eq!(page["content"], result.excerpt);
        assert_eq!(
            upstream.received_requests().await.unwrap().len(),
            before_runtime + 1
        );
    }
    directly_visible.store(0, Ordering::SeqCst);
    allowed.store(true, Ordering::SeqCst);

    // A successful HTTP download of changed bytes is still not this pin.
    corrupt.store(true, Ordering::SeqCst);
    let error = preview(&f, &agent.id, &pin.skill_id).await.unwrap_err();
    assert_reason(&json!(error.response_body()), "pinned_version_mismatch");
    let error = inspect(&f, &agent.id, &pin.skill_id).await.unwrap_err();
    assert_reason(&json!(error.response_body()), "pinned_version_mismatch");
    let (error, failed) = runtime(&f, &chat, &pin.skill_id).await;
    assert!(failed);
    assert_reason(&error, "pinned_version_mismatch");
    corrupt.store(false, Ordering::SeqCst);

    // Removing the enabled binding takes effect on the next read.
    f.state
        .db
        .collection::<bson::Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&agent.id},
            doc! {"$set":{"skills.0.disabled":true}},
        )
        .await
        .unwrap();
    let (error, failed) = runtime(&f, &chat, &pin.skill_id).await;
    assert!(failed);
    assert_reason(&error, "skill_not_bound");
    f.state
        .db
        .collection::<bson::Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&agent.id},
            doc! {"$set":{"skills.0.disabled":false}},
        )
        .await
        .unwrap();

    let before = upstream.received_requests().await.unwrap().len();
    f.revoke(&f.admin).await;
    assert!(preview(&f, &agent.id, &pin.skill_id).await.is_err());
    assert!(inspect(&f, &agent.id, &pin.skill_id).await.is_err());
    assert!(runtime(&f, &chat, &pin.skill_id).await.1);
    assert_eq!(upstream.received_requests().await.unwrap().len(), before);
    f.state.db.drop().await.unwrap();
}
