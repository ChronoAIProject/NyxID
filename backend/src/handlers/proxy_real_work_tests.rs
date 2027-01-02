//! Exercise the real HTTP route, credential resolver, and active-turn evidence write.
use crate::{
    services::{
        assistant_nyxagent as engine, key_service, org_agent_tests::Fixture, user_api_key_service,
    },
    test_utils,
};
use axum::{Router, http::StatusCode, routing::get};
use mongodb::{
    bson::{Document, doc},
    event::{EventHandler, command::CommandEvent},
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use uuid::Uuid;

#[tokio::test]
async fn real_work_http_chat_key_counts_once_and_ordinary_key_never_writes_signal() {
    let writes = Arc::new(AtomicUsize::new(0));
    let observed = writes.clone();
    let handler = EventHandler::callback(move |event| {
        if let CommandEvent::Started(event) = event
            && event.command.get_str("update") == Ok("assistant_conversations")
            && event.command.get_array("updates").is_ok_and(|updates| {
                updates.iter().any(|update| {
                    update
                        .as_document()
                        .and_then(|u| u.get_document("u").ok())
                        .and_then(|u| u.get_document("$set").ok())
                        .is_some_and(|set| set.contains_key("active_turn.business_system_success"))
                })
            })
        {
            observed.fetch_add(1, Ordering::SeqCst);
        }
    });
    let db = test_utils::connect_transaction_test_database_with_command_handler(
        "real_work_http",
        handler,
    )
    .await;
    let f = crate::services::org_agent_tests::Fixture::with_db(db.clone()).await;
    let upstream = Router::new().route(
        "/records",
        get(|headers: axum::http::HeaderMap| async move {
            assert_eq!(headers["authorization"], "Bearer test-business-credential");
            axum::Json(serde_json::json!({"ok":true}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let (service, connection) = business_service(&f, &f.admin, &url).await;
    let (turn_id, chat_key) = live_key(&f).await;
    let ordinary = ordinary_key(&f, &connection.id).await;
    let path = format!("/api/v1/proxy/s/{}/records", service.slug);
    // The normal key reaches the same upstream but performs zero evidence writes.
    writes.store(0, Ordering::SeqCst);
    let (status, response) = Box::pin(super::super::curation_tests::request(
        &f.state, "GET", &path, &ordinary, None,
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(writes.load(Ordering::SeqCst), 0);
    let conversations = db.collection::<Document>("assistant_conversations");
    assert_eq!(
        conversations
            .find_one(doc! {"_id":&turn_id})
            .await
            .unwrap()
            .unwrap()
            .get_document("active_turn")
            .unwrap()
            .get_bool("business_system_success"),
        Ok(false)
    );
    for _ in 0..2 {
        let (status, response) = Box::pin(super::super::curation_tests::request(
            &f.state, "GET", &path, &chat_key, None,
        ))
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
    }
    assert_eq!(
        writes.load(Ordering::SeqCst),
        1,
        "later requests reuse the recorded flag"
    );
    assert_eq!(
        conversations
            .find_one(doc! {"_id":&turn_id})
            .await
            .unwrap()
            .unwrap()
            .get_document("active_turn")
            .unwrap()
            .get_bool("business_system_success"),
        Ok(true)
    );
    server.abort();
    db.drop().await.unwrap();
}

async fn business_credential(f: &Fixture, owner: &str) -> String {
    user_api_key_service::create_api_key(
        &f.state.db,
        &f.state.encryption_keys,
        owner,
        user_api_key_service::CreateApiKeyParams {
            label: "Business",
            credential_type: "bearer",
            credential: "test-business-credential",
            access_token: None,
            refresh_token: None,
            token_scopes: None,
            expires_at: None,
            provider_config_id: None,
            connection_id: None,
            oauth_client_id: None,
            oauth_client_secret: None,
            status: "active",
            source: Some("user_created"),
            source_id: None,
        },
    )
    .await
    .unwrap()
    .id
}

async fn business_service(
    f: &Fixture,
    owner: &str,
    url: &str,
) -> (
    crate::models::downstream_service::DownstreamService,
    crate::models::user_service::UserService,
) {
    let db = &f.state.db;
    let mut service = crate::models::downstream_service::test_helpers::dummy_service();
    service.id = Uuid::new_v4().to_string();
    service.slug = "business-test".into();
    service.base_url = url.into();
    service.service_category = "connection".into();
    service.inference = None;
    service.auth_method = "bearer".into();
    service.requires_user_credential = true;
    service.visibility = "public".into();
    db.collection::<crate::models::downstream_service::DownstreamService>(
        crate::models::downstream_service::COLLECTION_NAME,
    )
    .insert_one(&service)
    .await
    .unwrap();
    let credential = business_credential(f, owner).await;
    let endpoint = Uuid::new_v4().to_string();
    db.collection::<crate::models::user_endpoint::UserEndpoint>(
        crate::models::user_endpoint::COLLECTION_NAME,
    )
    .insert_one(test_utils::test_user_endpoint(
        &endpoint,
        owner,
        &service.slug,
        url,
        None,
        Some(&service.id),
    ))
    .await
    .unwrap();
    let mut connection = test_utils::test_user_service(
        &Uuid::new_v4().to_string(),
        owner,
        &service.slug,
        &endpoint,
        Some(&service.id),
        None,
    );
    connection.api_key_id = Some(credential);
    connection.auth_method = "bearer".into();
    db.collection::<crate::models::user_service::UserService>(
        crate::models::user_service::COLLECTION_NAME,
    )
    .insert_one(&connection)
    .await
    .unwrap();
    (service, connection)
}

async fn live_key(f: &Fixture) -> (String, zeroize::Zeroizing<String>) {
    let db = &f.state.db;
    let input = serde_json::from_value::<engine::TurnRequest>(
        serde_json::json!({"text":"Check my records"}),
    )
    .unwrap();
    let turn = Box::pin(engine::begin_turn(
        db,
        &f.admin,
        &input,
        &f.state.encryption_keys,
    ))
    .await
    .unwrap();
    let chat_key = crate::services::assistant_agent_credential_service::load_for_conversation(
        db,
        &f.state.encryption_keys,
        &f.admin,
        &turn.id,
    )
    .await
    .unwrap()
    .unwrap();
    (turn.id, chat_key.raw_key)
}

async fn ordinary_key(f: &Fixture, connection_id: &str) -> String {
    let ordinary = key_service::create_api_key_with_scope_authorization(
        &f.state.db,
        &f.admin,
        Some(&f.admin),
        "ordinary",
        "proxy",
        None,
        None,
        Some(std::slice::from_ref(&connection_id.to_owned())),
        None,
        Some(false),
        Some(false),
        Some(false),
        None,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    ordinary.full_key
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn large_responses_request_yields_during_execution_admission() {
    use axum::{body::Body, http::Request, routing::post};
    use std::time::{Duration, Instant};
    use tower::ServiceExt;

    let f = Fixture::new("large_responses").await;
    let db = &f.state.db;
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let upstream = Router::new().route(
        "/responses",
        post(move |req: Request<Body>| async move {
            tx.send(
                axum::body::to_bytes(req.into_body(), 24 * 1024 * 1024)
                    .await
                    .unwrap(),
            )
            .await
            .unwrap();
            ([("content-type", "text/event-stream")], "data: [DONE]\n\n")
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let (mut service, mut connection) = business_service(&f, &f.admin, &url).await;
    service.slug = "chrono-llm-public".into();
    connection.slug.clone_from(&service.slug);
    service.inference = Some(
        serde_json::from_value(serde_json::json!({
            "wire_protocol": "openai_responses", "model_list": true
        }))
        .unwrap(),
    );
    db.collection::<crate::models::downstream_service::DownstreamService>("downstream_services")
        .replace_one(doc! {"_id": &service.id}, &service)
        .await
        .unwrap();
    db.collection::<crate::models::user_service::UserService>("user_services")
        .replace_one(doc! {"_id": &connection.id}, &connection)
        .await
        .unwrap();
    let key = ordinary_key(&f, &connection.id).await;
    crate::services::feature_flag_admin_service::mutate(
        db,
        crate::services::feature_flag_service::EXECUTION_PERMISSIONS_FLAG_KEY,
        crate::services::feature_flag_admin_service::Mutation::Override {
            kind: crate::models::feature_flag_override::FlagTargetKind::User,
            target_id: Some(f.admin.clone()),
            enabled: Some(true),
        },
        &crate::services::audit_service::AuditActor {
            user_id: f.admin.clone(),
            api_key_id: None,
            api_key_name: None,
            ip_address: None,
            user_agent: None,
        },
    )
    .await
    .unwrap();

    let images: Vec<_> = (0..4).map(|_| serde_json::json!({
        "type":"input_image", "image_url":format!("data:image/png;base64,{}", "A".repeat(5 * 1024 * 1024))
    })).collect();
    let mut input = vec![serde_json::json!({"type":"message","role":"user","content":images})];
    for i in 0..256 {
        input.extend([
            serde_json::json!({"type":"reasoning","summary":[],"encrypted_content":"YWJj"}),
            serde_json::json!({"type":"function_call","name":"lookup","call_id":format!("call_{i}"),"arguments":"{}"}),
            serde_json::json!({"type":"function_call_output","call_id":format!("call_{i}"),"output":"{}"}),
        ]);
    }
    let body = bytes::Bytes::from(
        serde_json::to_vec(&serde_json::json!({
            "model":"gpt-5.4", "stream":true, "store":false, "input":input
        }))
        .unwrap(),
    );
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/proxy/s/chrono-llm-public/responses")
        .header("x-api-key", key)
        .header("content-type", "application/json")
        .header("content-length", body.len())
        .body(Body::from(body.clone()))
        .unwrap();
    let router = super::super::curation_tests::router(&f.state);
    // Time only synchronous work in each poll, excluding waits for MongoDB and the upstream.
    let (response, longest) = tokio::spawn(async move {
        let mut pending = Box::pin(router.oneshot(request));
        let mut longest = Duration::ZERO;
        let response = std::future::poll_fn(|cx| {
            let started = Instant::now();
            let result = pending.as_mut().poll(cx);
            longest = longest.max(started.elapsed());
            result
        })
        .await
        .unwrap();
        (response, longest)
    })
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert!(rx.recv().await.unwrap() == body);
    server.abort();
    db.drop().await.unwrap();
    assert!(
        longest < Duration::from_millis(750),
        "longest poll {longest:?}"
    );
}

// Exclude fixture heartbeats and detached work on the same MongoDB client.
// Stop at the loopback handler, before the proxy can process its response.
tokio::task_local! { static ADMISSION: (); }

#[derive(Default, Debug)]
struct Commands {
    started: Vec<(usize, String)>,
    finished_depth: usize,
    pending: std::collections::HashMap<i32, usize>,
    sent: bool,
}

impl Commands {
    fn read_count(&self) -> usize {
        self.started
            .iter()
            .filter(|(_, cmd)| {
                matches!(
                    cmd.split_once(' ').map(|(name, _)| name),
                    Some("find" | "aggregate" | "getMore" | "count" | "distinct")
                )
            })
            .count()
    }

    fn observe(&mut self, event: CommandEvent) {
        if self.sent {
            return;
        }
        match event {
            CommandEvent::Started(e) => {
                // A command overlapping an outstanding read may share its
                // round trip. Only completions advance the observed depth.
                let depth = self.finished_depth + 1;
                let collection = e.command.get_str(&e.command_name).unwrap_or("-");
                self.started
                    .push((depth, format!("{} {collection}", e.command_name)));
                self.pending.insert(e.request_id, depth);
            }
            CommandEvent::Succeeded(e) => {
                if let Some(depth) = self.pending.remove(&e.request_id) {
                    self.finished_depth = self.finished_depth.max(depth);
                }
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Route {
    Personal,
    LinkedProvider,
    Org,
    SeveralOrgs,
    Chat,
    Mcp,
}

async fn admission_case(case: Route, expected: usize) {
    let commands = Arc::new(std::sync::Mutex::new(Commands::default()));
    let observed = commands.clone();
    let handler = EventHandler::callback(move |event| {
        if ADMISSION.try_with(|_| ()).is_ok() {
            observed.lock().unwrap().observe(event);
        }
    });
    let db =
        test_utils::connect_transaction_test_database_with_command_handler("admission", handler)
            .await;
    let f = Fixture::with_db(db.clone()).await;
    let sent = commands.clone();
    let upstream = Router::new().route(
        "/records",
        get(move |headers: axum::http::HeaderMap| async move {
            assert_eq!(headers["authorization"], "Bearer test-business-credential");
            sent.lock().unwrap().sent = true;
            axum::Json(serde_json::json!({"ok":true}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let owner = if matches!(case, Route::Org | Route::SeveralOrgs) {
        &f.org
    } else {
        &f.admin
    };
    let (service, connection) = business_service(&f, owner, &url).await;
    let provider_id = Uuid::new_v4().to_string();
    if case == Route::LinkedProvider {
        let now = mongodb::bson::DateTime::now();
        db.collection::<mongodb::bson::Document>("provider_configs")
            .insert_one(doc! {
                "_id": &provider_id, "slug":"linked", "name":"Linked", "provider_type":"api_key",
                "is_active":true, "created_by":"test", "created_at":now, "updated_at":now,
            })
            .await
            .unwrap();
        for (collection, id) in [
            ("downstream_services", &service.id),
            ("user_api_keys", connection.api_key_id.as_ref().unwrap()),
        ] {
            db.collection::<mongodb::bson::Document>(collection)
                .update_one(
                    doc! {"_id":id},
                    doc! {"$set":{"provider_config_id":&provider_id}},
                )
                .await
                .unwrap();
        }
    }
    if case == Route::SeveralOrgs {
        use crate::models::{org_membership, user, user_service};
        for i in 0..4 {
            let org = Uuid::new_v4().to_string();
            db.collection(user::COLLECTION_NAME)
                .insert_one(test_utils::test_user(&org, user::UserType::Org))
                .await
                .unwrap();
            db.collection(org_membership::COLLECTION_NAME)
                .insert_one(test_utils::test_membership(
                    &org,
                    &f.admin,
                    org_membership::OrgRole::Viewer,
                    None,
                ))
                .await
                .unwrap();
            if i == 0 {
                // The primary org has this slug but the viewer cannot proxy it.
                db.collection::<Document>(user::COLLECTION_NAME)
                    .update_one(
                        doc! {"_id": &f.admin},
                        doc! {"$set": {"primary_org_id": &org}},
                    )
                    .await
                    .unwrap();
                let mut shadow = connection.clone();
                shadow.id = Uuid::new_v4().to_string();
                shadow.user_id = org;
                db.collection(user_service::COLLECTION_NAME)
                    .insert_one(shadow)
                    .await
                    .unwrap();
            }
        }
    }
    db.collection(crate::models::service_endpoint::COLLECTION_NAME)
        .insert_one(test_utils::test_service_endpoint(
            &service.id,
            "records",
            "GET",
            "/records",
        ))
        .await
        .unwrap();
    let key = if case == Route::Chat {
        Box::pin(live_key(&f)).await.1
    } else {
        zeroize::Zeroizing::new(ordinary_key(&f, &connection.id).await)
    };
    let path = format!("/api/v1/proxy/s/{}/records", service.slug);
    let (method, path, body) = if case == Route::Mcp {
        (
            "POST",
            "/mcp",
            Some(serde_json::json!({
                "jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":"business-test__records","arguments":{}}
            })),
        )
    } else {
        ("GET", path.as_str(), None)
    };
    use tower::ServiceExt;
    let request = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header("x-api-key", key.as_str())
        .header("content-type", "application/json")
        .body(body.map_or_else(axum::body::Body::empty, |body| {
            axum::body::Body::from(body.to_string())
        }))
        .unwrap();
    let router = super::super::curation_tests::router(&f.state);
    let result = ADMISSION
        .scope((), router.clone().oneshot(request))
        .await
        .unwrap();
    let status = result.status();
    let response = axum::body::to_bytes(result.into_body(), 1_000_000)
        .await
        .unwrap();
    let response = String::from_utf8_lossy(&response);
    let observed = std::mem::take(&mut *commands.lock().unwrap());
    if case == Route::LinkedProvider {
        assert!(observed.sent);
        assert_eq!(
            observed
                .started
                .iter()
                .filter(|(_, command)| command.ends_with(" provider_configs"))
                .count(),
            1
        );
        db.collection::<mongodb::bson::Document>("provider_configs")
            .update_one(
                doc! {"_id":&provider_id},
                doc! {"$set":{"slug":crate::services::ifttt_oauth_service::PROVIDER_SLUG}},
            )
            .await
            .unwrap();
        let request = axum::http::Request::builder()
            .uri(path)
            .header("x-api-key", key.as_str())
            .body(axum::body::Body::empty())
            .unwrap();
        let rejected = router.oneshot(request).await.unwrap();
        assert!(rejected.status().is_client_error());
        assert!(!commands.lock().unwrap().sent);
    }
    server.abort();
    db.drop().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{response}");
    assert!(observed.sent, "{response}");
    if case == Route::Mcp {
        let envelope: serde_json::Value = serde_json::from_str(&response).unwrap();
        assert_eq!(envelope["result"]["isError"], false);
    }
    assert!(observed.pending.is_empty());
    // Assert the command count even when a cold pool serializes joined reads.
    assert_eq!(observed.started.len(), expected, "{case:?} {observed:?}");
    eprintln!("{case:?} {observed:?}");
}

#[tokio::test]
async fn admission_commands_reuse_linked_provider_and_recheck_destination() {
    Box::pin(admission_case(Route::LinkedProvider, 18)).await;
}

#[tokio::test]
async fn admission_commands_personal() {
    Box::pin(admission_case(Route::Personal, 17)).await;
}
#[tokio::test]
async fn admission_commands_org() {
    Box::pin(admission_case(Route::Org, 31)).await;
}
#[tokio::test]
async fn admission_commands_batch_org_slug_candidates() {
    Box::pin(admission_case(Route::SeveralOrgs, 32)).await;
}
#[tokio::test]
async fn admission_commands_chat() {
    // Each direct tool check authenticates the live thread once, uses the active
    // connection for binding and route ownership, and loads its catalog inputs together.
    // A single eligible personal target needs neither organization discovery nor ranking.
    Box::pin(admission_case(Route::Chat, 107)).await;
}
#[tokio::test]
async fn admission_commands_mcp() {
    Box::pin(admission_case(Route::Mcp, 28)).await;
}

fn verify_permission_reads(observed: &Commands, first: bool) {
    assert!(observed.sent && observed.pending.is_empty());
    // This single-price fixture starts at 167 reads, then 155 per repeat.
    assert!(
        observed.read_count() <= if first { 159 } else { 147 },
        "{observed:?}"
    );
    let ops = &observed.started;
    let at = |name: &str| {
        ops.iter()
            .position(|(_, cmd)| cmd == name)
            .unwrap_or_else(|| panic!("missing {name}: {observed:?}"))
    };
    let start = at("find service_endpoints") + 1;
    let end = at("find approval_grants") + 1;
    let end = end
        + ops[end..]
            .iter()
            .position(|(_, cmd)| cmd == "find assistant_conversations")
            .unwrap();
    assert!(end + 1 - start <= 16, "permission admission: {observed:?}");
    let drain = ops
        .iter()
        .rposition(|(_, cmd)| cmd == "aggregate users")
        .unwrap();
    assert!(
        drain > at("update usage_meter") && ops.len() - drain <= 7,
        "permission drain: {observed:?}"
    );
    for block in [&ops[start..end], &ops[drain..]] {
        for expected in [
            "find security_replicas",
            "find security_rollouts",
            "find feature_flag_overrides",
        ] {
            assert!(block.iter().any(|(_, cmd)| cmd == expected), "{observed:?}");
        }
    }
}

#[tokio::test]
async fn admission_commands_live_platform_model() {
    Box::pin(platform_model_case(None)).await;
}

#[derive(Clone, Copy, Debug)]
enum ModelChange {
    RevokeKey,
    DisableConnection,
    AttachNode,
    AddOverride,
    EditCatalog,
    WithdrawPlatformKey,
    AddRequirement,
}

#[tokio::test]
async fn platform_model_refuses_key_revocation_after_forwarded() {
    Box::pin(platform_model_case(Some(ModelChange::RevokeKey))).await;
}

#[tokio::test]
async fn platform_model_refuses_disabled_connection_after_forwarded() {
    Box::pin(platform_model_case(Some(ModelChange::DisableConnection))).await;
}

#[tokio::test]
async fn platform_model_refuses_node_attachment_after_forwarded() {
    Box::pin(platform_model_case(Some(ModelChange::AttachNode))).await;
}

#[tokio::test]
async fn platform_model_refuses_new_override_after_forwarded() {
    Box::pin(platform_model_case(Some(ModelChange::AddOverride))).await;
}

#[tokio::test]
async fn platform_model_refuses_catalog_destination_change_after_forwarded() {
    Box::pin(platform_model_case(Some(ModelChange::EditCatalog))).await;
}

#[tokio::test]
async fn platform_model_refuses_platform_key_withdrawal_after_forwarded() {
    Box::pin(platform_model_case(Some(ModelChange::WithdrawPlatformKey))).await;
}

#[tokio::test]
async fn platform_model_refuses_new_provider_requirement_after_forwarded() {
    Box::pin(platform_model_case(Some(ModelChange::AddRequirement))).await;
}

async fn platform_model_case(change: Option<ModelChange>) {
    use crate::billing_integration_tests::{FakeLago, billing_service, create_usage_index, rate};
    use crate::models::{billing_wallet::BillingWallet, credits::Credits};
    use crate::services::billing::SettlementGate;
    use crate::services::{audit_service, feature_flag_admin_service as flags};
    use serde_json::json;
    use tower::ServiceExt;

    let commands = Arc::new(std::sync::Mutex::new(Commands::default()));
    let observed = commands.clone();
    let handler = EventHandler::callback(move |event| {
        if ADMISSION.try_with(|_| ()).is_ok() {
            observed.lock().unwrap().observe(event);
        }
    });
    let db = test_utils::connect_transaction_test_database_with_command_handler(
        "model_admission",
        handler,
    )
    .await;
    let mut f = Fixture::with_db(db.clone()).await;
    flags::mutate(
        &db,
        crate::services::feature_flag_service::EXECUTION_PERMISSIONS_FLAG_KEY,
        flags::Mutation::Override {
            kind: crate::models::feature_flag_override::FlagTargetKind::User,
            target_id: Some(f.admin.clone()),
            enabled: Some(true),
        },
        &audit_service::AuditActor::from_auth_user(&test_utils::test_auth_user(&f.admin)),
    )
    .await
    .unwrap();

    let lago = Arc::new(FakeLago::default());
    let gate = Arc::new(SettlementGate {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Semaphore::new(0),
        fail: false,
        used: std::sync::atomic::AtomicBool::new(false),
    });
    let mut billing = billing_service(&db, lago.clone(), 1000);
    if change.is_some() {
        billing.before_send_gate = Some(gate.clone());
    }
    f.state.billing = Arc::new(billing);
    create_usage_index(&db).await;
    db.collection("billing_rate_cache")
        .insert_one(rate("platform_tokens", chrono::Utc::now()))
        .await
        .unwrap();
    let wallet = f
        .state
        .billing
        .ensure_wallet(&f.admin)
        .await
        .unwrap()
        .wallet;
    crate::services::billing::taxes::ensure_fresh(&db, lago.as_ref(), &wallet, 900)
        .await
        .unwrap();

    let sent = commands.clone();
    let upstream = Router::new().route(
        "/responses",
        axum::routing::post(move |headers: axum::http::HeaderMap| async move {
            sent.lock().unwrap().sent = true;
            assert!(headers["authorization"] == "Bearer test-platform");
            axum::Json(
                json!({"output":[],"usage":{"input_tokens":7,"output_tokens":3,"total_tokens":10}}),
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut model = crate::models::downstream_service::test_helpers::dummy_service();
    model.id = Uuid::new_v4().to_string();
    model.slug = "chrono-llm-public".into();
    model.base_url = format!("http://{}", listener.local_addr().unwrap());
    model.service_category = "internal".into();
    model.auth_method = "bearer".into();
    // A newly linked provider can then change the effective injection header.
    model.auth_key_name.clear();
    model.platform_key =
        Some(serde_json::from_value(json!({"enabled":true,"audience":"public"})).unwrap());
    model.inference =
        Some(serde_json::from_value(json!({"wire_protocol":"openai_responses"})).unwrap());
    model.billing = Some(crate::models::service_billing::ServiceBilling {
        platform_billable: true,
        platform_metric: Some(crate::models::service_billing::BillingMetric::Tokens),
        ..Default::default()
    });
    crate::handlers::credential_record_fixtures::set_catalog_credential(
        &f.state.encryption_keys,
        &mut model,
        b"test-platform",
    )
    .await;
    db.collection::<crate::models::downstream_service::DownstreamService>("downstream_services")
        .insert_one(&model)
        .await
        .unwrap();
    Box::pin(crate::services::unified_key_service::auto_provision_personal_services(&db, &f.admin))
        .await
        .unwrap();
    let (conversation, key) = Box::pin(live_key(&f)).await;
    let row = db
        .collection("assistant_conversations")
        .find_one(doc! {"_id":conversation})
        .await
        .unwrap()
        .unwrap();
    Box::pin(crate::services::assistant_service_execution::begin_model_attempt(&db, &row))
        .await
        .unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let router = super::super::curation_tests::router(&f.state);
    let request = || {
        axum::http::Request::post(format!("/api/v1/proxy/s/{}/responses", model.slug))
            .header("authorization", format!("Bearer {}", key.as_str()))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                json!({"model":"gpt-5.6-sol","input":"hello","store":false}).to_string(),
            ))
            .unwrap()
    };
    let pending = ADMISSION.scope((), router.clone().oneshot(request()));
    tokio::pin!(pending);
    let wallets = db.collection::<BillingWallet>("billing_wallet");
    let meters = db.collection::<Document>("usage_meter");
    if let Some(change) = change {
        tokio::select! {
            response=&mut pending=>panic!("{change:?} ended before billing pause: {:?}",response.unwrap().status()),
            ()=gate.entered.notified()=>{}
        }
        assert!(!commands.lock().unwrap().sent);
        assert_eq!(
            meters
                .count_documents(doc! {"forwarded":true,"released":false})
                .await
                .unwrap(),
            1
        );
        assert!(
            wallets
                .find_one(doc! {"owner_id":&f.admin})
                .await
                .unwrap()
                .unwrap()
                .reserved_credits
                > Credits::ZERO
        );
        match change {
            ModelChange::RevokeKey => {
                let update = db
                    .collection::<Document>("api_keys")
                    .update_one(
                        doc! {"_id":&row.credential_api_key_id},
                        doc! {"$set":{"is_active":false}},
                    )
                    .await
                    .unwrap();
                assert_eq!(update.modified_count, 1);
            }
            ModelChange::DisableConnection => {
                let update = db
                    .collection::<Document>("user_services")
                    .update_one(
                        doc! {"user_id":&f.admin,"catalog_service_id":&model.id},
                        doc! {"$set":{"is_active":false}},
                    )
                    .await
                    .unwrap();
                assert_eq!(update.modified_count, 1);
            }
            ModelChange::AddOverride => {
                let connection = db
                    .collection::<crate::models::user_service::UserService>("user_services")
                    .find_one(doc! {"user_id":&f.admin,"catalog_service_id":&model.id})
                    .await
                    .unwrap()
                    .unwrap();
                let override_key = Box::pin(business_credential(&f, &f.admin)).await;
                db.collection::<Document>("agent_service_bindings").insert_one(doc! {
                    "_id":Uuid::new_v4().to_string(),"api_key_id":&row.credential_api_key_id,
                    "user_service_id":connection.id,"user_id":&f.admin,"user_api_key_id":override_key,
                    "created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()
                }).await.unwrap();
            }
            ModelChange::EditCatalog | ModelChange::WithdrawPlatformKey => {
                let fields = if matches!(change, ModelChange::EditCatalog) {
                    doc! {"base_url":format!("{}/changed",model.base_url)}
                } else {
                    doc! {"platform_key.enabled":false}
                };
                let update = db
                    .collection::<Document>("downstream_services")
                    .update_one(doc! {"_id":&model.id}, doc! {"$set":fields})
                    .await
                    .unwrap();
                assert_eq!(update.modified_count, 1);
            }
            ModelChange::AddRequirement => {
                db.collection::<Document>("service_provider_requirements")
                    .insert_one(doc! {
                        "_id":Uuid::new_v4().to_string(),"service_id":&model.id,
                        "provider_config_id":Uuid::new_v4().to_string(),"required":true,
                        "injection_method":"header","injection_key":"X-Model-Key",
                        "created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()
                    })
                    .await
                    .unwrap();
            }
            ModelChange::AttachNode => {
                db.collection::<Document>("node_service_bindings")
                    .insert_one(doc! {
                        "_id":Uuid::new_v4().to_string(),"node_id":Uuid::new_v4().to_string(),
                        "service_id":&model.id,"user_id":&f.admin,"is_active":true,"priority":1,
                        "created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()
                    })
                    .await
                    .unwrap();
            }
        }
        gate.release.add_permits(1);
    }
    let result = pending.await.unwrap();
    let status = result.status();
    axum::body::to_bytes(result.into_body(), 1_000_000)
        .await
        .unwrap();
    let observed = std::mem::take(&mut *commands.lock().unwrap());
    let mut repeats = Vec::new();
    if change.is_none() {
        for _ in 0..2 {
            let response = ADMISSION
                .scope((), router.clone().oneshot(request()))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            axum::body::to_bytes(response.into_body(), 1_000_000)
                .await
                .unwrap();
            repeats.push(std::mem::take(&mut *commands.lock().unwrap()));
        }
    }
    server.abort();
    if let Some(change) = change {
        assert!(status.is_client_error(), "{change:?}: {status}");
        assert!(!observed.sent, "{change:?} reached upstream");
        assert_eq!(
            wallets
                .find_one(doc! {"owner_id":&f.admin})
                .await
                .unwrap()
                .unwrap()
                .reserved_credits,
            Credits::ZERO
        );
        assert_eq!(
            meters
                .count_documents(doc! {"released":true,"forwarded":false,"status":"failed"})
                .await
                .unwrap(),
            1
        );
        db.drop().await.unwrap();
        return;
    }
    db.drop().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{observed:?}");
    assert!(observed.sent && observed.pending.is_empty());
    verify_route_reads(&observed, true);
    for repeat in &repeats {
        verify_route_reads(repeat, false);
    }
    for required in [
        "aggregate feature_flag_overrides",
        "find approval_grants",
        "insert assistant_service_execution",
        "update billing_wallet",
        "update usage_meter",
    ] {
        assert!(
            observed
                .started
                .iter()
                .any(|(_, command)| command == required),
            "{required}"
        );
    }
    for (index, request) in std::iter::once(&observed).chain(&repeats).enumerate() {
        verify_permission_reads(request, index == 0);
    }
    // Authentication through the final send guards, including both consent
    // and owner route persistence. Pool scheduling can vary the depth.
    // Two reads look for another connection to the same platform model.
    assert!(observed.started.len() <= 218, "{observed:?}");
    // A joined reader can replace a standalone credential read. Count both
    // forms against the same budget, including any same-turn follow-ups.
    for request in std::iter::once(&observed).chain(&repeats) {
        assert!(request.sent && request.pending.is_empty());
        assert!(
            request
                .started
                .iter()
                .filter(|(_, cmd)| cmd.ends_with(" assistant_agent_credentials"))
                .count()
                <= 14,
            "{request:?}"
        );
    }
    for (name, budget) in [
        ("find assistant_settings", 1),
        ("find api_keys", 14),
        ("find user_services", 23),
        // The initial execution binding now uses the same catalog join.
        ("aggregate downstream_services", 9),
        ("find user_endpoints", 1),
    ] {
        let reads = observed
            .started
            .iter()
            .filter(|(_, cmd)| cmd == name)
            .count();
        assert!(reads <= budget, "{name}: {reads} > {budget}");
    }
    verify_projection_reads(&observed, true);
    for repeat in &repeats {
        verify_projection_reads(repeat, false);
    }
    eprintln!("{observed:?}");
}

fn verify_projection_reads(observed: &Commands, first: bool) {
    assert!(observed.sent && observed.pending.is_empty());
    // This single-price fixture starts at 167 reads, then 155 per repeat.
    assert!(
        observed.read_count() <= if first { 146 } else { 136 },
        "{observed:?}"
    );
    let ops = &observed.started;
    let at = |cmd: &str| {
        ops.iter()
            .position(|(_, v)| v == cmd)
            .unwrap_or_else(|| panic!("missing {cmd}: {observed:?}"))
    };
    assert!(
        ops.iter()
            .filter(|(_, cmd)| cmd == "find user_services")
            .count()
            <= 15,
        "{observed:?}"
    );
    let start = at("aggregate user_services");
    let input = at("find assistant_service_execution");
    assert!(
        input - start <= 9,
        "initial target resolution: {observed:?}"
    );
    let decision_end = ops
        .iter()
        .enumerate()
        .skip(input)
        .find(|(_, (_, cmd))| cmd == "find downstream_services")
        .unwrap()
        .0;
    let before_route = ops
        .iter()
        .enumerate()
        .skip(decision_end + 1)
        .find(|(_, (_, cmd))| {
            matches!(
                cmd.as_str(),
                "find assistant_service_execution" | "aggregate assistant_service_execution"
            )
        })
        .unwrap()
        .0;
    let mut after_consent = decision_end + 1;
    if first {
        let publication = at("find personal_owner_write_fences");
        assert!(
            publication - after_consent <= 5,
            "pre-publication: {observed:?}"
        );
        after_consent = ops
            .iter()
            .enumerate()
            .skip(publication)
            .find(|(_, (_, cmd))| cmd.starts_with("commitTransaction"))
            .unwrap()
            .0
            + 1;
    }
    assert!(
        before_route - after_consent <= 5,
        "post-consent: {observed:?}"
    );
    // After reservation the only commands up to the marker are the first
    // independent guard. The second guard ends at its live comparison.
    let reserved = at("insert usage_meter");
    let commit = ops
        .iter()
        .enumerate()
        .skip(reserved)
        .find(|(_, (_, c))| c.starts_with("commitTransaction"))
        .unwrap()
        .0;
    let marker = at("update usage_meter");
    assert!(marker - commit - 1 <= 12, "pre-mark: {observed:?}");
    let last = ops
        .iter()
        .rposition(|(_, c)| c == "aggregate user_services")
        .unwrap();
    assert!(
        last > marker && last - marker <= 12,
        "pre-send: {observed:?}"
    );
    let total = ops
        .iter()
        .filter(|(_, c)| c.starts_with("aggregate user_services"))
        .count();
    assert_eq!(total, if first { 8 } else { 7 }, "{observed:?}");
    assert!(
        ops.iter()
            .filter(|(_, cmd)| cmd.ends_with(" assistant_agent_credentials"))
            .count()
            <= 6,
        "{observed:?}"
    );
    // The final guard brackets credential resolution with two live reads.
    let forwarded = observed
        .started
        .iter()
        .position(|(_, cmd)| cmd == "update usage_meter")
        .unwrap();
    assert_eq!(
        observed.started[forwarded + 1..]
            .iter()
            .filter(|(_, cmd)| cmd == "aggregate user_services")
            .count(),
        2
    );
    eprintln!("{observed:?}");
}

fn verify_route_reads(observed: &Commands, first: bool) {
    assert!(observed.sent && observed.pending.is_empty());
    // This single-price fixture starts at 167 reads, then 155 per repeat.
    assert!(
        observed.read_count() <= if first { 157 } else { 145 },
        "{observed:?}"
    );
    let ops = &observed.started;
    let index = |from: usize, name: &str| {
        from + ops[from..]
            .iter()
            .position(|(_, command)| command == name)
            .unwrap_or_else(|| panic!("missing {name}: {observed:?}"))
    };
    assert!(
        ops.iter()
            .filter(|(_, cmd)| cmd == "find assistant_agent_credentials")
            .count()
            <= 1,
        "{observed:?}"
    );
    let input = index(0, "find assistant_service_execution");
    let candidates = index(input, "find downstream_services");
    assert!(
        candidates + 1 - input <= if first { 13 } else { 12 },
        "decision: {observed:?}"
    );
    let route = index(candidates, "aggregate assistant_service_execution");
    let ready = index(route, "find security_rollouts");
    assert!(ready + 1 - route <= 6, "owner route: {observed:?}");
    let marker = index(route, "update usage_meter");
    let updates = ops[route..marker]
        .iter()
        .filter(|(_, cmd)| {
            matches!(
                cmd.as_str(),
                "update assistant_conversations" | "update assistant_agents"
            )
        })
        .count();
    assert_eq!(updates, if first { 2 } else { 0 }, "{observed:?}");
}

#[tokio::test]
async fn chat_discovery_metrics_exclude_invalid_keys_and_non_chat_requests() {
    use crate::services::job_health::{metrics, mongo};
    use tower::ServiceExt;
    let db = mongo::page_tests::database("chat_discovery").await;
    let f = Fixture::with_db(db.clone()).await;
    let (_, chat) = Box::pin(live_key(&f)).await;
    let (_, connection) = business_service(&f, &f.admin, "https://example.org").await;
    let ordinary = ordinary_key(&f, &connection.id).await;
    let router = super::super::curation_tests::router(&f.state);
    for key in ["invalid", ordinary.as_str(), chat.as_str()] {
        let init = axum::http::Request::post("/mcp")
            .header("x-api-key", key)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                r#"{"jsonrpc":"2.0","method":"initialize","id":1,"params":{"clientInfo":{"name":"nyxagent","version":"0.1.0"},"protocolVersion":"2025-11-25","capabilities":{}}}"#,
            ))
            .unwrap();
        let response = router.clone().oneshot(init).await.unwrap();
        if key == "invalid" {
            assert!(response.status().is_client_error());
        } else {
            assert_eq!(response.status(), StatusCode::OK);
        }
        let request = axum::http::Request::post("/mcp")
            .header("x-api-key", key)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                r#"{"jsonrpc":"2.0","method":"tools/list","id":1}"#,
            ))
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        if key == "invalid" {
            assert!(response.status().is_client_error());
        } else {
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
                .await
                .unwrap();
            let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert!(payload["result"]["tools"].is_array());
        }
        let scrape = metrics::render(&f.state.jobs, false);
        let count = if key == chat.as_str() { 1 } else { 0 };
        metrics::assert_phase_counts(
            &scrape,
            &[
                "mcp_initialize",
                "mcp_list",
                "mcp_auth",
                "mcp_session",
                "mcp_catalog",
                "mcp_grants",
                "mcp_filter",
                "mcp_definitions",
                "mcp_schema",
                "mcp_encode",
            ],
            count,
        );
        assert!(!scrape.contains(chat.as_str()));
        if count == 1 {
            for phase in ["mcp_initialize", "mcp_auth", "mcp_catalog", "mcp_list"] {
                assert!(metrics::phase_commands(&scrape, phase) > 0, "{phase}");
            }
        }
    }
    let call = axum::http::Request::post("/mcp")
        .header("x-api-key", chat.as_str())
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            r#"{"jsonrpc":"2.0","method":"tools/call","id":2,"params":{"name":"nyx__list_connected_services","arguments":{}}}"#,
        ))
        .unwrap();
    let response = router.oneshot(call).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(payload["result"]["isError"], false);
    let scrape = metrics::render(&f.state.jobs, false);
    metrics::assert_phase_counts(&scrape, &["mcp_auth", "mcp_session"], 2);
    metrics::assert_phase_counts(
        &scrape,
        &["mcp_call", "mcp_call_prepare", "mcp_dispatch", "mcp_result"],
        1,
    );
    let dispatch = metrics::phase_commands(&scrape, "mcp_dispatch");
    assert!(dispatch > 0 && metrics::phase_commands(&scrape, "mcp_call") > dispatch);
    db.drop().await.unwrap();
}
