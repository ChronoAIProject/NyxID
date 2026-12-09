use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use futures::{SinkExt, StreamExt};
use mongodb::bson::{Document, doc};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use crate::{
    AppState,
    models::{
        node::{COLLECTION_NAME as NODES, Node},
        user::{COLLECTION_NAME as USERS, User, UserType},
    },
    routes::build_router_with_state,
    services::{audit_chain_service, audit_service, key_service, node_service, role_service},
    test_utils::{connect_transaction_test_database, test_app_state, test_user},
};

struct CompatFixture {
    state: AppState,
    public: Router,
    private: Router,
    owner: String,
    admin: String,
    human_token: String,
    admin_token: String,
}

impl CompatFixture {
    async fn new(label: &str) -> Self {
        let db = connect_transaction_test_database(label).await;
        crate::test_utils::init_test_audit_chain_hmac_key();
        crate::db::ensure_indexes(&db).await.unwrap();
        role_service::seed_system_roles(&db).await.unwrap();
        let owner = Uuid::new_v4().to_string();
        let admin = Uuid::new_v4().to_string();
        let roles = role_service::get_platform_role_ids(&db).await.unwrap();
        let mut admin_user = test_user(&admin, UserType::Person);
        admin_user.role_ids.push(roles.admin);
        db.collection::<User>(USERS)
            .insert_many([test_user(&owner, UserType::Person), admin_user])
            .await
            .unwrap();
        let state = test_app_state(db);
        let human_token = crate::crypto::jwt::generate_access_token(
            &state.jwt_keys,
            &state.config,
            &Uuid::parse_str(&owner).unwrap(),
            "account:read",
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let admin_token = crate::crypto::jwt::generate_access_token(
            &state.jwt_keys,
            &state.config,
            &Uuid::parse_str(&admin).unwrap(),
            "account:read",
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let (public, private) = build_router_with_state(state.clone());
        let public = public.with_state(state.clone());
        let private = private.with_state(state.clone());
        Self {
            state,
            public,
            private,
            owner,
            admin,
            human_token,
            admin_token,
        }
    }

    async fn call(
        router: &Router,
        method: Method,
        path: &str,
        bearer: Option<&str>,
        api_key: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json");
        if let Some(token) = bearer {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        if let Some(key) = api_key {
            req = req.header("x-api-key", key);
        }
        let response = router
            .clone()
            .oneshot(
                req.body(body.map_or_else(Body::empty, |v| Body::from(v.to_string())))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let parsed = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&bytes)}));
        (status, parsed)
    }

    async fn seed_node(&self, name: &str, provisioning_source: Option<&str>) -> (Node, String) {
        let (_, reg_token, _) =
            node_service::create_registration_token(&self.state.db, &self.owner, name, 50, 300)
                .await
                .unwrap();
        let (mut node, raw_auth_token, _) = node_service::register_node(
            &self.state.db,
            &self.state.encryption_keys,
            &reg_token,
            None,
        )
        .await
        .unwrap();
        if let Some(source) = provisioning_source {
            self.state
                .db
                .collection::<Document>(NODES)
                .update_one(
                    doc! {"_id": &node.id},
                    doc! {"$set": {"metadata.provisioning_source": source}},
                )
                .await
                .unwrap();
            node = node_service::get_node_by_id(&self.state.db, &node.id)
                .await
                .unwrap()
                .unwrap();
        }
        (node, raw_auth_token)
    }
}

