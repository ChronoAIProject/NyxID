const PROBLEM: &str = r#"{"type":"https://spec.chrono-ai.fun/cma/1.0/problems/store-failed","title":"store failed","status":503,"detail":"store unavailable","code":"store_failed","retryable":false}"#;

fn marker_headers(values: &[&str]) -> http::HeaderMap {
    let mut headers = http::HeaderMap::new();
    for value in values {
        headers.append("cma-create-attempt", value.parse().unwrap());
    }
    headers
}

#[test]
fn classifier_requires_one_exact_marker_and_allocating_post() {
    let mut row = creation();
    let headers = marker_headers(&["not-admitted-v1"]);
    for route in ["/api/v1/agents", SANDBOX_ROUTE] {
        row.path = route.into();
        assert!(matches!(
            creation_refusal(&row, 503, &headers, PROBLEM.as_bytes(), false),
            Some(CreationChange::Refused {
                evidence: RefusalEvidence::ThisAttempt,
                status: 503,
                code,
            }) if code == "store_failed"
        ));
    }
    for invalid in [
        marker_headers(&[]),
        marker_headers(&["not-admitted-v1", "not-admitted-v1"]),
        marker_headers(&["not-admitted-v1, not-admitted-v1"]),
        marker_headers(&["not-admitted-v2"]),
        marker_headers(&["Not-Admitted-v1"]),
        marker_headers(&["not-admitted-v1 "]),
    ] {
        assert!(creation_refusal(&row, 503, &invalid, PROBLEM.as_bytes(), false).is_none());
    }
    assert!(creation_refusal(&row, 502, &headers, PROBLEM.as_bytes(), false).is_none());
    for (method, path, allocates) in [
        ("POST", "/api/v1/agents", false),
        ("POST", "/api/v1/workspaces/wks_1/agents", false),
        ("GET", SANDBOX_ROUTE, true),
    ] {
        row.path = path.into();
        row.method = method.into();
        row.creates_sandbox = allocates;
        assert!(creation_refusal(&row, 503, &headers, PROBLEM.as_bytes(), false).is_none());
    }
}

