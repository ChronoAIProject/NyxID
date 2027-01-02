use crate::services::{
    assistant_cma_reservation_recovery as recovery, assistant_cma_reservation_service as admin,
};
use mongodb::bson::Document;
use serde_json::json;
const PARENTS: &str = crate::models::assistant_cma_sandbox::COLLECTION_NAME;

async fn setup(route: &str, receipt: Option<CreationReceipt>) -> (Fixture, AssistantCmaCreation) {
    crate::test_utils::init_test_audit_chain_hmac_key();
    let f = Fixture::with_management(false).await;
    let body = br#"{"name":"Recovery fixture"}"#;
    let permit = f
        .admit(&f.target, route, "recovery-original-key", body)
        .await
        .unwrap();
    permit
        .before_send(&f.request(route, "recovery-original-key", body))
        .await
        .unwrap();
    let mut creation = f.saved(&permit.creation.as_ref().unwrap().id).await;
    if let Some(receipt) = receipt {
        creation = change_creation(&f.db, &creation, CreationChange::Receipt(receipt))
            .await
            .unwrap();
    }
    (f, creation)
}
async fn parent(f: &Fixture, c: &AssistantCmaCreation) -> AssistantCmaSandbox {
    sandboxes::get_owned(&f.db, &f.owner, &c.sandbox_ref_id)
        .await
        .unwrap()
}
fn state(f: &Fixture) -> crate::AppState {
    let mut state = crate::test_utils::test_app_state(f.db.clone());
    state.config = f.config.clone();
    state.jwt_keys = f.jwt.clone();
    state
}
async fn all_gets(f: &Fixture) {
    assert!(
        f.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.method == "GET")
    );
    assert_eq!(
        f.db.collection::<Document>(crate::models::usage_meter::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
}
async fn retiring(f: &Fixture, c: &AssistantCmaCreation) -> AssistantCmaSandbox {
    f.db.collection::<Document>(PARENTS).update_one(doc! {"_id":&c.sandbox_ref_id}, doc! {"$set":{
        "cma_sandbox_id":"sandbox_1","admission_state":"retiring","retire_requested_at":bson::DateTime::now()
    }}).await.unwrap();
    parent(f, c).await
}
async fn retired_response(f: &Fixture) {
    Mock::given(method("GET"))
        .and(path("/api/v1/sandboxes/sandbox_1"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"id":"sandbox_1","owner":f.owner,"status":"retired"})),
        )
        .mount(&f.server)
        .await;
}