#[tokio::test]
async fn mobile_compat_list_returns_empty_and_deleted_hosted_routes_are_not_served() {
    let f = CompatFixture::new("remote_machine_compat_routes").await;
    let retained_id = Uuid::new_v4().to_string();
    f.state
        .db
        .collection::<Document>("managed_machines")
        .insert_one(doc! {
            "_id": &retained_id,
            "owner_id": &f.owner,
            "resource_state": "deleting",
            "cleanup_state": "pending",
        })
        .await
        .unwrap();

    // Unauthenticated call fails with 401.
    let (status, _) = CompatFixture::call(
        &f.private,
        Method::GET,
        "/api/v1/remote-machines?limit=100&cursor=opaque",
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Delegated API key is denied with 403 by mw/auth.rs.
    let key = key_service::create_api_key(
        &f.state.db,
        &f.owner,
        "compat-key",
        "read write",
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let (status, _) = CompatFixture::call(
        &f.private,
        Method::GET,
        "/api/v1/remote-machines",
        None,
        Some(&key.full_key),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // First-party human receives the exact mobile compatibility empty list even
    // when retained rows exist in managed_machines and query params are passed.
    let (status, body) = CompatFixture::call(
        &f.private,
        Method::GET,
        "/api/v1/remote-machines?limit=100&cursor=opaque",
        Some(&f.human_token),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"machines": [], "next_cursor": null}));

    // POST /api/v1/remote-machines is not served (405) and writes nothing.
    let (status, body) = CompatFixture::call(
        &f.private,
        Method::POST,
        "/api/v1/remote-machines",
        Some(&f.human_token),
        None,
        Some(json!({"name": "should-not-create"})),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{body}");
    assert_eq!(
        f.state
            .db
            .collection::<Document>("managed_machines")
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );

    // Every other hosted route is deleted and returns 404.
    let deleted_private = [
        (
            Method::GET,
            format!("/api/v1/remote-machines/{retained_id}"),
        ),
        (
            Method::DELETE,
            format!("/api/v1/remote-machines/{retained_id}"),
        ),
        (
            Method::POST,
            format!("/api/v1/remote-machines/{retained_id}/pause"),
        ),
        (Method::POST, "/api/v1/remote-machine-quotes".into()),
        (Method::GET, "/api/v1/remote-machine-entitlement".into()),
        (
            Method::GET,
            format!("/api/v1/remote-machine-operations/{}", Uuid::new_v4()),
        ),
        (Method::GET, "/api/v1/admin/remote-machines/platform".into()),
        (Method::GET, "/api/v1/admin/billing/runtime".into()),
        (Method::POST, "/api/v1/admin/billing/runtime/rates".into()),
    ];
    for (method, path) in deleted_private {
        let token = if path.contains("/admin/") {
            &f.admin_token
        } else {
            &f.human_token
        };
        let (status, body) = CompatFixture::call(
            &f.private,
            method.clone(),
            &path,
            Some(token),
            None,
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}: {body}");
    }
    for path in [
        "/api/v1/machines/managed/prepare",
        "/api/v1/machines/managed/bootstrap",
    ] {
        for router in [&f.public, &f.private] {
            let (status, body) =
                CompatFixture::call(router, Method::POST, path, None, None, Some(json!({}))).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "POST {path}: {body}");
        }
    }
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn local_nodes_remain_visible_while_hosted_nodes_are_filtered_and_rejected_everywhere() {
    let f = CompatFixture::new("remote_machine_local_isolation").await;
    let (local, local_token) = f.seed_node("local-workstation", Some("manual")).await;
    let (hosted_remote, hosted_token) = f.seed_node("hosted-a", Some("remote_machine")).await;
    let (hosted_managed, _) = f.seed_node("hosted-b", Some("managed_machine")).await;
    let (hosted_sandbox, _) = f.seed_node("hosted-c", Some("agent_sandbox")).await;

    // GET /api/v1/nodes excludes all three retired hosted provisioning sources.
    let (status, body) = CompatFixture::call(
        &f.private,
        Method::GET,
        "/api/v1/nodes",
        Some(&f.human_token),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let listed: Vec<&str> = body["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(listed, vec![local.id.as_str()]);

    // Admin list also excludes hosted nodes.
    let all_nodes = node_service::list_all_nodes(&f.state.db, 1, 50, None, None)
        .await
        .unwrap();
    let all_ids: Vec<&str> = all_nodes.0.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(all_ids, vec![local.id.as_str()]);

    // Legacy node mutations reject retired hosted nodes with 409 Conflict.
    for hosted_id in [&hosted_remote.id, &hosted_managed.id, &hosted_sandbox.id] {
        for (method, path, body) in [
            (Method::DELETE, format!("/api/v1/nodes/{hosted_id}"), None),
            (
                Method::POST,
                format!("/api/v1/nodes/{hosted_id}/rotate-token"),
                None,
            ),
            (
                Method::POST,
                format!("/api/v1/nodes/{hosted_id}/transfer"),
                Some(json!({"new_owner_user_id": &f.admin})),
            ),
            (
                Method::PUT,
                format!("/api/v1/nodes/{hosted_id}/machine-settings"),
                Some(json!({"machine_confirm": "none", "allow_single_user_saved_logins": false})),
            ),
        ] {
            let (status, resp) = CompatFixture::call(
                &f.private,
                method.clone(),
                &path,
                Some(&f.human_token),
                None,
                body,
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{method} {path}: {resp}");
        }
    }

    // WS /api/v1/nodes/ws rejects both a retired hosted node AND a local node sending
    // a managed_runtime binding payload, while local auth still succeeds.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ws_app = f.private.clone();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            ws_app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let ws_url = format!("ws://{addr}/api/v1/nodes/ws");

    // 1. Hosted node fails closed with auth_error.
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    ws.send(tokio_tungstenite::tungstenite::Message::Text(
        json!({"type": "auth", "node_id": hosted_remote.id, "token": hosted_token})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let reply = ws.next().await.unwrap().unwrap().into_text().unwrap();
    let parsed: Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(parsed["type"], "auth_error");
    assert_eq!(parsed["message"], "Hosted remote machines are retired");
    let _ = ws.close(None).await;

    // 2. Local node presenting managed_runtime fails closed with auth_error.
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    ws.send(tokio_tungstenite::tungstenite::Message::Text(
        json!({
            "type": "auth",
            "node_id": local.id,
            "token": local_token,
            "managed_runtime": {"node_id": local.id, "runtime_generation": 1}
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();
    let reply = ws.next().await.unwrap().unwrap().into_text().unwrap();
    let parsed: Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(parsed["type"], "auth_error");
    assert_eq!(parsed["message"], "Hosted remote machines are retired");
    let _ = ws.close(None).await;

    // 3. Ordinary local node still connects and receives auth_ok.
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    ws.send(tokio_tungstenite::tungstenite::Message::Text(
        json!({"type": "auth", "node_id": local.id, "token": local_token})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let reply = ws.next().await.unwrap().unwrap().into_text().unwrap();
    let parsed: Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(parsed["type"], "auth_ok", "{parsed}");
    let _ = ws.close(None).await;

    server.abort();
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn retained_flag_overrides_audit_chain_plan_sync_and_exports_stay_healthy() {
    let f = CompatFixture::new("remote_machine_retained_integrity").await;

    // 1. Stale experimental:remote-machines override row is ignored by /users/me.
    let now = mongodb::bson::DateTime::now();
    f.state
        .db
        .collection::<Document>("feature_flag_overrides")
        .insert_one(doc! {
            "_id": Uuid::new_v4().to_string(),
            "flag_key": "experimental:remote-machines",
            "target_kind": "global",
            "enabled": true,
            "updated_by": &f.admin,
            "created_at": now,
            "updated_at": now,
        })
        .await
        .unwrap();
    let (status, me) = CompatFixture::call(
        &f.private,
        Method::GET,
        "/api/v1/users/me",
        Some(&f.human_token),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{me}");
    let flags = me["capabilities"]["enabled_features"].as_array().unwrap();
    assert!(
        flags
            .iter()
            .all(|v| v.as_str() != Some("experimental:remote-machines")),
        "retired flag must be omitted from /users/me: {flags:?}"
    );

    // 2. Historical machine_create_accepted audit row stays verifiable in the chain.
    let key = audit_service::audit_chain_hmac_key().expect("test chain key");
    let mut session = f.state.db.client().start_session().await.unwrap();
    session.start_transaction().await.unwrap();
    audit_service::log_actor_event_in_session(
        &f.state.db,
        &mut session,
        key,
        &audit_service::AuditActor {
            user_id: f.owner.clone(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        },
        "machine_create_accepted",
        json!({"machine_id": Uuid::new_v4().to_string()}),
    )
    .await
    .unwrap();
    session.commit_transaction().await.unwrap();
    let chain = audit_chain_service::verify_chain(&f.state.db, key, None, None, None)
        .await
        .unwrap();
    assert_eq!(
        chain.status,
        audit_chain_service::AuditChainStatus::Ok,
        "audit chain broke on retained event: {chain:?}"
    );
    assert_eq!(chain.checked_count, 1);

    // 3. Retained machine_free_slots and machine_orphan_inventory rows export under machines.
    let slot_machine = Uuid::new_v4().to_string();
    let orphan_machine = Uuid::new_v4().to_string();
    f.state
        .db
        .collection::<Document>(crate::models::machine_free_slot::COLLECTION_NAME)
        .insert_one(doc! {
            "_id": &f.owner,
            "machine_id": &slot_machine,
            "state": "released",
            "created_at": now,
            "updated_at": now,
        })
        .await
        .unwrap();
    f.state
        .db
        .collection::<Document>("machine_orphan_inventory")
        .insert_one(doc! {
            "_id": Uuid::new_v4().to_string(),
            "owner_id": &f.owner,
            "machine_id": &orphan_machine,
            "state": "open",
            "reason": "retained_volume",
            "created_at": now,
            "last_seen_at": now,
        })
        .await
        .unwrap();
    let export = crate::services::account_export_service::build_admitted(
        &f.state.db,
        &f.owner,
        tokio::time::Instant::now(),
    )
    .await
    .unwrap();
    let export_json = serde_json::to_value(&export).unwrap();
    let free_slots = export_json["sections"]["machines"]["machine_free_slots"]["items"]
        .as_array()
        .expect("exported machine_free_slots");
    let orphans = export_json["sections"]["machines"]["machine_orphan_inventory"]["items"]
        .as_array()
        .expect("exported machine_orphan_inventory");
    assert_eq!(free_slots.len(), 1);
    assert_eq!(free_slots[0]["machine_id"], slot_machine);
    assert_eq!(orphans.len(), 1);
    assert_eq!(orphans[0]["machine_id"], orphan_machine);

    f.state.db.drop().await.unwrap();
}