#[test]
fn classifier_requires_complete_unambiguous_problem_without_receipts() {
    let headers = marker_headers(&["not-admitted-v1"]);
    let row = creation();
    let accepts = |body: &[u8]| creation_refusal(&row, 503, &headers, body, false).is_some();
    let problem: Value = serde_json::from_str(PROBLEM).unwrap();
    for field in ["status", "type", "code"] {
        let mut missing = problem.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(!accepts(&serde_json::to_vec(&missing).unwrap()));
    }
    for (field, value) in [
        ("status", serde_json::json!(502)),
        ("status", serde_json::json!("503")),
        ("code", serde_json::json!("store-failed")),
        (
            "type",
            serde_json::json!("https://other.test/cma/1.0/problems/store-failed"),
        ),
    ] {
        let mut wrong = problem.clone();
        wrong[field] = value;
        assert!(!accepts(&serde_json::to_vec(&wrong).unwrap()));
    }
    for field in ["id", "operation_id", "agent_id", "sandbox_id"] {
        let mut with_id = problem.clone();
        with_id[field] = Value::Null;
        assert!(accepts(&serde_json::to_vec(&with_id).unwrap()));
        with_id[field] = "known".into();
        assert!(!accepts(&serde_json::to_vec(&with_id).unwrap()));
        let duplicate =
            PROBLEM.replacen('{', &format!(r#"{{"{field}":"known","{field}":null,"#), 1);
        assert!(!accepts(duplicate.as_bytes()));
    }
    assert!(!accepts(
        PROBLEM.replacen('{', r#"{"status":503,"#, 1).as_bytes()
    ));
    assert!(!accepts(&PROBLEM.as_bytes()[..PROBLEM.len() - 1]));
    assert!(!accepts(format!("{PROBLEM} null").as_bytes()));
    assert!(!accepts(b"invalid JSON"));
}

async fn mount_refusal(f: &Fixture, route: &str, marked: bool) {
    let mut reply = ResponseTemplate::new(503).set_body_raw(PROBLEM, "application/problem+json");
    if marked {
        reply = reply
            .insert_header("CMA-Create-Attempt", "not-admitted-v1")
            .insert_header("Cache-Control", "no-store");
    }
    Mock::given(method("POST"))
        .and(path(route))
        .and(wiremock::matchers::header(
            "idempotency-key",
            "original-key",
        ))
        .respond_with(reply)
        .mount(&f.server)
        .await;
}

async fn permit_for(f: &Fixture, route: &str) -> CmaDispatchPermit {
    f.admit(&f.target, route, "original-key", UNCONFIRMED)
        .await
        .unwrap()
}

async fn send(f: &Fixture, permit: &CmaDispatchPermit, request_marker: bool) -> reqwest::Response {
    let mut request = f.request(&permit.path, "original-key", UNCONFIRMED);
    if request_marker {
        request
            .headers_mut()
            .insert("cma-create-attempt", "not-admitted-v1".parse().unwrap());
    }
    permit.prepare_request(&mut request).await.unwrap();
    let response = reqwest::Client::new().execute(request).await.unwrap();
    assert_eq!(response.status(), 503);
    response
}

async fn assert_held(f: &Fixture, row: &AssistantCmaCreation, state: &str, posts: usize) {
    let saved = f.saved(&row.id).await;
    assert_eq!(saved.submission_state, state);
    assert!(saved.request_ciphertext.is_some());
    let slot = sandboxes::get_owned(&f.db, &f.owner, &row.sandbox_ref_id)
        .await
        .unwrap();
    assert!(slot.occupies_account_slot && slot.request_ciphertext.is_some());
    let audits =
        f.db.collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME);
    assert_eq!(
        audits
            .count_documents(doc! {"event_type":"cma_sandbox_creation_refused"})
            .await
            .unwrap(),
        0
    );
    assert_eq!(f.post_count().await, posts);
}

#[tokio::test]
async fn proxy_first_refusal_releases_both_records_and_admits_fresh_key() {
    let f = Fixture::new().await;
    mount_refusal(&f, SANDBOX_ROUTE, true).await;
    let (status, body) = proxy_create(&f, "original-key", UNCONFIRMED, true)
        .await
        .unwrap();
    assert_eq!(status, 503);
    assert_eq!(body, serde_json::from_str::<Value>(PROBLEM).unwrap());
    let row =
        f.db.collection::<AssistantCmaCreation>(COLLECTION_NAME)
            .find_one(doc! {"user_id": &f.owner})
            .await
            .unwrap()
            .unwrap();
    assert_absent(&f, &row).await;
    let audits =
        f.db.collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME);
    assert_eq!(
        audits
            .count_documents(doc! {"event_type":"cma_sandbox_creation_refused",
            "event_data.owner_id": &f.owner, "event_data.reservation_id": &row.sandbox_ref_id,
            "event_data.upstream_status":503})
            .await
            .unwrap(),
        1
    );
    assert_eq!(f.post_count().await, 1);
    next_sandbox(&f).await;
    assert_eq!(f.post_count().await, 2);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn request_only_marker_leaves_unmarked_agent_refusal_unknown() {
    let f = Fixture::new().await;
    mount_refusal(&f, "/api/v1/agents", false).await;
    let permit = permit_for(&f, "/api/v1/agents").await;
    let response = send(&f, &permit, true).await;
    assert!(!response.headers().contains_key("cma-create-attempt"));
    permit.observe_response(response).await.unwrap();
    assert_held(&f, permit.creation.as_ref().unwrap(), "unknown", 1).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn concurrent_dispatches_and_lost_first_response_keep_original_slot() {
    for lost_first in [false, true] {
        let f = Fixture::new().await;
        let route = "/api/v1/agents";
        mount_refusal(&f, route, true).await;
        let first = permit_for(&f, route).await;
        if lost_first {
            drop(send(&f, &first, false).await);
            let later = permit_for(&f, route).await;
            let response = send(&f, &later, false).await;
            later.observe_response(response).await.unwrap();
        } else {
            let other = permit_for(&f, route).await;
            let (one, two) = tokio::join!(send(&f, &first, false), send(&f, &other, false));
            first.observe_response(one).await.unwrap();
            other.observe_response(two).await.unwrap();
        }
        let row = first.creation.as_ref().unwrap();
        assert_held(&f, row, "unknown", 2).await;
        assert_eq!(f.saved(&row.id).await.revision, row.revision + 2);
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn changed_revision_and_known_receipt_survive_late_refusal() {
    for receipt in [false, true] {
        let f = Fixture::new().await;
        let route = "/api/v1/agents";
        mount_refusal(&f, route, true).await;
        let permit = permit_for(&f, route).await;
        let response = send(&f, &permit, false).await;
        let row = permit.creation.as_ref().unwrap();
        let change = if receipt {
            CreationChange::Receipt(CreationReceipt::Lifecycle("op_known".into()))
        } else {
            CreationChange::Checked
        };
        let before = change_creation(&f.db, row, change).await.unwrap();
        permit.observe_response(response).await.unwrap();
        assert_held(&f, row, &before.submission_state, 1).await;
        let after = f.saved(&row.id).await;
        assert_eq!(after.revision, before.revision);
        assert_eq!(after.operation_id.as_deref(), receipt.then_some("op_known"));
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn failed_journal_write_rolls_back_slot_release_and_audit() {
    crate::test_utils::init_test_audit_chain_hmac_key();
    let f = Fixture::new().await;
    mount_refusal(&f, SANDBOX_ROUTE, true).await;
    let permit = permit_for(&f, SANDBOX_ROUTE).await;
    let response = send(&f, &permit, false).await;
    f.db.run_command(doc! {"collMod":COLLECTION_NAME,
    "validator":{"submission_state":{"$ne":"confirmed_not_created"}}, "validationAction":"error"})
        .await
        .unwrap();
    assert!(permit.observe_response(response).await.is_err());
    let row = permit.creation.as_ref().unwrap();
    assert_held(&f, row, "unknown", 1).await;
    assert_eq!(f.saved(&row.id).await.revision, row.revision + 1);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn reservation_operation_receipt_fences_an_otherwise_matching_first_send() {
    let f = Fixture::new().await;
    let route = "/api/v1/agents";
    mount_refusal(&f, route, true).await;
    let permit = permit_for(&f, route).await;
    let response = send(&f, &permit, false).await;
    let row = permit.creation.as_ref().unwrap();
    let slots = f
        .db
        .collection::<AssistantCmaSandbox>(crate::models::assistant_cma_sandbox::COLLECTION_NAME);
    slots
        .update_one(
            doc! {"_id":&row.sandbox_ref_id},
            doc! {"$set":{"operation_id":"op_saved"}},
        )
        .await
        .unwrap();
    assert!(permit.observe_response(response).await.is_err());
    let slot = sandboxes::get_owned(&f.db, &f.owner, &row.sandbox_ref_id)
        .await
        .unwrap();
    assert_eq!(slot.operation_id.as_deref(), Some("op_saved"));
    assert_held(&f, row, "unknown", 1).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn agent_first_send_releases_with_original_or_covered_wire_key() {
    for covered in [false, true] {
        crate::test_utils::init_test_audit_chain_hmac_key();
        let mut f = Fixture::new().await;
        if covered {
            f.config.cma_creation_outcome_epoch = Some("e".repeat(32));
        }
        let route = "/api/v1/agents";
        let permit = permit_for(&f, route).await;
        let row = permit.creation.as_ref().unwrap();
        assert_eq!(row.covered_key.is_some(), covered);
        let key = row.covered_key.as_deref().unwrap_or(&row.idempotency_key);
        Mock::given(method("POST"))
            .and(path(route))
            .and(wiremock::matchers::header("idempotency-key", key))
            .respond_with(
                ResponseTemplate::new(503)
                    .insert_header("cma-create-attempt", "not-admitted-v1")
                    .insert_header("cache-control", "no-store")
                    .set_body_raw(PROBLEM, "application/problem+json"),
            )
            .mount(&f.server)
            .await;
        let response = send(&f, &permit, false).await;
        permit.observe_response(response).await.unwrap();
        assert_absent(&f, row).await;
        assert_eq!(f.post_count().await, 1);
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn chat_creation_returns_a_trusted_review_and_reuses_the_released_request() {
    for (route, covered) in [("/api/v1/agents", true), (SANDBOX_ROUTE, false)] {
        crate::test_utils::init_test_audit_chain_hmac_key();
        let mut f = Fixture::new().await;
        if covered {
            f.config.cma_creation_outcome_epoch = Some("e".repeat(32));
        }
        f.db.collection::<bson::Document>(crate::models::downstream_service::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&f.catalog.id},
                doc! {"$set":{"identity_include_principal":true}},
            )
            .await
            .unwrap();
        f.target.service.identity_include_principal = true;
        f.db.collection::<bson::Document>(crate::models::oauth_client::COLLECTION_NAME)
            .insert_one(doc!{"_id":"app","is_active":true,"caller_service_id":&f.catalog.id,"client_key_renewal_enabled":true}).await.unwrap();
        Mock::given(method("GET"))
            .and(path("/api/v1/account/quota"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({"sandbox_creation_services":["model","tools"]}),
                ),
            )
            .mount(&f.server)
            .await;
        let permit = permit_for(&f, route).await;
        let row = permit.creation.as_ref().unwrap();
        let mut problem = serde_json::json!({"login_url":"https://untrusted.test","detail":"private provider detail"});
        problem[if covered { "code" } else { "error" }] = "consent_required".into();
        Mock::given(method("POST"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(409).set_body_json(problem))
            .mount(&f.server)
            .await;
        let mut request = f.request(route, "original-key", UNCONFIRMED);
        permit.prepare_request(&mut request).await.unwrap();
        let response = reqwest::Client::new().execute(request).await.unwrap();
        let text = permit
            .observe_response(response)
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(!text.contains("untrusted.test") && !text.contains("private provider"));
        let answer: Value = serde_json::from_str(&text).unwrap();
        let link = answer["consent_url"].as_str().unwrap();
        assert_eq!(
            link,
            format!(
                "{}/oauth-consent?app=app&service=model&service=tools",
                f.config.frontend_url.trim_end_matches('/')
            )
        );
        assert!(answer["message"].as_str().unwrap().contains(link));
        assert_absent(&f, row).await;
        let retry = permit_for(&f, route).await;
        let next = retry.creation.as_ref().unwrap();
        assert_eq!(next.id, row.id);
        assert_eq!(next.covered_key, row.covered_key);
        assert_eq!(next.request_hash, row.request_hash);
        assert_eq!(next.submission_generation, row.submission_generation + 1);
        assert_eq!(next.submission_state, "pending");
        assert!(!next.credential_refusal);
        let mut request = f.request(route, "original-key", UNCONFIRMED);
        retry.prepare_request(&mut request).await.unwrap();
        f.db.drop().await.unwrap();
    }
}

#[test]
fn a_consent_response_with_a_receipt_cannot_release_a_creation() {
    for field in ["id", "operation_id", "agent_id", "sandbox_id"] {
        let mut problem = serde_json::json!({"code":"consent_required"});
        problem[field] = "receipt".into();
        assert!(!consent_required(409, &problem));
        assert!(
            creation_refusal(
                &creation(),
                409,
                &http::HeaderMap::new(),
                problem.to_string().as_bytes(),
                false
            )
            .is_none()
        );
    }
}
