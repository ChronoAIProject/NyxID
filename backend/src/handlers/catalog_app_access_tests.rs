use super::*;
use crate::{
    models::{
        downstream_service::{COLLECTION_NAME as CATALOG, DownstreamService},
        user::{COLLECTION_NAME as USERS, UserType},
        user_service::{COLLECTION_NAME as CONNECTIONS, UserService},
    },
    services::{catalog_service, unified_key_service::auto_provision_no_auth_services},
    test_utils::*,
};
use mongodb::bson::{Document, doc};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

const PROBE: &str = "autoplatform__probe";

struct Fixture {
    state: AppState,
    owner: String,
    catalog: String,
    effects: Arc<AtomicUsize>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    async fn new() -> Self {
        let db = connect_transaction_test_database("catalog_app_access").await;
        let owner = uuid::Uuid::new_v4().to_string();
        db.collection(USERS)
            .insert_one(test_user(&owner, UserType::Person))
            .await
            .unwrap();
        let effects = Arc::new(AtomicUsize::new(0));
        let calls = effects.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut row = test_auto_connected_catalog_service();
        row.base_url = format!("http://{}", listener.local_addr().unwrap());
        row.service_category = "internal".into();
        row.visibility = "private".into();
        row.developer_app_ids = Some(vec!["listed".into(), "both".into()]);
        let router = axum::Router::new().route(
            "/probe",
            axum::routing::get(move || async move {
                calls.fetch_add(1, Ordering::SeqCst);
                axum::Json(json!({"received":true}))
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        db.collection::<DownstreamService>(CATALOG)
            .insert_one(&row)
            .await
            .unwrap();
        db.collection(crate::models::service_endpoint::COLLECTION_NAME)
            .insert_one(test_service_endpoint(&row.id, "probe", "GET", "/probe"))
            .await
            .unwrap();
        for (app, answer) in [
            ("listed", None),
            ("both", Some(true)),
            ("yes", Some(true)),
            ("no", Some(false)),
            ("absent", None),
            ("refused", Some(true)),
        ] {
            insert_catalog_app(
                &db,
                &owner,
                app,
                answer.map(|allowed| (row.id.as_str(), allowed)),
            )
            .await;
        }
        Self {
            state: test_app_state(db),
            owner,
            catalog: row.id,
            effects,
            server,
        }
    }

    async fn set(&self, fields: Document) {
        self.state
            .db
            .collection::<Document>(CATALOG)
            .update_one(doc! {"_id":&self.catalog}, doc! {"$set":fields})
            .await
            .unwrap();
    }

    async fn row(&self) -> DownstreamService {
        self.state
            .db
            .collection::<DownstreamService>(CATALOG)
            .find_one(doc! {"_id":&self.catalog})
            .await
            .unwrap()
            .unwrap()
    }

    async fn provision(&self) -> Option<UserService> {
        auto_provision_no_auth_services(&self.state.db, &self.owner)
            .await
            .unwrap();
        self.state
            .db
            .collection::<UserService>(CONNECTIONS)
            .find_one(doc! {"user_id":&self.owner,"catalog_service_id":&self.catalog})
            .await
            .unwrap()
    }

    async fn rest(&self, auth: auth::AuthUser) -> bool {
        use crate::services::billing::route_inventory::{BillingIngress, BillingRoutePolicy};
        let mut request = axum::http::Request::builder()
            .uri(format!("/api/v1/proxy/{}/probe", self.catalog))
            .body(axum::body::Body::empty())
            .unwrap();
        request
            .extensions_mut()
            .insert(BillingRoutePolicy::Metered(BillingIngress::Proxy));
        let before = self.effects.load(Ordering::SeqCst);
        let result = Box::pin(crate::handlers::proxy::proxy_request(
            axum::extract::State(self.state.clone()),
            auth,
            Default::default(),
            axum::extract::Path((self.catalog.clone(), "probe".into())),
            request,
        ))
        .await;
        let passed = match result {
            Ok(response) => {
                assert_eq!(response.status(), 200);
                true
            }
            Err(
                crate::errors::AppError::NotFound(_)
                | crate::errors::AppError::Forbidden(_)
                | crate::errors::AppError::ApiKeyScopeForbidden(_),
            ) => false,
            Err(error) => panic!("{error:?}"),
        };
        assert_eq!(
            self.effects.load(Ordering::SeqCst) - before,
            usize::from(passed)
        );
        passed
    }

    async fn mcp_response(&self, auth: &McpAuthContext, list: bool) -> Value {
        let request = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: if list { "tools/list" } else { "tools/call" }.into(),
            params: (!list).then(|| json!({"name":PROBE,"arguments":{}})),
        };
        let response = if list {
            Box::pin(handle_tools_list(&self.state, auth, None, &request)).await
        } else {
            Box::pin(handle_tools_call(
                &self.state,
                auth,
                None,
                &request,
                false,
                crate::services::billing::route_inventory::internal_node_dispatch_permit(),
            ))
            .await
        };
        serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 2 * 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap()
    }

    async fn mcp(&self, auth: &McpAuthContext, list: bool) -> bool {
        let before = self.effects.load(Ordering::SeqCst);
        let wire = self.mcp_response(auth, list).await;
        if list {
            return wire["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["name"] == PROBE);
        }
        let passed = wire["result"]["content"].is_array() && wire["result"]["isError"] != true;
        assert_eq!(
            self.effects.load(Ordering::SeqCst) - before,
            usize::from(passed),
            "{wire}"
        );
        passed
    }

    async fn app_key(&self) -> (String, auth::AuthUser, McpAuthContext) {
        use crate::services::key_service;
        let db = &self.state.db;
        let connection = self.provision().await.unwrap();
        let (_, raw) = key_service::client_keys::tests::issue_for_service(
            db,
            &self.owner,
            &connection.id,
            false,
        )
        .await;
        let (_, key, credential) = key_service::validate_api_key(db, &raw).await.unwrap();
        let rest = auth::api_key_auth_user(db, &key, credential, None, None)
            .await
            .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", raw.parse().unwrap());
        let mcp = authenticate_mcp(&self.state, &headers, false)
            .await
            .unwrap();
        (key.client_ownership.unwrap().client_id, rest, mcp)
    }

    async fn answer(&self, client: &str, allowed: bool) {
        let answer = doc! {
            "catalog_service_id": &self.catalog,
            "allowed": allowed,
            "version": uuid::Uuid::new_v4().to_string(),
            "answered_at": mongodb::bson::DateTime::now(),
        };
        let result = self
            .state
            .db
            .collection::<Document>(crate::models::consent::COLLECTION_NAME)
            .update_one(
                doc! {"client_id":client, "user_id":&self.owner},
                doc! {"$set":{"service_answers":[answer]}},
            )
            .await
            .unwrap();
        assert_eq!(result.matched_count, 1);
    }

    async fn approve_after(&self, change: impl Future<Output = ()>) {
        use crate::models::approval_request::{ApprovalRequest, COLLECTION_NAME};
        let requests = self.state.db.collection::<ApprovalRequest>(COLLECTION_NAME);
        let pending = loop {
            if let Some(request) = requests
                .find_one(
                    doc! {"user_id":&self.owner,"service_id":&self.catalog,"status":"pending"},
                )
                .await
                .unwrap()
            {
                break request;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        change.await;
        let axum::Json(decision) = crate::handlers::approvals::decide_request(
            State(self.state.clone()),
            test_auth_user(&self.owner),
            axum::extract::Path(pending.id),
            Default::default(),
            HeaderMap::new(),
            axum::Json(crate::handlers::approvals::DecideRequest {
                approved: true,
                duration_sec: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(decision.status, "approved");
    }

    async fn require_approval(&self) {
        approval_service::set_service_approval_config(
            &self.state.db,
            &self.owner,
            &self.catalog,
            "Catalog",
            Some(true),
            Some(&crate::models::service_approval_config::ApprovalMode::PerRequest),
            None,
            None,
        )
        .await
        .unwrap();
    }

    async fn check(
        &self,
        surface: &str,
        client: &str,
        acting: Option<&str>,
        selection: Option<Vec<String>>,
        expected: bool,
    ) {
        let method = if acting.is_some() {
            AuthMethod::Delegated
        } else {
            AuthMethod::AccessToken
        };
        let mut auth = McpAuthContext::user(self.owner.clone(), method.clone());
        auth.oauth_client_id = Some(client.into());
        auth.acting_client_id = acting.map(str::to_owned);
        auth.scope = "proxy".into();
        auth.allow_all_services = selection.is_none();
        auth.allowed_service_ids = selection.clone().unwrap_or_default();
        let actual = if surface == "rest" {
            let mut rest = test_auth_user(&self.owner);
            rest.auth_method = method;
            rest.scope = auth.scope;
            rest.oauth_client_id = auth.oauth_client_id;
            rest.acting_client_id = auth.acting_client_id;
            rest.allow_all_services = auth.allow_all_services;
            rest.allowed_service_ids = auth.allowed_service_ids;
            self.rest(rest).await
        } else {
            self.mcp(&auth, surface == "list").await
        };
        assert_eq!(
            actual, expected,
            "{surface} {client} {acting:?} {selection:?}"
        );
    }
}

async fn matrix(surface: &str, direct: bool) {
    let mut f = Fixture::new().await;
    let id = if direct {
        f.state.platform_user_rate_limit.burst = 24;
        let mut row = f.row().await;
        row.auth_method = "bearer".into();
        crate::handlers::credential_record_fixtures::set_catalog_credential(
            &f.state.encryption_keys,
            &mut row,
            b"fixture",
        )
        .await;
        f.state
            .db
            .collection::<DownstreamService>(CATALOG)
            .replace_one(doc! {"_id":&f.catalog}, row)
            .await
            .unwrap();
        f.catalog.clone()
    } else {
        f.provision().await.unwrap().id
    };
    f.set(doc! {"app_access":"people_choose","refused_app_ids":["refused","both"]})
        .await;
    for (app, permitted) in [
        ("yes", true),
        ("listed", true),
        ("absent", false),
        ("no", false),
        ("refused", false),
        ("both", false),
    ] {
        for (selection, selected) in [
            (Some(vec![id.clone()]), true),
            (None, true),
            (Some(vec!["other".into()]), false),
            (Some(vec![]), false),
        ] {
            let selected = selected && (!direct || surface == "rest" || selection.is_none());
            f.check(surface, app, None, selection, selected && permitted)
                .await;
        }
    }
}

#[tokio::test]
async fn rest_connection_selection_and_answer() {
    matrix("rest", false).await;
}

#[tokio::test]
async fn rest_catalog_selection_and_answer() {
    matrix("rest", true).await;
}

#[tokio::test]
async fn mcp_list_selection_and_answer() {
    matrix("list", false).await;
}

#[tokio::test]
async fn mcp_call_selection_and_answer() {
    matrix("call", false).await;
}

#[tokio::test]
async fn mcp_catalog_list_and_call_still_require_a_broad_selection() {
    matrix("list", true).await;
    matrix("call", true).await;
}

#[tokio::test]
async fn delegated_calls_use_the_acting_app_on_both_transports() {
    let f = Fixture::new().await;
    f.set(doc! {"app_access":"people_choose"}).await;
    f.provision().await.unwrap();
    for surface in ["rest", "list", "call"] {
        f.check(surface, "absent", Some("yes"), None, true).await;
        f.check(surface, "yes", Some("absent"), None, false).await;
    }
}

#[tokio::test]
async fn calls_without_an_app_and_delegations_without_an_actor_are_distinct() {
    let f = Fixture::new().await;
    f.set(doc! {"app_access":"people_choose"}).await;
    f.provision().await.unwrap();
    for (method, client, allowed) in [
        (AuthMethod::AccessToken, None, true),
        (AuthMethod::Delegated, Some("yes"), false),
    ] {
        let mut rest = test_auth_user(&f.owner);
        rest.auth_method = method.clone();
        rest.oauth_client_id = client.map(str::to_owned);
        rest.scope = "proxy".into();
        let mut mcp = McpAuthContext::user(f.owner.clone(), method);
        mcp.oauth_client_id = rest.oauth_client_id.clone();
        mcp.scope = rest.scope.clone();
        assert_eq!(f.rest(rest).await, allowed);
        assert_eq!(f.mcp(&mcp, true).await, allowed);
        assert_eq!(f.mcp(&mcp, false).await, allowed);
    }
}

#[tokio::test]
async fn keys_issued_to_an_app_carry_its_name_on_both_transports() {
    let f = Fixture::new().await;
    let (app, rest, mcp) = f.app_key().await;
    f.set(doc! {"app_access":"people_choose"}).await;
    for allowed in [true, false] {
        f.answer(&app, allowed).await;
        assert_eq!(f.rest(rest.clone()).await, allowed);
        assert_eq!(f.mcp(&mcp, true).await, allowed);
        assert_eq!(f.mcp(&mcp, false).await, allowed);
    }
}

#[tokio::test]
async fn rest_rechecks_the_answer_and_policy_after_approval() {
    let f = Fixture::new().await;
    let (app, rest, _) = f.app_key().await;
    f.require_approval().await;
    for change in [
        None,
        Some(doc! {"app_access":"closed"}),
        Some(doc! {"refused_app_ids":[&app]}),
    ] {
        f.set(doc! {"app_access":"people_choose"}).await;
        f.answer(&app, true).await;
        let approve = f.approve_after(async {
            match change {
                None => f.answer(&app, false).await,
                Some(fields) => f.set(fields).await,
            }
        });
        let (sent, ()) = tokio::time::timeout(Duration::from_secs(20), async {
            tokio::join!(f.rest(rest.clone()), approve)
        })
        .await
        .unwrap();
        assert!(!sent);
    }
}

#[tokio::test]
async fn mcp_rechecks_the_answer_after_approval() {
    let f = Fixture::new().await;
    let (app, _, mcp) = f.app_key().await;
    f.require_approval().await;
    f.set(doc! {"app_access":"people_choose"}).await;
    f.answer(&app, true).await;
    let (wire, ()) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(
            f.mcp_response(&mcp, false),
            f.approve_after(f.answer(&app, false))
        )
    })
    .await
    .unwrap();
    assert_eq!(f.effects.load(Ordering::SeqCst), 0);
    assert_eq!(wire["result"]["isError"], true);
    assert_eq!(
        wire["result"]["content"][0]["text"],
        crate::errors::AppError::NotFound("Service not found".into()).public_message()
    );
}

#[tokio::test]
async fn closed_keeps_the_connection_and_removing_the_setting_restores_the_previous_result() {
    let f = Fixture::new().await;
    let connection = f.provision().await.unwrap();
    for (setting, yes, absent) in [
        ("people_choose", true, false),
        ("closed", false, false),
        ("people_choose", true, false),
        ("", true, true),
    ] {
        if setting.is_empty() {
            f.state
                .db
                .collection::<Document>(CATALOG)
                .update_one(doc! {"_id":&f.catalog}, doc! {"$unset":{"app_access":""}})
                .await
                .unwrap();
        } else {
            f.set(doc! {"app_access":setting}).await;
        }
        assert_eq!(f.provision().await.unwrap().id, connection.id);
        for surface in ["rest", "list", "call"] {
            for (client, expected) in [("yes", yes), ("listed", true), ("absent", absent)] {
                f.check(surface, client, None, None, expected).await;
            }
        }
    }
}

#[tokio::test]
async fn private_catalog_readers_ignore_answers_without_a_setting_and_require_live_matching_grants()
{
    let f = Fixture::new().await;
    let db = &f.state.db;
    let actor = proxy_service::EffectiveActor::from_user_id(&f.owner);
    let mut previous = None;
    for (patch, eligible) in [
        (doc! {"refused_app_ids":["listed","both"]}, true),
        (doc! {"developer_app_ids":[]}, false),
        (
            doc! {"app_access":"people_choose","refused_app_ids":["both","refused"]},
            true,
        ),
        (doc! {"app_access":"closed"}, true),
        (doc! {"refused_app_ids":["both","refused","yes"]}, false),
    ] {
        f.set(patch).await;
        let mut row = f.row().await;
        if let Some(connection) = &previous {
            assert_eq!(
                proxy_service::verify_auto_provision_eligibility(db, connection, &f.owner)
                    .await
                    .is_ok(),
                eligible
            );
        }
        assert_eq!(
            catalog_service::require_connection_access(db, &f.owner, &row)
                .await
                .is_ok(),
            eligible
        );
        let view = mcp_service::load_authorization_catalog(
            db,
            &f.state.node_ws_manager,
            &f.owner,
            mcp_service::ServiceScope::Unrestricted,
            std::slice::from_ref(&f.catalog),
        )
        .await
        .unwrap();
        assert_eq!(
            view.services.iter().any(|s| s.service_id == f.catalog),
            eligible
        );
        row.auth_method = "bearer".into();
        row.credential_encrypted = vec![1];
        assert_eq!(
            proxy_service::authorize_master_credential(db, &row, &actor)
                .await
                .is_ok(),
            eligible
        );
        let connection = f.provision().await;
        assert_eq!(connection.is_some(), eligible);
        if let Some(connection) = connection {
            proxy_service::verify_auto_provision_eligibility(db, &connection, &f.owner)
                .await
                .unwrap();
            previous = Some(connection.clone());
            db.collection::<UserService>(CONNECTIONS)
                .delete_one(doc! {"_id":connection.id})
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
async fn reconciliation_ignores_stored_yes_without_the_setting() {
    let f = Fixture::new().await;
    let connection = f.provision().await.unwrap();
    assert_eq!(f.provision().await.unwrap().id, connection.id);
    f.set(doc! {"developer_app_ids":[]}).await;
    assert!(f.provision().await.is_none());
}

#[tokio::test]
async fn only_a_live_yes_keeps_an_unlisted_connection_during_reconciliation() {
    let f = Fixture::new().await;
    f.set(doc! {
        "developer_app_ids": [], "app_access": "people_choose",
        "refused_app_ids": ["both", "refused"],
    })
    .await;
    let connection = f.provision().await.unwrap();
    f.set(doc! {"app_access":"closed"}).await;
    assert_eq!(f.provision().await.unwrap().id, connection.id);
    let db = &f.state.db;
    let clients = db.collection::<Document>(crate::models::oauth_client::COLLECTION_NAME);
    clients
        .update_one(doc! {"_id":"yes"}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert!(f.provision().await.is_none());
    clients
        .update_one(doc! {"_id":"yes"}, doc! {"$set":{"is_active":true}})
        .await
        .unwrap();
    let replacement = f.provision().await.unwrap();
    assert_ne!(replacement.id, connection.id);
    let consents = db.collection::<Document>(crate::models::consent::COLLECTION_NAME);
    consents
        .update_one(
            doc! {"client_id":"yes"},
            doc! {"$set":{"service_answers.0.catalog_service_id":"another"}},
        )
        .await
        .unwrap();
    assert!(f.provision().await.is_none());
    consents
        .update_one(
            doc! {"client_id": "yes"},
            doc! {"$set": {
                "service_answers.0.catalog_service_id": &f.catalog,
                "expires_at": mongodb::bson::DateTime::from_millis(1),
            }},
        )
        .await
        .unwrap();
    assert!(f.provision().await.is_none());
}
