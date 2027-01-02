use crate::models::audit_log::{AuditLog, COLLECTION_NAME as AUDIT};
use crate::services::{
    assistant_cma_reservation_recovery as recovery, audit_chain_service, audit_service,
    role_service,
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use base64::Engine;
use tower::ServiceExt;

const SANDBOXES: &str = "/api/v1/sandboxes";
const AGENTS: &str = "/api/v1/agents";
const LIFECYCLE: &str = "/api/v1/agent-lifecycle/op_1";
const OPERATION_NOT_FOUND: &str = r#"{
    "type":"https://spec.chrono-ai.fun/cma/1.0/problems/agent-lifecycle-operation-not-found",
    "title":"agent lifecycle operation not found",
    "status":404,
    "detail":"the Agent lifecycle operation does not exist",
    "code":"not_found"
}"#;

fn missing_operation() -> ResponseTemplate {
    ResponseTemplate::new(404).set_body_raw(OPERATION_NOT_FOUND, "application/problem+json")
}

async fn admin_token(f: &Fixture) -> (String, String) {
    let id = uuid::Uuid::new_v4();
    role_service::seed_system_roles(&f.db).await.unwrap();
    let roles = role_service::get_platform_role_ids(&f.db).await.unwrap();
    let mut admin = crate::test_utils::test_user(&id.to_string(), UserType::Person);
    admin.role_ids.push(roles.admin);
    f.db.collection(crate::models::user::COLLECTION_NAME)
        .insert_one(admin)
        .await
        .unwrap();
    let token = crate::crypto::jwt::generate_access_token(
        &f.jwt,
        &f.config,
        &id,
        "openid profile",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    (id.to_string(), token)
}

struct ReleaseRoute {
    app: Router,
    uri: String,
    admin_id: String,
    token: String,
    body: Value,
    creation: AssistantCmaCreation,
}

impl ReleaseRoute {
    async fn new(f: &Fixture, path: &str) -> Self {
        let creation = pending(f, path).await;
        let row = parent(f, &creation).await;
        let (admin_id, token) = admin_token(f).await;
        let app = crate::routes::build_router()
            .1
            .with_state(crate::test_utils::test_app_state(f.db.clone()));
        Self {
            app,
            admin_id,
            token,
            uri: format!(
                "/api/v1/admin/cma-sandbox-reservations/{}/release-empty-inventory",
                row.id
            ),
            body: json!({"generation":row.generation,"revision":row.agent_reference_version,
                "creation_revision":creation.revision,"reason":"Service desk case 2995"}),
            creation,
        }
    }

    async fn expire(&self, f: &Fixture) {
        f.db.collection::<Document>(COLLECTION_NAME).update_one(doc!{"_id":&self.creation.id},
            doc!{"$set":{"first_dispatched_at":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::days(2))}}).await.unwrap();
    }

    async fn cleared(f: &Fixture, path: &str) -> Self {
        let mut route = Self::new(f, path).await;
        if path == AGENTS {
            route.creation = change_creation(
                &f.db,
                &route.creation,
                CreationChange::Receipt(CreationReceipt::Lifecycle("op_1".into())),
            )
            .await
            .unwrap();
        }
        let mut row = parent(f, &route.creation).await;
        let old = Utc::now() - chrono::Duration::days(4);
        row.created_at = old;
        row.updated_at = old;
        route.creation.created_at = old;
        route.creation.updated_at = old;
        route.creation.first_dispatched_at = Some(old);
        f.db.collection::<AssistantCmaSandbox>(PARENTS)
            .replace_one(doc! {"_id":&row.id}, &row)
            .await
            .unwrap();
        f.db.collection::<AssistantCmaCreation>(COLLECTION_NAME)
            .replace_one(doc! {"_id":&route.creation.id}, &route.creation)
            .await
            .unwrap();
        route.body["revision"] = json!(row.agent_reference_version);
        route.body["creation_revision"] = json!(route.creation.revision);
        route.body["cma_data_cleared_at"] = json!(Utc::now() - chrono::Duration::days(2));
        route
    }

    async fn refused_without_timestamp(&self, expected: &str) {
        let mut body = self.body.clone();
        body.as_object_mut().unwrap().remove("cma_data_cleared_at");
        let (status, response) = self.send(&self.token, &body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{response}");
        assert_eq!(response["error_code"], 1004);
        assert_eq!(response["message"], format!("Conflict: {expected}"));
    }

    async fn send(&self, token: &str, body: &Value) -> (StatusCode, Value) {
        let response = self
            .app
            .clone()
            .oneshot(
                Request::post(&self.uri)
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let data = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        (status, serde_json::from_slice(&data).unwrap())
    }

    async fn refused(&self, f: &Fixture, reason: &str) {
        let (status, body) = self.send(&self.token, &self.body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(body["message"].as_str().unwrap().contains(reason), "{body}");
        assert!(parent(f, &self.creation).await.occupies_account_slot);
        let saved = f.saved(&self.creation.id).await;
        assert_eq!(saved.revision, self.creation.revision);
        assert_eq!(saved.request_ciphertext, self.creation.request_ciphertext);
    }
}

async fn inventory(f: &Fixture, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(SANDBOXES))
        .respond_with(response)
        .mount(&f.server)
        .await;
}

async fn lifecycle(f: &Fixture, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(LIFECYCLE))
        .respond_with(response)
        .mount(&f.server)
        .await;
}

#[tokio::test]
async fn empty_inventory_releases_once_and_admits_the_next_create() {
    let f = Fixture::with_management(false).await;
    let route = ReleaseRoute::new(&f, SANDBOXES).await;
    route.expire(&f).await;
    check_concurrent_release(f, route).await;
}

#[tokio::test]
async fn cleared_missing_operation_releases_once_after_failed_recovery() {
    let f = Fixture::with_management(false).await;
    let mut route = ReleaseRoute::cleared(&f, AGENTS).await;
    route
        .refused_without_timestamp("cma_inventory_release_ineligible")
        .await;
    let before = parent(&f, &route.creation).await;
    lifecycle(&f, missing_operation()).await;
    assert!(matches!(
        recovery::recover_one(&f.db, &f.gateway(), &before).await,
        Err(AppError::NotFound(_))
    ));
    let after = parent(&f, &route.creation).await;
    route.creation = f.saved(&route.creation.id).await;
    assert_eq!(after.updated_at, before.updated_at);
    assert!(route.creation.updated_at > before.updated_at);
    assert!(route.creation.recovery_checked_at.unwrap() > before.updated_at);
    route.body["revision"] = json!(after.agent_reference_version);
    route.body["creation_revision"] = json!(route.creation.revision);
    f.server.reset().await;
    lifecycle(&f, missing_operation()).await;
    check_concurrent_release(f, route).await;
}

async fn check_concurrent_release(f: Fixture, route: ReleaseRoute) {
    inventory(
        &f,
        ResponseTemplate::new(200)
            .set_body_json(json!({"items":[]}))
            .set_delay(Duration::from_millis(100)),
    )
    .await;
    let (other_id, other_token) = admin_token(&f).await;
    let (left, right) = tokio::join!(
        route.send(&route.token, &route.body),
        route.send(&other_token, &route.body)
    );
    let (win, lose, winner_id) = if left.0 == StatusCode::OK {
        (&left, &right, &route.admin_id)
    } else {
        (&right, &left, &other_id)
    };
    assert_eq!(win.0, StatusCode::OK, "{win:?}");
    assert_eq!(lose.0, StatusCode::CONFLICT, "{lose:?}");
    assert_eq!(win.1["reservation"]["occupies_account_slot"], false);
    let saved = f.saved(&route.creation.id).await;
    let row = parent(&f, &saved).await;
    assert!(saved.released_by_inventory);
    assert!(saved.operation_id.is_none() && row.operation_id.is_none());
    assert!(
        admin::list(&f.db, Some(&f.owner), None, None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    let reads = f.server.received_requests().await.unwrap();
    if route.creation.operation_id.is_some() {
        assert_eq!(
            reads.iter().filter(|r| r.url.path() == LIFECYCLE).count(),
            reads.iter().filter(|r| r.url.path() == SANDBOXES).count()
        );
        assert_eq!(reads[0].url.path(), LIFECYCLE);
    }
    recovery::sweep(&crate::test_utils::test_app_state(f.db.clone()))
        .await
        .unwrap();
    recover_owner(&f.db, &f.gateway(), &f.owner).await.unwrap();
    assert_eq!(
        f.server.received_requests().await.unwrap().len(),
        reads.len()
    );
    assert_eq!(f.saved(&saved.id).await.revision, saved.revision);
    assert_eq!(row.admission_state, SandboxAdmissionState::Retired);
    assert_eq!(saved.submission_state, "confirmed_not_created");
    assert_eq!(row.submission_state, saved.submission_state);
    assert!(
        saved.request_ciphertext.is_none()
            && saved.request_context_version.is_none()
            && row.request_ciphertext.is_none()
            && row.request_context_version.is_none()
    );
    let inspection = admin::inspect(&f.db, &f.gateway(), &row.id, &actor(&f))
        .await
        .unwrap();
    assert!(matches!(
        inspection.outcome,
        admin::InspectionOutcome::Unknown {
            reason: "released_after_inventory_check"
        }
    ));
    let audits: Vec<_> =
        f.db.collection::<AuditLog>(AUDIT)
            .find(doc! {"event_type":"admin_cma_sandbox_reservation_resolved"})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
    assert_eq!(audits.len(), 1);
    let audit = &audits[0];
    assert_eq!(audit.user_id.as_ref(), Some(winner_id));
    assert!(audit.seq.is_some() && audit.entry_hash.is_some());
    let mut expected = json!({
        "action":"release_empty_inventory","result":"resolved","reason":"Service desk case 2995",
        "reservation_id":row.id,"owner_id":f.owner,"cma_service_id":f.catalog.id,
        "generation":route.body["generation"],"revision":route.body["revision"],"creation_revision":route.creation.revision,
        "inventory_checked":0,"inventory_live":0,"unknown_live":0
    });
    if let Some(at) = route.body.get("cma_data_cleared_at") {
        expected["cma_data_cleared_at"] = at.clone();
        expected["operation"] = json!("not_found");
    }
    assert_eq!(audit.event_data.as_ref(), Some(&expected));
    let chain = audit_chain_service::verify_chain(
        &f.db,
        audit_service::audit_chain_hmac_key().unwrap(),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(chain.status, audit_chain_service::AuditChainStatus::Ok);
    assert_gets_only(&f).await;
    let next = f
        .admit(&f.target, SANDBOXES, "new-sandbox", BODY)
        .await
        .unwrap();
    next.before_send(&f.request(SANDBOXES, "new-sandbox", BODY))
        .await
        .unwrap();
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn inventory_requires_complete_pages_and_exact_live_links() {
    let f = Fixture::with_management(false).await;
    let route = ReleaseRoute::new(&f, SANDBOXES).await;
    route.expire(&f).await;
    let owner = f.owner.clone();
    Mock::given(method("GET")).and(path(SANDBOXES)).respond_with(move |req: &wiremock::Request| {
        let assertion = req.headers["x-nyxid-identity-token"].to_str().unwrap();
        let payload = assertion.split('.').nth(1).unwrap();
        let claims: Value = serde_json::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload).unwrap()
        ).unwrap();
        assert_eq!(claims["sub"], owner);
        let page = match req.url.query_pairs().find(|(k,_)| k=="cursor") {
            None => json!({"items":[{"owner":owner,"id":"old","status":"retired"}],"next":"second"}),
            Some((_,cursor)) if cursor=="second" => json!({"items":[{"owner":owner,"id":"existing","status":"pausing"}],"next":null}),
            _ => return ResponseTemplate::new(400),
        };
        ResponseTemplate::new(200).set_body_json(page)
    }).mount(&f.server).await;
    let mut link = parent(&f, &route.creation).await;
    link.id = uuid::Uuid::new_v4().to_string();
    link.user_id = uuid::Uuid::new_v4().to_string();
    link.source = "discovered".into();
    link.idempotency_key = None;
    link.request_hash = None;
    link.request_ciphertext = None;
    link.request_context_version = None;
    link.cma_sandbox_id = Some("existing".into());
    link.admission_state = SandboxAdmissionState::Associated;
    link.occupies_account_slot = false;
    let links = f.db.collection::<AssistantCmaSandbox>(PARENTS);
    links.insert_one(&link).await.unwrap();
    route.refused(&f, "cma_inventory_unlinked_sandbox").await;
    link.user_id = f.owner.clone();
    link.cma_service_id = "another-service".into();
    links
        .replace_one(doc! {"_id":&link.id}, &link)
        .await
        .unwrap();
    route.refused(&f, "cma_inventory_unlinked_sandbox").await;
    link.cma_service_id = f.catalog.id.clone();
    links
        .replace_one(doc! {"_id":&link.id}, &link)
        .await
        .unwrap();
    let (status, body) = route.send(&route.token, &route.body).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let audit =
        f.db.collection::<AuditLog>(AUDIT)
            .find_one(doc! {"event_type":"admin_cma_sandbox_reservation_resolved"})
            .await
            .unwrap()
            .unwrap()
            .event_data
            .unwrap();
    assert_eq!(audit["inventory_checked"], 2);
    assert_eq!(audit["inventory_live"], 1);
    assert_gets_only(&f).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn inventory_errors_and_unreadable_pages_keep_the_slot() {
    let f = Fixture::with_management(false).await;
    let route = ReleaseRoute::new(&f, SANDBOXES).await;
    route.expire(&f).await;
    for response in [
        ResponseTemplate::new(503),
        ResponseTemplate::new(206).set_body_json(json!({"items":[]})),
        ResponseTemplate::new(200).set_body_string("{"),
        ResponseTemplate::new(200).set_body_json(json!([[], null])),
        ResponseTemplate::new(200).set_body_json(json!({"items":[["x",f.owner,"retired"]]})),
        ResponseTemplate::new(200).set_body_json(json!({"next":null})),
        ResponseTemplate::new(200).set_body_json(json!({"items":[],"next":"repeated"})),
        ResponseTemplate::new(200).set_body_json(json!({"items":[],"has_more":true})),
        ResponseTemplate::new(200)
            .set_body_json(json!({"items":[{"id":"x","owner":"other","status":"retired"}]})),
        ResponseTemplate::new(200).set_body_json(json!({"items":[{"id":"x","owner":f.owner}]})),
        ResponseTemplate::new(200)
            .set_body_json(json!({"items":[]}))
            .set_delay(Duration::from_secs(25)),
    ] {
        f.server.reset().await;
        inventory(&f, response).await;
        route.refused(&f, "cma_inventory_incomplete").await;
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn inventory_release_refuses_receipts_live_windows_and_stale_edits_before_reading_cma() {
    let f = Fixture::with_management(false).await;
    let route = ReleaseRoute::new(&f, SANDBOXES).await;
    route.refused(&f, "cma_replay_window_not_expired").await;
    route.expire(&f).await;
    for field in ["generation", "revision", "creation_revision"] {
        let mut stale = route.body.clone();
        stale[field] = json!(999);
        assert_eq!(
            route.send(&route.token, &stale).await.0,
            StatusCode::CONFLICT
        );
    }
    for reason in [" ".into(), "r".repeat(513)] {
        let mut invalid = route.body.clone();
        invalid["reason"] = json!(reason);
        assert!(route.send(&route.token, &invalid).await.0.is_client_error());
    }
    for (collection, id, field) in [
        (PARENTS, &route.creation.sandbox_ref_id, "operation_id"),
        (PARENTS, &route.creation.sandbox_ref_id, "cma_sandbox_id"),
        (COLLECTION_NAME, &route.creation.id, "operation_id"),
        (COLLECTION_NAME, &route.creation.id, "cma_agent_id"),
        (COLLECTION_NAME, &route.creation.id, "covered_key"),
        (COLLECTION_NAME, &route.creation.id, "cma_sandbox_id"),
    ] {
        let rows = f.db.collection::<Document>(collection);
        rows.update_one(doc! {"_id":id}, doc! {"$set":{field:"receipt"}})
            .await
            .unwrap();
        route.refused(&f, "cma_inventory_release_ineligible").await;
        rows.update_one(doc! {"_id":id}, doc! {"$unset":{field:""}})
            .await
            .unwrap();
    }
    f.db.collection::<Document>(COLLECTION_NAME)
        .update_one(
            doc! {"_id":&route.creation.id},
            doc! {"$set":{"path":"/api/v1/agents"}},
        )
        .await
        .unwrap();
    route.refused(&f, "cma_inventory_release_ineligible").await;
    assert!(f.server.received_requests().await.unwrap().is_empty());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn cleared_direct_creation_allows_changed_fingerprint_only_on_the_same_active_service() {
    let f = Fixture::with_management(false).await;
    let route = ReleaseRoute::cleared(&f, SANDBOXES).await;
    let services =
        f.db.collection::<DownstreamService>(crate::models::downstream_service::COLLECTION_NAME);
    let mut changed = f.catalog.clone();
    changed.identity_include_email = true;
    services
        .replace_one(doc! {"_id":&changed.id}, &changed)
        .await
        .unwrap();
    route
        .refused_without_timestamp("cma_configuration_required")
        .await;
    services
        .update_one(doc! {"_id":&changed.id}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    route.refused(&f, "cma_configuration_required").await;
    let mut replacement = changed.clone();
    replacement.id = uuid::Uuid::new_v4().to_string();
    services.delete_one(doc! {"_id":&changed.id}).await.unwrap();
    services.insert_one(&replacement).await.unwrap();
    route.refused(&f, "cma_configuration_required").await;
    assert!(f.server.received_requests().await.unwrap().is_empty());
    services
        .delete_one(doc! {"_id":&replacement.id})
        .await
        .unwrap();
    services.insert_one(&changed).await.unwrap();

    // Legacy journals may predate first_dispatched_at.
    f.db.collection::<Document>(COLLECTION_NAME)
        .update_one(
            doc! {"_id":&route.creation.id},
            doc! {"$unset":{"first_dispatched_at":""}},
        )
        .await
        .unwrap();
    inventory(
        &f,
        ResponseTemplate::new(200).set_body_json(json!({"items":[]})),
    )
    .await;
    let (status, body) = route.send(&route.token, &route.body).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = &route.creation.sandbox_ref_id;
    let inspection = admin::inspect(&f.db, &f.gateway(), id, &actor(&f))
        .await
        .unwrap();
    assert!(!inspection.reservation.occupies_account_slot);
    assert!(matches!(
        inspection.outcome,
        admin::InspectionOutcome::Unknown {
            reason: "released_after_inventory_check"
        }
    ));
    let data =
        f.db.collection::<AuditLog>(AUDIT)
            .find_one(doc! {"event_type":"admin_cma_sandbox_reservation_resolved"})
            .await
            .unwrap()
            .unwrap()
            .event_data
            .unwrap();
    assert_eq!(
        data["cma_data_cleared_at"],
        route.body["cma_data_cleared_at"]
    );
    assert!(data.get("operation").is_none());
    let reads = f.server.received_requests().await.unwrap();
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].url.path(), SANDBOXES);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn cleared_operation_requires_an_exact_not_found_before_inventory() {
    let f = Fixture::with_management(false).await;
    let route = ReleaseRoute::cleared(&f, AGENTS).await;
    let problem =
        |body: &str| ResponseTemplate::new(404).set_body_raw(body, "application/problem+json");
    for response in [
        problem(&OPERATION_NOT_FOUND.replace("agent-lifecycle-operation-not-found", "not-found")),
        problem(
            &OPERATION_NOT_FOUND
                .replace("agent-lifecycle-operation-not-found", "resource-not-found"),
        ),
        ResponseTemplate::new(404),
        ResponseTemplate::new(404).set_body_raw("<html>Not Found</html>", "text/html"),
        problem(&OPERATION_NOT_FOUND[..OPERATION_NOT_FOUND.len() - 1]),
        problem(&OPERATION_NOT_FOUND.replace("not_found", "unknown")),
        problem(r#"{"type":404,"code":"not_found"}"#),
        ResponseTemplate::new(200).set_body_json(json!({"id":"op_1","status":"queued"})),
        ResponseTemplate::new(200).set_body_json(json!({"id":"op_1","status":"failed"})),
        ResponseTemplate::new(200)
            .set_body_json(json!({"id":"op_1","status":"ready","agent_id":"a"})),
        ResponseTemplate::new(200).set_body_json(json!({"id":"other","status":"failed"})),
        ResponseTemplate::new(403),
        ResponseTemplate::new(500),
        missing_operation().set_delay(Duration::from_secs(25)),
    ] {
        f.server.reset().await;
        lifecycle(&f, response).await;
        inventory(
            &f,
            ResponseTemplate::new(200).set_body_json(json!({"items":[]})),
        )
        .await;
        route
            .refused(&f, "cma_inventory_operation_not_absent")
            .await;
        let reads = f.server.received_requests().await.unwrap();
        assert_eq!(reads.len(), 1);
        assert_eq!(reads[0].method, "GET");
        assert_eq!(reads[0].url.path(), LIFECYCLE);
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn cleared_release_checks_an_operation_saved_on_either_record() {
    let f = Fixture::with_management(false).await;
    let route = ReleaseRoute::cleared(&f, SANDBOXES).await;
    lifecycle(&f, ResponseTemplate::new(403)).await;
    for (collection, id) in [
        (PARENTS, &route.creation.sandbox_ref_id),
        (COLLECTION_NAME, &route.creation.id),
    ] {
        let rows = f.db.collection::<Document>(collection);
        rows.update_one(doc! {"_id":id}, doc! {"$set":{"operation_id":"op_1"}})
            .await
            .unwrap();
        route
            .refused_without_timestamp("cma_inventory_release_ineligible")
            .await;
        route
            .refused(&f, "cma_inventory_operation_not_absent")
            .await;
        rows.update_one(doc! {"_id":id}, doc! {"$unset":{"operation_id":""}})
            .await
            .unwrap();
    }
    let reads = f.server.received_requests().await.unwrap();
    assert_eq!(reads.len(), 2);
    assert!(
        reads
            .iter()
            .all(|r| r.method == "GET" && r.url.path() == LIFECYCLE)
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn cleared_operation_still_requires_complete_linked_inventory_and_erasure_fence() {
    let f = Fixture::with_management(false).await;
    let route = ReleaseRoute::cleared(&f, AGENTS).await;
    for (page, reason) in [
        (
            json!({"items":[{"id":"unlinked","status":"ready","owner":f.owner}]}),
            "cma_inventory_unlinked_sandbox",
        ),
        (
            json!({"items":[],"next":"loop"}),
            "cma_inventory_incomplete",
        ),
        (json!({"items":[]}), "Account erasure"),
    ] {
        f.server.reset().await;
        if reason == "Account erasure" {
            f.db.collection::<Document>(crate::services::erasure_admission::COLLECTION)
                .update_one(
                    doc! {"_id":&f.owner},
                    doc! {"$set":{"erasure_accepted":true}},
                )
                .upsert(true)
                .await
                .unwrap();
        }
        lifecycle(&f, missing_operation()).await;
        inventory(&f, ResponseTemplate::new(200).set_body_json(page)).await;
        route.refused(&f, reason).await;
        let requests = f.server.received_requests().await.unwrap();
        assert_eq!(requests[0].url.path(), LIFECYCLE);
        assert_eq!(requests[1].url.path(), SANDBOXES);
        assert_eq!(
            f.saved(&route.creation.id).await.operation_id.as_deref(),
            Some("op_1")
        );
    }
    assert_eq!(
        f.db.collection::<AuditLog>(AUDIT)
            .count_documents(doc! {"event_type":"admin_cma_sandbox_reservation_resolved"})
            .await
            .unwrap(),
        0
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn cleared_release_checks_authority_fences_and_times_before_cma() {
    let f = Fixture::with_management(false).await;
    let mut route = ReleaseRoute::cleared(&f, AGENTS).await;
    let owner_token = crate::crypto::jwt::generate_access_token(
        &f.jwt,
        &f.config,
        &uuid::Uuid::parse_str(&f.owner).unwrap(),
        "openid profile",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        route.send(&owner_token, &route.body).await.0,
        StatusCode::FORBIDDEN
    );
    for field in ["generation", "revision", "creation_revision"] {
        let mut stale = route.body.clone();
        stale[field] = json!(999);
        assert_eq!(
            route.send(&route.token, &stale).await.0,
            StatusCode::CONFLICT
        );
    }
    let body = route.body.clone();
    for at in [
        Utc::now() - chrono::Duration::hours(23),
        Utc::now() + chrono::Duration::days(1),
    ] {
        route.body["cma_data_cleared_at"] = json!(at);
        route.refused(&f, "cma_inventory_release_ineligible").await;
    }
    route.body = body;
    let row = parent(&f, &route.creation).await;
    let now = bson::DateTime::now();
    for change in [
        doc! {"first_dispatched_at":now},
        doc! {"first_dispatched_at":null,"created_at":now},
        doc! {"covered_key":"covered"},
        doc! {"cma_sandbox_id":"known"},
        doc! {"cma_agent_id":"known"},
        doc! {"operation_id":"disagrees"},
    ] {
        let rows = f.db.collection::<Document>(COLLECTION_NAME);
        rows.update_one(doc! {"_id":&route.creation.id}, doc! {"$set":change})
            .await
            .unwrap();
        route.refused(&f, "cma_inventory_release_ineligible").await;
        f.db.collection::<AssistantCmaCreation>(COLLECTION_NAME)
            .replace_one(doc! {"_id":&route.creation.id}, &route.creation)
            .await
            .unwrap();
    }
    for change in [
        doc! {"last_observed":now},
        doc! {"updated_at":now},
        doc! {"cma_sandbox_id":"known"},
    ] {
        f.db.collection::<Document>(PARENTS)
            .update_one(doc! {"_id":&row.id}, doc! {"$set":change})
            .await
            .unwrap();
        route.refused(&f, "cma_inventory_release_ineligible").await;
        f.db.collection::<AssistantCmaSandbox>(PARENTS)
            .replace_one(doc! {"_id":&row.id}, &row)
            .await
            .unwrap();
    }
    assert!(f.server.received_requests().await.unwrap().is_empty());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn cleared_release_requires_a_full_day_before_the_loss() {
    for (path, collection, field) in [
        (AGENTS, PARENTS, "updated_at"),
        (AGENTS, COLLECTION_NAME, "first_dispatched_at"),
        (SANDBOXES, COLLECTION_NAME, "updated_at"),
        (SANDBOXES, COLLECTION_NAME, "created_at"),
    ] {
        let f = Fixture::with_management(false).await;
        let mut route = ReleaseRoute::cleared(&f, path).await;
        let loss = Utc::now() - chrono::Duration::days(2);
        route.body["cma_data_cleared_at"] = json!(loss);
        let rows = f.db.collection::<Document>(collection);
        let id = if collection == PARENTS {
            &route.creation.sandbox_ref_id
        } else {
            &route.creation.id
        };
        if field == "created_at" {
            rows.update_one(doc! {"_id":id}, doc! {"$unset":{"first_dispatched_at":""}})
                .await
                .unwrap();
        }
        if path == AGENTS {
            lifecycle(&f, missing_operation()).await;
        }
        inventory(
            &f,
            ResponseTemplate::new(200).set_body_json(json!({"items":[]})),
        )
        .await;

        let before = |hours| bson::DateTime::from_chrono(loss - chrono::Duration::hours(hours));
        rows.update_one(doc! {"_id":id}, doc! {"$set":{field:before(23)}})
            .await
            .unwrap();
        route.refused(&f, "cma_inventory_release_ineligible").await;
        assert!(f.server.received_requests().await.unwrap().is_empty());

        rows.update_one(doc! {"_id":id}, doc! {"$set":{field:before(25)}})
            .await
            .unwrap();
        let (status, body) = route.send(&route.token, &route.body).await;
        assert_eq!(status, StatusCode::OK, "{collection}.{field}: {body}");
        assert_eq!(body["reservation"]["occupies_account_slot"], false);
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn cleared_operation_uses_the_parent_time_across_repeated_recovery_checks() {
    let f = Fixture::with_management(false).await;
    let mut route = ReleaseRoute::cleared(&f, AGENTS).await;
    let parent_id = &route.creation.sandbox_ref_id;
    let old = parent(&f, &route.creation).await.updated_at;
    let checked = bson::DateTime::now();
    route.creation.revision = 4000;
    route.body["creation_revision"] = json!(route.creation.revision);
    f.db.collection::<Document>(COLLECTION_NAME)
        .update_one(doc! {"_id":&route.creation.id}, doc! {"$set":{
            "revision":route.creation.revision,"updated_at":checked,"recovery_checked_at":checked
        }}).await.unwrap();
    lifecycle(&f, missing_operation()).await;
    inventory(
        &f,
        ResponseTemplate::new(200).set_body_json(json!({"items":[]})),
    )
    .await;
    let parents = f.db.collection::<Document>(PARENTS);
    parents
        .update_one(doc! {"_id":parent_id}, doc! {"$set":{"updated_at":checked}})
        .await
        .unwrap();
    route.refused(&f, "cma_inventory_release_ineligible").await;
    assert!(f.server.received_requests().await.unwrap().is_empty());

    parents
        .update_one(
            doc! {"_id":parent_id},
            doc! {"$set":{"updated_at":bson::DateTime::from_chrono(old)}},
        )
        .await
        .unwrap();
    let (status, body) = route.send(&route.token, &route.body).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["reservation"]["occupies_account_slot"], false);
    let reads = f.server.received_requests().await.unwrap();
    assert_eq!(reads.len(), 2);
    assert_eq!(reads[0].url.path(), LIFECYCLE);
    assert_eq!(reads[1].url.path(), SANDBOXES);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn cleared_creation_without_operation_requires_an_old_journal() {
    let f = Fixture::with_management(false).await;
    let route = ReleaseRoute::cleared(&f, SANDBOXES).await;
    let now = bson::DateTime::now();
    f.db.collection::<Document>(COLLECTION_NAME)
        .update_one(
            doc! {"_id":&route.creation.id},
            doc! {"$set":{"updated_at":now,"recovery_checked_at":now}},
        )
        .await
        .unwrap();
    route.refused(&f, "cma_inventory_release_ineligible").await;
    assert!(f.server.received_requests().await.unwrap().is_empty());
    f.db.drop().await.unwrap();
}