#[tokio::test]
async fn cma_recovery_sweep_settles_submitted_lifecycle_without_owner_activity_or_feature() {
    let (f, c) = setup(
        "/api/v1/agents",
        Some(CreationReceipt::Lifecycle("op_1".into())),
    )
    .await;
    f.observations().await;
    recovery::sweep(&state(&f)).await.unwrap();
    let after = parent(&f, &c).await;
    assert_eq!(after.cma_sandbox_id.as_deref(), Some("sandbox_1"));
    assert_eq!(after.admission_state, SandboxAdmissionState::Associated);
    let saved = f.saved(&c.id).await;
    assert_eq!(saved.submission_state, "confirmed");
    assert!(saved.request_ciphertext.is_none());
    assert!(saved.request_context_version.is_none());
    assert_eq!(saved.cma_agent_id.as_deref(), Some("agent_1"));
    let count = f.server.received_requests().await.unwrap().len();
    recovery::sweep(&state(&f)).await.unwrap();
    assert_eq!(f.server.received_requests().await.unwrap().len(), count);
    assert_eq!(
        recovery::recover_one(&f.db, &f.gateway(), &after)
            .await
            .unwrap(),
        "unchanged"
    );
    all_gets(&f).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn cma_recovery_retirement_is_exact_atomic_audited_and_idempotent() {
    let (f, c) = setup(
        "/api/v1/sandboxes",
        Some(CreationReceipt::Sandbox("sandbox_1".into())),
    )
    .await;
    retiring(&f, &c).await;
    retired_response(&f).await;
    recovery::sweep(&state(&f)).await.unwrap();
    let after = parent(&f, &c).await;
    assert_eq!(after.admission_state, SandboxAdmissionState::Retired);
    assert!(!after.occupies_account_slot);
    assert!(after.request_ciphertext.is_none());
    assert!(f.saved(&c.id).await.request_ciphertext.is_none());
    assert_eq!(
        recovery::recover_one(&f.db, &f.gateway(), &after)
            .await
            .unwrap(),
        "unchanged"
    );
    let audits =
        f.db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
            .find(doc! {"event_type":"cma_sandbox_reservation_recovered"})
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
    assert_eq!(audits.len(), 1);
    assert!(audits[0].get("seq").is_some());
    assert!(!format!("{:?}", audits).contains("recovery-original-key"));
    all_gets(&f).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn cma_recovery_operation_status_never_proves_absence_or_replays() {
    for (status, reason) in [
        ("queued", "operation_in_progress_without_resource"),
        ("running", "operation_in_progress_without_resource"),
        ("waiting_for_connection", "operation_waiting_for_connection"),
        ("failed", "operation_failed_without_resource"),
        ("succeeded", "operation_without_resource"),
    ] {
        let (f, c) = setup(
            "/api/v1/agents",
            Some(CreationReceipt::Lifecycle("op_1".into())),
        )
        .await;
        Mock::given(method("GET")).and(path("/api/v1/agent-lifecycle/op_1")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"op_1","status":status,"agent_id":null,"error":"private provider details"}))).mount(&f.server).await;
        let before = parent(&f, &c).await;
        assert_eq!(
            recovery::recover_one(&f.db, &f.gateway(), &before)
                .await
                .unwrap(),
            reason
        );
        let actor = crate::services::audit_service::AuditActor {
            user_id: "admin".into(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        };
        let inspect = admin::inspect(&f.db, &f.gateway(), &before.id, &actor)
            .await
            .unwrap();
        assert!(
            matches!(inspect.outcome,admin::InspectionOutcome::Unknown{reason:actual} if actual==reason)
        );
        assert!(inspect.next_step.is_some());
        let after = parent(&f, &c).await;
        assert!(after.occupies_account_slot);
        assert!(after.cma_sandbox_id.is_none());
        assert!(f.saved(&c.id).await.request_ciphertext.is_some());
        all_gets(&f).await;
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn cma_signin_tracks_only_the_exact_credential_wait_across_recovery_reads() {
    let (f, c) = setup(
        "/api/v1/agents",
        Some(CreationReceipt::Lifecycle("op_1".into())),
    )
    .await;
    let waiting = json!({
        "id":"op_1", "status":"waiting_for_connection", "phase":"sandbox_ready",
        "connection":{"services":["other","cma-credentials"],"login_url":"https://untrusted.test"},
        "detail":"private provider details"
    });
    Mock::given(method("GET"))
        .and(path("/api/v1/agent-lifecycle/op_1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&waiting))
        .expect(1)
        .mount(&f.server)
        .await;
    let gateway = f.gateway();
    let list = sandboxes::list_live(&f.db, &gateway, &f.owner, None)
        .await
        .unwrap();
    let detail = sandboxes::detail_live(&f.db, &gateway, &f.owner, &c.sandbox_ref_id)
        .await
        .unwrap();
    for dto in [&list.sandboxes[0], &detail] {
        let value = json!(dto);
        assert_eq!(
            value["setup_requirement"],
            json!({
                "kind":"cma_credentials", "login_url":format!("{}/auth/login", f.server.uri())
            })
        );
        assert_eq!(value["cancel_creation_available"], false);
        assert_eq!(value["admission_state"], "creating");
        assert_eq!(value["status"], "unknown");
        for private in ["untrusted.test", "private provider details", "op_1"] {
            assert!(!value.to_string().contains(private));
        }
    }
    // The same accepted operation offers both paths on the original reservation.
    let apps =
        f.db.collection::<Document>(crate::models::oauth_client::COLLECTION_NAME);
    apps.insert_one(doc! {"_id":"app","is_active":true,"client_key_renewal_enabled":true,"caller_service_id":&c.cma_service_id})
        .await
        .unwrap();
    let held = parent(&f, &c).await;
    let saved = f.saved(&c.id).await;
    for dto in [
        sandboxes::owner_dto(&f.db, &held).await.unwrap(),
        sandboxes::dto_with_creation(&f.db, &held, &saved).await,
    ] {
        assert_eq!(
            json!(dto)["setup_requirement"],
            json!({"kind":"cma_consent","sandbox_id":held.id,"generation":held.generation,"login_url":format!("{}/auth/login",f.server.uri())})
        );
    }
    apps.delete_one(doc! {"_id":"app"}).await.unwrap();
    let observe = async |value: &Value| {
        record_creation_observation(&f.db, &gateway, &f.owner, &c.cma_service_id, "op_1", value)
            .await
    };
    assert!(
        observe(&json!({"id":"op_other","status":"failed"}))
            .await
            .is_err()
    );
    for (status, services) in [
        ("waiting_for_connection", json!(["other"])),
        ("waiting_for_connection", json!("cma-credentials")),
        ("succeeded", json!(["cma-credentials"])),
        ("failed", json!(["cma-credentials"])),
    ] {
        observe(&waiting).await.unwrap();
        observe(&json!({"id":"op_1","status":status,"connection":{"services":services}}))
            .await
            .unwrap();
        let dto = sandboxes::owner_dto(&f.db, &parent(&f, &c).await)
            .await
            .unwrap();
        assert!(json!(dto).get("setup_requirement").is_none());
        assert!(dto.occupies_account_slot);
    }
    observe(&waiting).await.unwrap();
    f.db.collection::<DownstreamService>(crate::models::downstream_service::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&c.cma_service_id},
            doc! {"$set":{"base_url":"https://moved.example"}},
        )
        .await
        .unwrap();
    let page = sandboxes::list(&f.db, &f.owner, None).await.unwrap();
    assert!(page.sandboxes[0].setup_requirement.is_none());
    all_gets(&f).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn cma_signin_pending_recovery_keeps_the_request_until_the_agent_is_ready() {
    let f = Fixture::new().await;
    let route = "/api/v1/agents";
    let body = br#"{"name":"Recovery fixture"}"#;
    let permit = f.admit(&f.target, route, "original", body).await.unwrap();
    permit
        .before_send(&f.request(route, "original", body))
        .await
        .unwrap();
    let c = change_creation(
        &f.db,
        permit.creation.as_ref().unwrap(),
        CreationChange::Receipt(CreationReceipt::Lifecycle("op_1".into())),
    )
    .await
    .unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/agent-lifecycle/op_1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":"op_1","status":"waiting_for_connection",
            "connection":{"services":["cma-credentials"]}
        })))
        .up_to_n_times(1)
        .mount(&f.server)
        .await;
    let gateway = f.gateway();
    let recover = || {
        recover_creation(
            &f.db,
            &f.keys,
            &gateway,
            &f.owner,
            &c.sandbox_ref_id,
            c.sandbox_generation,
        )
    };
    let pending = recover().await.unwrap();
    assert!(pending.pending);
    assert_eq!(
        json!(pending.sandbox)["setup_requirement"]["login_url"],
        format!("{}/auth/login", f.server.uri())
    );
    assert!(f.saved(&c.id).await.request_ciphertext.is_some());
    f.observations().await;
    let ready = recover().await.unwrap();
    assert!(!ready.pending);
    assert!(json!(ready.sandbox).get("setup_requirement").is_none());
    assert_eq!(ready.sandbox.cma_sandbox_id.as_deref(), Some("sandbox_1"));
    all_gets(&f).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn cma_signin_covered_recovery_keeps_existing_cancellation_eligibility() {
    let (f, c) = covered_setup("/api/v1/agents", None).await;
    let op = "1".repeat(32);
    let c = change_creation(
        &f.db,
        &c,
        CreationChange::Receipt(CreationReceipt::Lifecycle(op.clone())),
    )
    .await
    .unwrap();
    let gateway = f.gateway();
    record_creation_observation(&f.db, &gateway, &f.owner, &c.cma_service_id, &op,
        &json!({"id":op, "status":"waiting_for_connection", "connection":{"services":["cma-credentials"]}}))
        .await.unwrap();
    covered_reply(&f, &c, json!({"kind":"in_progress","operation_id":op})).await;
    let result = recover_creation(
        &f.db,
        &f.keys,
        &gateway,
        &f.owner,
        &c.sandbox_ref_id,
        c.sandbox_generation,
    )
    .await
    .unwrap();
    assert!(result.pending);
    assert_cancellation_availability(&result.sandbox, &c, true);
    assert_eq!(
        json!(result.sandbox)["setup_requirement"]["login_url"],
        format!("{}/auth/login", f.server.uri())
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn cma_recovery_no_receipt_and_external_rows_are_unchanged() {
    let (f, c) = setup("/api/v1/sandboxes", None).await;
    let before = parent(&f, &c).await;
    assert_eq!(
        recovery::recover_one(&f.db, &f.gateway(), &before)
            .await
            .unwrap(),
        "unchanged"
    );
    let mut external = before.clone();
    external.source = "discovered".into();
    assert_eq!(
        recovery::recover_one(&f.db, &f.gateway(), &external)
            .await
            .unwrap(),
        "unchanged"
    );
    assert!(f.server.received_requests().await.unwrap().is_empty());
    assert_eq!(
        bson::to_document(&parent(&f, &c).await).unwrap(),
        bson::to_document(&before).unwrap()
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn cma_recovery_unavailable_missing_or_live_retirement_keeps_slot() {
    for status in [404, 503, 200] {
        let (f, c) = setup(
            "/api/v1/sandboxes",
            Some(CreationReceipt::Sandbox("sandbox_1".into())),
        )
        .await;
        let before = retiring(&f, &c).await;
        Mock::given(method("GET"))
            .and(path("/api/v1/sandboxes/sandbox_1"))
            .respond_with(
                ResponseTemplate::new(status)
                    .set_body_json(json!({"id":"sandbox_1","owner":f.owner,"status":"ready"})),
            )
            .mount(&f.server)
            .await;
        let result = recovery::recover_one(&f.db, &f.gateway(), &before).await;
        if status == 200 {
            assert_eq!(result.unwrap(), "retirement_not_confirmed");
        } else {
            assert!(result.is_err());
        }
        assert_eq!(
            bson::to_document(&parent(&f, &c).await).unwrap(),
            bson::to_document(&before).unwrap()
        );
        all_gets(&f).await;
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn cma_recovery_retirement_fences_parent_generation_revision_creation_and_erasure() {
    for kind in [
        "generation",
        "parent_version",
        "creation_revision",
        "erasure",
    ] {
        let (f, c) = setup(
            "/api/v1/sandboxes",
            Some(CreationReceipt::Sandbox("sandbox_1".into())),
        )
        .await;
        let captured = retiring(&f, &c).await;
        retired_response(&f).await;
        let remote = f
            .gateway()
            .get_sandbox_authority(&f.owner, "sandbox_1")
            .await
            .unwrap();
        match kind {
            "generation" => {
                f.db.collection::<Document>(PARENTS)
                    .update_one(
                        doc! {"_id":&captured.id},
                        doc! {"$inc":{"generation":1_i64}},
                    )
                    .await
                    .unwrap();
            }
            "parent_version" => {
                f.db.collection::<Document>(PARENTS)
                    .update_one(
                        doc! {"_id":&captured.id},
                        doc! {"$inc":{"agent_reference_version":1_i64}},
                    )
                    .await
                    .unwrap();
            }
            "creation_revision" => {
                f.db.collection::<Document>(COLLECTION_NAME)
                    .update_one(doc! {"_id":&c.id}, doc! {"$inc":{"revision":1_i64}})
                    .await
                    .unwrap();
            }
            _ => {
                f.db.collection::<Document>(crate::services::erasure_admission::COLLECTION)
                    .update_one(
                        doc! {"_id":&f.owner},
                        doc! {"$set":{"erasure_accepted":true}},
                    )
                    .upsert(true)
                    .await
                    .unwrap();
            }
        }
        assert!(
            reservation_admin::commit_recovery(
                &f.db,
                &captured,
                Some(&c),
                reservation_admin::Change::ConfirmRetirement(remote),
                json!({})
            )
            .await
            .is_err()
        );
        assert!(parent(&f, &c).await.occupies_account_slot);
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn cma_recovery_admin_can_confirm_exact_retirement_including_legacy_bound_row() {
    for legacy in [false, true] {
        let (f, c) = setup(
            "/api/v1/sandboxes",
            Some(CreationReceipt::Sandbox("sandbox_1".into())),
        )
        .await;
        let before = retiring(&f, &c).await;
        if legacy {
            f.db.collection::<Document>(COLLECTION_NAME)
                .delete_one(doc! {"_id":&c.id})
                .await
                .unwrap();
        }
        retired_response(&f).await;
        let actor = crate::services::audit_service::AuditActor {
            user_id: "admin".into(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        };
        let inspect = admin::inspect(&f.db, &f.gateway(), &before.id, &actor)
            .await
            .unwrap();
        assert!(
            parent(&f, &c).await.occupies_account_slot,
            "inspection is audit-only"
        );
        let req = admin::ResolveRequest {
            generation: inspect.reservation.generation,
            revision: inspect.reservation.revision,
            creation_revision: inspect.reservation.creation_revision,
            action: admin::ResolveAction::ConfirmRetirement,
            remote_sandbox_id: Some("sandbox_1".into()),
        };
        let after = admin::resolve(&f.db, &f.gateway(), &before.id, &req, &actor)
            .await
            .unwrap();
        assert!(!after.occupies_account_slot);
        assert_eq!(after.admission_state, SandboxAdmissionState::Retired);
        assert!(
            admin::resolve(&f.db, &f.gateway(), &before.id, &req, &actor)
                .await
                .is_err()
        );
        all_gets(&f).await;
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn cma_recovery_sweep_is_fair_resumable_leased_and_diagnostics_are_bounded() {
    use crate::services::coordination_service::{LeaseStore, cluster_lease_runtime};
    let (f, c) = setup(
        "/api/v1/agents",
        Some(CreationReceipt::Lifecycle("op_1".into())),
    )
    .await;
    f.observations().await;
    let original = parent(&f, &c).await;
    // First full page has valid legacy rows with unavailable owners. None can
    // block the receipt on the next page, including after a new app instance.
    for i in 0..16 {
        let mut broken = original.clone();
        broken.id = format!("00000000-0000-0000-0000-{i:012}");
        broken.user_id = format!("absent-owner-{i}");
        broken.cma_sandbox_id = Some("legacy_sandbox".into());
        broken.retire_requested_at = Some(Utc::now());
        broken.admission_state = SandboxAdmissionState::Retiring;
        f.db.collection::<AssistantCmaSandbox>(PARENTS)
            .insert_one(broken)
            .await
            .unwrap();
    }
    let db = &f.db;
    let token = cluster_lease_runtime()
        .acquire(db, "assistant:cma-reservation-recovery")
        .await
        .unwrap()
        .unwrap();
    recovery::sweep(&state(&f)).await.unwrap();
    assert!(f.server.received_requests().await.unwrap().is_empty());
    LeaseStore::release(db, &token).await.unwrap();
    recovery::sweep(&state(&f)).await.unwrap();
    assert_eq!(f.saved(&c.id).await.submission_state, "submitted");
    recovery::sweep(&state(&f)).await.unwrap();
    assert_eq!(f.saved(&c.id).await.submission_state, "confirmed");
    let audits = db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME);
    assert_eq!(
        audits
            .count_documents(doc! {"event_type":"cma_sandbox_reservation_recovery_deferred"})
            .await
            .unwrap(),
        16
    );
    // Start another complete pass; unchanged failures produce no audit flood.
    db.collection::<Document>(crate::models::coordination::LEASE_COLLECTION_NAME)
        .update_one(
            doc! {"_id":"assistant:cma-reservation-recovery"},
            doc! {"$unset":{"checkpoint":""}},
        )
        .await
        .unwrap();
    recovery::sweep(&state(&f)).await.unwrap();
    assert_eq!(
        audits
            .count_documents(doc! {"event_type":"cma_sandbox_reservation_recovery_deferred"})
            .await
            .unwrap(),
        16
    );
    all_gets(&f).await;
    db.drop().await.unwrap();
}

#[tokio::test]
async fn cma_recovery_receipts_reject_changed_deployment_generation_and_foreign_owner() {
    for kind in ["deployment", "generation", "foreign_owner"] {
        let (f, c) = setup(
            "/api/v1/agents",
            Some(CreationReceipt::Lifecycle("op_1".into())),
        )
        .await;
        f.observations().await;
        let before = parent(&f, &c).await;
        match kind {
            "deployment" => {
                f.db.collection::<DownstreamService>(
                    crate::models::downstream_service::COLLECTION_NAME,
                )
                .update_one(
                    doc! {"_id":&f.catalog.id},
                    doc! {"$set":{"base_url":"https://invalid.example"}},
                )
                .await
                .unwrap();
            }
            "generation" => {
                f.db.collection::<Document>(PARENTS)
                    .update_one(
                        doc! {"_id":&c.sandbox_ref_id},
                        doc! {"$inc":{"generation":1_i64}},
                    )
                    .await
                    .unwrap();
            }
            _ => {
                Mock::given(method("GET")).and(path("/api/v1/agents/agent_1")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"agent_1","owner":"someone-else","sandbox_id":"sandbox_1","status":"ready"}))).with_priority(1).mount(&f.server).await;
            }
        }
        assert!(
            recovery::recover_one(&f.db, &f.gateway(), &before)
                .await
                .is_err()
        );
        let after = parent(&f, &c).await;
        assert!(after.occupies_account_slot);
        assert!(after.cma_sandbox_id.is_none());
        assert_eq!(f.saved(&c.id).await.submission_state, "submitted");
        all_gets(&f).await;
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn cma_recovery_saved_sandbox_and_agent_receipts_complete_without_replay() {
    for receipt in [
        CreationReceipt::Sandbox("sandbox_1".into()),
        CreationReceipt::Agent("agent_1".into()),
    ] {
        let route = if matches!(receipt, CreationReceipt::Sandbox(_)) {
            "/api/v1/sandboxes"
        } else {
            "/api/v1/agents"
        };
        let (f, c) = setup(route, Some(receipt)).await;
        f.observations().await;
        assert_eq!(
            recovery::recover_one(&f.db, &f.gateway(), &parent(&f, &c).await)
                .await
                .unwrap(),
            "creation_confirmed"
        );
        assert_eq!(f.saved(&c.id).await.submission_state, "confirmed");
        assert!(parent(&f, &c).await.occupies_account_slot);
        all_gets(&f).await;
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn cma_recovery_admin_retirement_refuses_live_unknown_and_mismatched_resource() {
    for status in [200, 404, 503] {
        let (f, c) = setup(
            "/api/v1/sandboxes",
            Some(CreationReceipt::Sandbox("sandbox_1".into())),
        )
        .await;
        let before = retiring(&f, &c).await;
        Mock::given(method("GET"))
            .and(path("/api/v1/sandboxes/sandbox_1"))
            .respond_with(
                ResponseTemplate::new(status)
                    .set_body_json(json!({"id":"sandbox_1","owner":f.owner,"status":"ready"})),
            )
            .mount(&f.server)
            .await;
        let actor = crate::services::audit_service::AuditActor {
            user_id: "admin".into(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        };
        let mut request = admin::ResolveRequest {
            generation: before.generation,
            revision: before.agent_reference_version,
            creation_revision: Some(c.revision),
            action: admin::ResolveAction::ConfirmRetirement,
            remote_sandbox_id: Some("sandbox_1".into()),
        };
        request.remote_sandbox_id = Some("different_sandbox".into());
        assert!(
            admin::resolve(&f.db, &f.gateway(), &before.id, &request, &actor)
                .await
                .is_err()
        );
        request.remote_sandbox_id = Some("sandbox_1".into());
        assert!(
            admin::resolve(&f.db, &f.gateway(), &before.id, &request, &actor)
                .await
                .is_err()
        );
        assert!(parent(&f, &c).await.occupies_account_slot);
        all_gets(&f).await;
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn cma_recovery_sweep_timeout_preserves_receipt_and_advances_cursor() {
    let (f, c) = setup(
        "/api/v1/agents",
        Some(CreationReceipt::Lifecycle("op_1".into())),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/agent-lifecycle/op_1"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(20))
                .set_body_json(json!({"id":"op_1","status":"running"})),
        )
        .mount(&f.server)
        .await;
    recovery::sweep(&state(&f)).await.unwrap();
    assert!(parent(&f, &c).await.occupies_account_slot);
    assert!(f.saved(&c.id).await.request_ciphertext.is_some());
    let audit =
        f.db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
            .find_one(doc! {"event_type":"cma_sandbox_reservation_recovery_deferred"})
            .await
            .unwrap()
            .unwrap();
    assert!(format!("{audit:?}").contains("observation_timeout"));
    let count = f.server.received_requests().await.unwrap().len();
    recovery::sweep(&state(&f)).await.unwrap();
    assert_eq!(
        f.server.received_requests().await.unwrap().len(),
        count,
        "cursor completed pass and rests, instead of hammering slow owner"
    );
    all_gets(&f).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn cma_recovery_associated_parent_still_finishes_submitted_agent_journal() {
    let (f, c) = setup(
        "/api/v1/agents",
        Some(CreationReceipt::Lifecycle("op_1".into())),
    )
    .await;
    f.observations().await;
    let before = parent(&f, &c).await;
    let actor = crate::services::audit_service::AuditActor {
        user_id: "admin".into(),
        ip_address: None,
        user_agent: None,
        api_key_id: None,
        api_key_name: None,
    };
    let inspected = admin::inspect(&f.db, &f.gateway(), &before.id, &actor)
        .await
        .unwrap();
    let request = admin::ResolveRequest {
        generation: inspected.reservation.generation,
        revision: inspected.reservation.revision,
        creation_revision: inspected.reservation.creation_revision,
        action: admin::ResolveAction::Associate,
        remote_sandbox_id: Some("sandbox_1".into()),
    };
    let associated = admin::resolve(&f.db, &f.gateway(), &before.id, &request, &actor)
        .await
        .unwrap();
    assert_eq!(associated.holding, "live_sandbox");
    assert_eq!(
        associated.admission_state,
        SandboxAdmissionState::Associated
    );
    assert_eq!(f.saved(&c.id).await.submission_state, "submitted");
    assert!(f.saved(&c.id).await.request_ciphertext.is_some());
    recovery::sweep(&state(&f)).await.unwrap();
    let saved = f.saved(&c.id).await;
    assert_eq!(saved.submission_state, "confirmed");
    assert_eq!(saved.cma_agent_id.as_deref(), Some("agent_1"));
    assert!(saved.request_ciphertext.is_none());
    assert!(parent(&f, &c).await.occupies_account_slot);
    all_gets(&f).await;
    f.db.drop().await.unwrap();
}

const COVERED_BODY: &[u8] = br#"{"name":"Covered fixture"}"#;
const COVERED_OWNER_KEY: &str = "covered-owner-key";
const SANDBOX_CREATE: &str = "/api/v1/sandboxes";
const OUTCOME_LOOKUP: &str = "/api/v1/sandbox-creation-outcomes/lookup";

async fn covered_setup(
    route: &str,
    create_reply: Option<ResponseTemplate>,
) -> (Fixture, AssistantCmaCreation) {
    use wiremock::matchers::{body_bytes, header};

    crate::test_utils::init_test_audit_chain_hmac_key();
    let mut f = Fixture::with_management(true).await;
    f.config.cma_creation_outcome_epoch = Some("e".repeat(32));
    let permit = f
        .admit(&f.target, route, COVERED_OWNER_KEY, COVERED_BODY)
        .await
        .unwrap();
    let mut request = f.request(route, COVERED_OWNER_KEY, COVERED_BODY);
    let creation = permit.creation.as_ref().unwrap();
    let upstream = creation.covered_key.as_deref().unwrap();
    assert_ne!(upstream, creation.idempotency_key);
    permit.prepare_request(&mut request).await.unwrap();
    assert_eq!(request.headers()["idempotency-key"], upstream);
    if let Some(reply) = create_reply {
        Mock::given(method("POST"))
            .and(path(route))
            .and(header("idempotency-key", upstream))
            .and(body_bytes(COVERED_BODY))
            .respond_with(reply)
            .expect(1)
            .mount(&f.server)
            .await;
        // The client receives no usable reply and NyxID never observes a receipt.
        drop(reqwest::Client::new().execute(request).await.unwrap());
    }
    let saved = f.saved(&creation.id).await;
    assert_eq!(saved.submission_state, "unknown");
    (f, saved)
}
fn never_received(f: &Fixture, c: &AssistantCmaCreation) -> Value {
    creation_outcome::fixture_never_received(
        c,
        &creation_outcome::fixture_deployment(c, &f.catalog),
    )
}
async fn covered_reply(f: &Fixture, c: &AssistantCmaCreation, result: Value) {
    let deployment = creation_outcome::fixture_deployment(c, &f.catalog);
    Mock::given(method("POST"))
        .and(path(OUTCOME_LOOKUP))
        .and(wiremock::matchers::body_partial_json(json!({
            "version": 1,
            "deployment": deployment,
            "method": "POST",
            "path": c.path,
            "idempotency_key": c.covered_key,
            "fingerprint": {"algorithm": "nyxid-wire-v1", "digest": c.request_hash}
        })))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(creation_outcome::fixture_response(
                c,
                &deployment,
                result,
            )),
        )
        .mount(&f.server)
        .await;
}
fn absence(operation: Option<&str>, code: &str) -> Value {
    json!({"kind":"refused","code":code,"operation_id":operation,"proof_id":"a".repeat(64)})
}

fn assert_cancellation_availability(
    dto: &sandboxes::SandboxDto,
    creation: &AssistantCmaCreation,
    expected: bool,
) {
    assert_eq!(dto.cancel_creation_available, expected);
    let value = serde_json::to_value(dto).unwrap();
    assert!(value.get("covered_key").is_none());
    assert!(
        !value
            .to_string()
            .contains(creation.covered_key.as_deref().unwrap())
    );
}

#[tokio::test]
async fn covered_cancellation_dto_requires_the_exact_unassociated_creation() {
    let (f, creation) = covered_setup("/api/v1/agents", None).await;
    let original = parent(&f, &creation).await;
    for case in [
        "pending",
        "unknown",
        "uncovered",
        "direct_sandbox",
        "associated",
        "creation_sandbox",
        "creation_agent",
        "confirmed",
        "confirmed_not_created",
        "retiring",
        "retired",
        "released",
        "no_key",
        "wrong_owner",
        "wrong_service",
        "wrong_parent",
        "wrong_generation",
        "wrong_key",
        "not_a_creation",
        "missing",
    ] {
        let mut parent_doc = bson::to_document(&original).unwrap();
        let mut creation_doc = bson::to_document(&creation).unwrap();
        match case {
            "pending" => {
                parent_doc.insert("admission_state", "creating");
            }
            "unknown" => {
                parent_doc.insert("admission_state", "unknown");
            }
            "uncovered" => {
                creation_doc.remove("covered_key");
            }
            "direct_sandbox" => {
                creation_doc.insert("path", SANDBOX_CREATE);
            }
            "associated" => {
                parent_doc.insert("cma_sandbox_id", "sandbox_1");
            }
            "creation_sandbox" => {
                creation_doc.insert("cma_sandbox_id", "sandbox_1");
            }
            "creation_agent" => {
                creation_doc.insert("cma_agent_id", "agent_1");
            }
            "confirmed" | "confirmed_not_created" => {
                creation_doc.insert("submission_state", case);
            }
            "retiring" | "retired" => {
                parent_doc.insert("admission_state", case);
            }
            "released" => {
                parent_doc.insert("occupies_account_slot", false);
            }
            "no_key" => {
                parent_doc.insert("idempotency_key", bson::Bson::Null);
            }
            "wrong_owner" => {
                creation_doc.insert("user_id", "other-owner");
            }
            "wrong_service" => {
                creation_doc.insert("cma_service_id", "other-service");
            }
            "wrong_parent" => {
                creation_doc.insert("sandbox_ref_id", "other-parent");
            }
            "wrong_generation" => {
                creation_doc.insert("sandbox_generation", original.generation + 1);
            }
            "wrong_key" => {
                creation_doc.insert("idempotency_key", "other-key");
            }
            "not_a_creation" => {
                creation_doc.insert("creates_sandbox", false);
            }
            "missing" => {}
            _ => unreachable!(),
        }
        f.db.collection::<Document>(PARENTS)
            .replace_one(doc! {"_id": &original.id}, parent_doc)
            .await
            .unwrap();
        if case == "missing" {
            f.db.collection::<Document>(COLLECTION_NAME)
                .delete_one(doc! {"_id": &creation.id})
                .await
                .unwrap();
        } else {
            f.db.collection::<Document>(COLLECTION_NAME)
                .replace_one(doc! {"_id": &creation.id}, creation_doc)
                .upsert(true)
                .await
                .unwrap();
        }
        let expected = matches!(case, "pending" | "unknown");
        let page = sandboxes::list(&f.db, &f.owner, None).await.unwrap();
        assert_eq!(page.sandboxes.len(), 1, "{case}");
        assert_eq!(
            page.sandboxes[0].cancel_creation_available, expected,
            "{case}"
        );
        assert_cancellation_availability(&page.sandboxes[0], &creation, expected);
        let current_parent = parent(&f, &creation).await;
        let dto = sandboxes::owner_dto(&f.db, &current_parent).await.unwrap();
        assert_cancellation_availability(&dto, &creation, expected);
        if let Some(current) =
            f.db.collection::<AssistantCmaCreation>(COLLECTION_NAME)
                .find_one(doc! {"_id": &creation.id})
                .await
                .unwrap()
        {
            assert_cancellation_availability(
                &sandboxes::dto_with_creation(&f.db, &current_parent, &current).await,
                &creation,
                expected,
            );
        }
    }
    assert!(f.server.received_requests().await.unwrap().is_empty());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn covered_cancellation_list_batches_conflicting_slot_candidates() {
    use mongodb::event::{EventHandler, command::CommandEvent};
    use std::sync::{Arc, Mutex};
    let commands = Arc::new(Mutex::new(Vec::<Document>::new()));
    let seen = commands.clone();
    let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
        "cma_cancel_dto_batch",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event
                && event.command.get_str("find") == Ok(COLLECTION_NAME)
            {
                seen.lock().unwrap().push(event.command);
            }
        }),
    )
    .await;
    let (f, creation) = covered_setup("/api/v1/agents", None).await;
    let original = parent(&f, &creation).await;
    // Legacy conflicts can precede the unique slot index. Each page still needs one lookup.
    for index in 0..3 {
        let mut row = original.clone();
        row.id = uuid::Uuid::new_v4().to_string();
        row.idempotency_key = Some(format!("original-{index}"));
        let mut c = creation.clone();
        c.id = uuid::Uuid::new_v4().to_string();
        c.sandbox_ref_id = row.id.clone();
        c.idempotency_key = row.idempotency_key.clone().unwrap();
        if index == 2 {
            c.covered_key = None;
        }
        db.collection::<AssistantCmaSandbox>(PARENTS)
            .insert_one(&row)
            .await
            .unwrap();
        db.collection::<AssistantCmaCreation>(COLLECTION_NAME)
            .insert_one(&c)
            .await
            .unwrap();
    }
    commands.lock().unwrap().clear();
    let page = sandboxes::list(&db, &f.owner, None).await.unwrap();
    assert_eq!(page.sandboxes.len(), 3);
    assert_eq!(
        page.sandboxes
            .iter()
            .filter(|s| s.cancel_creation_available)
            .count(),
        2
    );
    assert!(page.conflict);
    let queries = commands.lock().unwrap().clone();
    assert_eq!(queries.len(), 1);
    assert_eq!(
        queries[0].get_document("projection").unwrap(),
        &doc! {
            "_id": 0, "sandbox_ref_id": 1, "operation_id": 1, "deployment_fingerprint": 1,
            "waiting_for_cma_credentials": 1, "cancellable":{"$eq":[{"$type":"$covered_key"},"string"]},
        }
    );
    for dto in &page.sandboxes {
        assert_cancellation_availability(dto, &creation, dto.cancel_creation_available);
    }
    db.drop().await.unwrap();
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn covered_cancellation_detail_keeps_eligibility_when_observation_is_unavailable() {
    let (f, creation) = covered_setup("/api/v1/agents", None).await;
    let held = parent(&f, &creation).await;
    f.db.collection::<DownstreamService>(crate::models::downstream_service::COLLECTION_NAME)
        .delete_one(doc! {"_id": &f.catalog.id})
        .await
        .unwrap();
    let dto = sandboxes::detail_live(&f.db, &f.gateway(), &f.owner, &held.id)
        .await
        .unwrap();
    assert_eq!(dto.observation_state, SandboxObservationState::Unknown);
    assert_cancellation_availability(&dto, &creation, true);
    f.db.drop().await.unwrap();
}

async fn change_catalog(f: &Fixture, values: Document) {
    let changed =
        f.db.collection::<Document>(crate::models::downstream_service::COLLECTION_NAME)
            .update_one(doc! {"_id": &f.catalog.id}, doc! {"$set": values})
            .await
            .unwrap();
    assert_eq!(changed.modified_count, 1);
}

#[tokio::test]
async fn covered_outcome_survives_an_identity_change_but_not_a_new_address() {
    // A key made for the complete fingerprint keeps the complete comparison.
    for by_fingerprint in [false, true] {
        let (f, mut c) = covered_setup(SANDBOX_CREATE, Some(ResponseTemplate::new(503))).await;
        if by_fingerprint {
            let key = creation_outcome::new_key(
                &"e".repeat(32),
                &c.user_id,
                &c.deployment_fingerprint,
                &c.path,
                &c.request_hash,
            )
            .unwrap();
            f.db.collection::<AssistantCmaCreation>(COLLECTION_NAME)
                .update_one(doc! {"_id": &c.id}, doc! {"$set": {"covered_key": key}})
                .await
                .unwrap();
            c = f.saved(&c.id).await;
        }
        let deployment = creation_outcome::fixture_deployment(&c, &f.catalog);
        assert_eq!(deployment == c.deployment_fingerprint, by_fingerprint);
        let before = parent(&f, &c).await;
        let elsewhere = wiremock::MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&elsewhere)
            .await;
        change_catalog(&f, doc! {"base_url": elsewhere.uri()}).await;
        assert!(
            recovery::recover_one(&f.db, &f.gateway(), &before)
                .await
                .is_err()
        );
        assert!(parent(&f, &c).await.occupies_account_slot);
        elsewhere.verify().await;

        change_catalog(
            &f,
            doc! {"base_url": &f.catalog.base_url, "identity_include_email": true},
        )
        .await;
        covered_reply(&f, &c, json!({"kind":"in_progress"})).await;
        let command = recover_creation(
            &f.db,
            &f.keys,
            &f.gateway(),
            &f.owner,
            &before.id,
            before.generation,
        )
        .await;
        assert_eq!(command.is_ok(), !by_fingerprint);
        f.server.reset().await;
        covered_reply(&f, &c, never_received(&f, &c)).await;
        let recovered = recovery::recover_one(&f.db, &f.gateway(), &before).await;
        if by_fingerprint {
            assert!(recovered.is_err());
        } else {
            assert_eq!(recovered.unwrap(), "creation_confirmed_not_created");
        }
        assert_eq!(parent(&f, &c).await.occupies_account_slot, by_fingerprint);
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn covered_agent_settles_after_an_identity_change_but_cannot_be_cancelled() {
    let op = "a".repeat(32);
    let (f, c) = covered_setup("/api/v1/agents", Some(ResponseTemplate::new(503))).await;
    let before = parent(&f, &c).await;
    change_catalog(&f, doc! {"identity_include_email": true}).await;
    covered_reply(&f, &c, json!({"kind":"in_progress","operation_id":op})).await;
    assert_eq!(
        recovery::recover_one(&f.db, &f.gateway(), &before)
            .await
            .unwrap(),
        "creation_in_progress"
    );
    let cancel = format!("/api/v1/agent-lifecycle/{op}/cancel");
    assert!(
        reservation_admin::cancel_covered(
            &f.db,
            &f.gateway(),
            &f.owner,
            &before.id,
            before.generation
        )
        .await
        .is_err()
    );
    assert!(
        f.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|request| request.url.path() != cancel)
    );

    f.server.reset().await;
    covered_reply(
        &f,
        &c,
        json!({"kind":"created","sandbox_id":"sandbox_1","operation_id":op,"proof_id":"b".repeat(64)}),
    )
    .await;
    for (at, body) in [
        (
            "/api/v1/sandboxes/sandbox_1".to_string(),
            json!({"id":"sandbox_1","owner":f.owner,"status":"active"}),
        ),
        (
            format!("/api/v1/agent-lifecycle/{op}"),
            json!({"id":op,"status":"completed","agent_id":"agent_1"}),
        ),
        (
            "/api/v1/agents/agent_1".to_string(),
            json!({"id":"agent_1","owner":f.owner,"sandbox_id":"sandbox_1","status":"ready"}),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&f.server)
            .await;
    }
    for _ in 0..2 {
        let row = parent(&f, &c).await;
        assert_eq!(
            recovery::recover_one(&f.db, &f.gateway(), &row)
                .await
                .unwrap(),
            "creation_confirmed"
        );
    }
    let saved = f.saved(&c.id).await;
    assert_eq!(saved.submission_state, "confirmed");
    assert_eq!(saved.cma_agent_id.as_deref(), Some("agent_1"));
    assert!(saved.request_ciphertext.is_none());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn covered_creation_lost_before_allocation_releases_only_on_never_received() {
    let (f, c) = covered_setup(SANDBOX_CREATE, Some(ResponseTemplate::new(503))).await;
    let before = parent(&f, &c).await;
    covered_reply(
        &f,
        &c,
        json!({"kind":"unknown","reason":"recovery_required"}),
    )
    .await;
    assert_eq!(
        recovery::recover_one(&f.db, &f.gateway(), &before)
            .await
            .unwrap(),
        "creation_outcome_unknown"
    );
    f.assert_single_intent().await;
    f.server.reset().await;
    covered_reply(&f, &c, never_received(&f, &c)).await;
    assert_eq!(
        recovery::recover_one(&f.db, &f.gateway(), &before)
            .await
            .unwrap(),
        "creation_confirmed_not_created"
    );
    let after = parent(&f, &c).await;
    assert!(!after.occupies_account_slot);
    let saved = f.saved(&c.id).await;
    assert_eq!(saved.submission_state, "confirmed_not_created");
    assert_eq!(saved.covered_key, c.covered_key);
    assert!(saved.request_ciphertext.is_none() && after.request_ciphertext.is_none());
    let actor = crate::services::audit_service::AuditActor {
        user_id: f.owner.clone(),
        ip_address: None,
        user_agent: None,
        api_key_id: None,
        api_key_name: None,
    };
    let inspection = admin::inspect(&f.db, &f.gateway(), &before.id, &actor)
        .await
        .unwrap();
    assert!(matches!(
        inspection.outcome,
        admin::InspectionOutcome::ProvenAbsent {
            evidence: "covered_creation_outcome"
        }
    ));
    assert!(
        f.admit(
            &f.target,
            "/api/v1/sandboxes",
            "covered-owner-key",
            br#"{"name":"Covered fixture"}"#
        )
        .await
        .is_err()
    );
    assert!(
        f.admit(
            &f.target,
            "/api/v1/sandboxes",
            "fresh-owner-key",
            br#"{"name":"Fresh fixture"}"#
        )
        .await
        .is_ok()
    );
    assert_eq!(
        f.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.url.path() == SANDBOX_CREATE)
            .count(),
        0
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn covered_cancellation_waits_for_terminal_evidence_and_replays_idempotently() {
    let op = "1".repeat(32);
    let (f, c) = covered_setup("/api/v1/agents", None).await;
    let before = parent(&f, &c).await;
    assert!(c.operation_id.is_none());
    let detail = sandboxes::detail_live(&f.db, &f.gateway(), &f.owner, &before.id)
        .await
        .unwrap();
    assert_cancellation_availability(&detail, &c, true);
    let renamed =
        sandboxes::update_label(&f.db, &f.owner, &before.id, before.generation, "Renamed")
            .await
            .unwrap();
    assert_cancellation_availability(&renamed, &c, true);
    covered_reply(
        &f,
        &c,
        json!({"kind":"unknown","reason":"recovery_required"}),
    )
    .await;
    let recovered = recover_creation(
        &f.db,
        &f.keys,
        &f.gateway(),
        &f.owner,
        &before.id,
        before.generation,
    )
    .await
    .unwrap();
    assert!(recovered.pending);
    assert_cancellation_availability(&recovered.sandbox, &c, true);
    f.server.reset().await;
    covered_reply(&f, &c, json!({"kind":"in_progress"})).await;
    assert_eq!(
        recovery::recover_one(&f.db, &f.gateway(), &before)
            .await
            .unwrap(),
        "creation_in_progress"
    );
    assert!(parent(&f, &c).await.occupies_account_slot);
    assert!(f.saved(&c.id).await.operation_id.is_none());
    f.server.reset().await;
    covered_reply(&f, &c, json!({"kind":"in_progress","operation_id":op})).await;
    assert_eq!(
        recovery::recover_one(&f.db, &f.gateway(), &before)
            .await
            .unwrap(),
        "creation_in_progress"
    );
    assert!(parent(&f, &c).await.occupies_account_slot);
    assert_eq!(
        f.saved(&c.id).await.operation_id.as_deref(),
        Some(op.as_str())
    );
    assert_eq!(
        parent(&f, &c).await.operation_id.as_deref(),
        Some(op.as_str())
    );
    f.server.reset().await;
    Mock::given(method("POST"))
        .and(path(format!("/api/v1/agent-lifecycle/{op}/cancel")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":op,"status":"failed"})))
        .mount(&f.server)
        .await;
    covered_reply(&f, &c, absence(Some(&op), "creation_cancelled")).await;
    let gateway = f.gateway();
    let result =
        reservation_admin::cancel_covered(&f.db, &gateway, &f.owner, &before.id, before.generation)
            .await
            .unwrap();
    assert!(!result.pending);
    assert_cancellation_availability(&result.sandbox, &c, false);
    let listed = sandboxes::list(&f.db, &f.owner, None).await.unwrap();
    assert_cancellation_availability(&listed.sandboxes[0], &c, false);
    assert!(!parent(&f, &c).await.occupies_account_slot);
    assert_eq!(
        f.saved(&c.id).await.operation_id.as_deref(),
        Some(op.as_str())
    );
    let count = f.server.received_requests().await.unwrap().len();
    assert!(
        !reservation_admin::cancel_covered(
            &f.db,
            &gateway,
            &f.owner,
            &before.id,
            before.generation
        )
        .await
        .unwrap()
        .pending
    );
    assert_eq!(f.server.received_requests().await.unwrap().len(), count);
    assert!(
        f.admit(
            &f.target,
            "/api/v1/agents",
            "fresh-after-cancel",
            br#"{"name":"Fresh fixture"}"#
        )
        .await
        .is_ok()
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn covered_creation_lost_after_allocation_binds_the_exact_sandbox() {
    for status in ["active", "retired"] {
        let (f, c) = covered_setup(
            SANDBOX_CREATE,
            Some(ResponseTemplate::new(201).set_body_json(json!({"id":"sandbox_1"}))),
        )
        .await;
        let before = parent(&f, &c).await;
        covered_reply(
            &f,
            &c,
            json!({"kind":"created","sandbox_id":"sandbox_1","proof_id":"b".repeat(64)}),
        )
        .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/sandboxes/sandbox_1"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"id":"sandbox_1","owner":f.owner,"status":status})),
            )
            .mount(&f.server)
            .await;
        recovery::recover_one(&f.db, &f.gateway(), &before)
            .await
            .unwrap();
        let after = parent(&f, &c).await;
        let saved = f.saved(&c.id).await;
        assert_eq!(after.id, before.id);
        assert_eq!(after.generation, before.generation);
        assert_eq!(after.cma_sandbox_id.as_deref(), Some("sandbox_1"));
        assert_eq!(saved.cma_sandbox_id, after.cma_sandbox_id);
        assert_eq!(saved.submission_state, "confirmed");
        assert_eq!(saved.covered_key, c.covered_key);
        assert_eq!(after.occupies_account_slot, status != "retired");
        assert_eq!(
            f.server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|request| request.url.path() == SANDBOX_CREATE)
                .count(),
            1
        );
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn covered_unknown_or_mismatched_reply_cannot_release() {
    let (f, c) = covered_setup("/api/v1/sandboxes", None).await;
    let before = parent(&f, &c).await;
    covered_reply(
        &f,
        &c,
        json!({"kind":"unknown","reason":"recovery_required"}),
    )
    .await;
    assert_eq!(
        recovery::recover_one(&f.db, &f.gateway(), &before)
            .await
            .unwrap(),
        "creation_outcome_unknown"
    );
    f.server.reset().await;
    let mut bad = creation_outcome::fixture_response(
        &c,
        &creation_outcome::fixture_deployment(&c, &f.catalog),
        absence(None, "creation_expired"),
    );
    bad["identity_digest"] = json!("0".repeat(64));
    Mock::given(method("POST"))
        .and(path(OUTCOME_LOOKUP))
        .respond_with(ResponseTemplate::new(200).set_body_json(bad))
        .mount(&f.server)
        .await;
    assert!(
        recovery::recover_one(&f.db, &f.gateway(), &before)
            .await
            .is_err()
    );
    assert!(parent(&f, &c).await.occupies_account_slot);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn covered_recovery_two_replicas_and_stale_generations() {
    let (f, c) = covered_setup("/api/v1/sandboxes", None).await;
    let before = parent(&f, &c).await;
    covered_reply(&f, &c, absence(None, "creation_expired")).await;
    let left = f.gateway();
    let right = f.gateway();
    let (a, b) = tokio::join!(
        recovery::recover_one(&f.db, &left, &before),
        recovery::recover_one(&f.db, &right, &before)
    );
    assert!(a.is_ok() || b.is_ok());
    assert!(!parent(&f, &c).await.occupies_account_slot);
    let count =
        f.db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
            .count_documents(doc! {"event_type":"cma_sandbox_reservation_recovered"})
            .await
            .unwrap();
    assert_eq!(count, 1);
    f.db.drop().await.unwrap();

    for field in [
        "generation",
        "agent_reference_version",
        "submission_generation",
        "revision",
    ] {
        let (f, c) = covered_setup("/api/v1/sandboxes", None).await;
        let before = parent(&f, &c).await;
        covered_reply(&f, &c, absence(None, "creation_expired")).await;
        let (collection, id) = if field == "generation" || field == "agent_reference_version" {
            (PARENTS, &before.id)
        } else {
            (COLLECTION_NAME, &c.id)
        };
        f.db.collection::<Document>(collection)
            .update_one(doc! {"_id":id}, doc! {"$inc":{field:1_i64}})
            .await
            .unwrap();
        assert!(
            reservation_admin::recover_covered(&f.db, &f.gateway(), &before, &c)
                .await
                .is_err()
        );
        assert!(parent(&f, &c).await.occupies_account_slot);
        f.db.drop().await.unwrap();
    }
}

// Drop the caller's acknowledgement after the exact two-row settlement. A
// restarted observer with the old snapshot can positively read back the winner.
#[tokio::test]
async fn covered_recovery_readback_after_lost_settlement_acknowledgement() {
    let (f, c) = covered_setup("/api/v1/sandboxes", None).await;
    let before = parent(&f, &c).await;
    reservation_admin::commit_recovery(
        &f.db,
        &before,
        Some(&c),
        reservation_admin::Change::CoveredAbsent(None),
        json!({"result":"terminal"}),
    )
    .await
    .unwrap();
    covered_reply(&f, &c, absence(None, "creation_expired")).await;
    assert_eq!(
        reservation_admin::recover_covered(&f.db, &f.gateway(), &before, &c)
            .await
            .unwrap(),
        "creation_confirmed_not_created"
    );
    assert!(!parent(&f, &c).await.occupies_account_slot);
    assert_eq!(
        f.db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
            .count_documents(doc! {"event_type":"cma_sandbox_reservation_recovered"})
            .await
            .unwrap(),
        1
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn covered_owner_retry_cannot_reopen_a_slot_settled_during_admission() {
    let (f, c) = covered_setup(SANDBOX_CREATE, Some(ResponseTemplate::new(503))).await;
    let before = parent(&f, &c).await;
    // Hold an admitted retry at the dispatch boundary while recovery settles.
    let retry = f
        .admit(&f.target, SANDBOX_CREATE, COVERED_OWNER_KEY, COVERED_BODY)
        .await
        .unwrap();
    let mut request = f.request(SANDBOX_CREATE, COVERED_OWNER_KEY, COVERED_BODY);
    covered_reply(&f, &c, absence(None, "creation_expired")).await;
    let gateway = f.gateway();
    assert_eq!(
        recovery::recover_one(&f.db, &gateway, &parent(&f, &c).await)
            .await
            .unwrap(),
        "creation_confirmed_not_created"
    );
    let settled = parent(&f, &c).await;
    assert!(retry.prepare_request(&mut request).await.is_err());
    // Model the other interleaving: proxy admission has already validated the
    // old journal snapshot but enters the reservation transaction after release.
    let result = sandboxes::begin_creation(
        &f.db,
        &f.keys,
        &gateway,
        &f.owner,
        COVERED_OWNER_KEY,
        COVERED_BODY,
    )
    .await;
    assert!(matches!(result, Err(AppError::Conflict(message)) if message.contains("has settled")));
    let current = parent(&f, &c).await;
    assert!(!current.occupies_account_slot);
    assert_eq!(current.generation, before.generation);
    assert_eq!(
        current.agent_reference_version,
        settled.agent_reference_version
    );
    assert_eq!(
        f.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.url.path() == SANDBOX_CREATE)
            .count(),
        1
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn covered_fresh_owner_request_and_recovery_settle_the_old_slot_once() {
    let (f, c) = covered_setup(SANDBOX_CREATE, Some(ResponseTemplate::new(503))).await;
    let before = parent(&f, &c).await;
    covered_reply(&f, &c, never_received(&f, &c)).await;
    let gateway = f.gateway();
    let (worker, owner) = tokio::join!(
        recovery::recover_one(&f.db, &gateway, &before),
        f.admit(&f.target, SANDBOX_CREATE, "fresh-owner-key", COVERED_BODY),
    );
    assert!(matches!(
        worker.unwrap(),
        "unchanged" | "creation_confirmed_not_created"
    ));
    let next = owner.unwrap().sandbox.unwrap();
    assert_ne!(before.id, next.id);
    assert!(next.generation > before.generation && next.occupies_account_slot);
    assert!(!parent(&f, &c).await.occupies_account_slot);
    assert_eq!(f.saved(&c.id).await.revision, c.revision + 1);
    assert_eq!(
        f.db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
            .count_documents(doc! {"event_type":"cma_sandbox_reservation_recovered"})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        f.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.url.path() == SANDBOX_CREATE)
            .count(),
        1
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn invalid_coverage_epoch_does_not_reserve_or_dispatch() {
    let mut f = Fixture::new().await;
    f.config.cma_creation_outcome_epoch = Some("malformed-epoch".into());
    let result = f
        .admit(&f.target, SANDBOX_CREATE, COVERED_OWNER_KEY, COVERED_BODY)
        .await;
    assert!(
        matches!(result, Err(AppError::Conflict(message)) if message.contains("coverage configuration"))
    );
    for collection in [PARENTS, COLLECTION_NAME] {
        assert_eq!(
            f.db.collection::<Document>(collection)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }
    assert_eq!(f.post_count().await, 0);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn covered_first_admission_survives_interruption_without_owner_replay() {
    crate::test_utils::init_test_audit_chain_hmac_key();
    let mut f = Fixture::new().await;
    f.config.cma_creation_outcome_epoch = Some("e".repeat(32));
    // Refuse the journal insert after the slot insert reaches MongoDB.
    f.db.create_collection(COLLECTION_NAME)
        .validator(doc! {"covered_key": {"$exists": false}})
        .await
        .unwrap();
    let result = f
        .admit(&f.target, SANDBOX_CREATE, COVERED_OWNER_KEY, COVERED_BODY)
        .await;
    assert!(
        matches!(result, Err(AppError::DatabaseError(_))),
        "{:?}",
        result.err()
    );
    for collection in [PARENTS, COLLECTION_NAME] {
        assert_eq!(
            f.db.collection::<Document>(collection)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }
    assert_eq!(f.post_count().await, 0);

    f.db.run_command(doc! {"collMod": COLLECTION_NAME, "validationLevel": "off"})
        .await
        .unwrap();
    // Admission commits, but the process loses the permit before dispatch.
    drop(
        f.admit(&f.target, SANDBOX_CREATE, COVERED_OWNER_KEY, COVERED_BODY)
            .await
            .unwrap(),
    );
    f.assert_single_intent().await;
    let creation =
        f.db.collection::<AssistantCmaCreation>(COLLECTION_NAME)
            .find_one(doc! {"user_id": &f.owner})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(creation.submission_state, "pending");
    assert!(creation.first_dispatched_at.is_none());
    let before = parent(&f, &creation).await;
    covered_reply(&f, &creation, never_received(&f, &creation)).await;
    assert_eq!(
        recovery::recover_one(&f.db, &f.gateway(), &before)
            .await
            .unwrap(),
        "creation_confirmed_not_created"
    );
    assert!(!parent(&f, &creation).await.occupies_account_slot);
    assert_eq!(f.post_count().await, 1); // The read-only outcome lookup.
    f.db.drop().await.unwrap();
}
