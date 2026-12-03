//! Real manager + transactional Mongo tests. HTTP observations are local
//! Kubernetes API fixtures under the owner's 2026-10-14 revision4 contract.
//! These checks do not certify physical stop, CSI isolation or cloud erasure.
use chrono::Utc;
use mongodb::{
    Database,
    bson::{Document, doc},
};
use nyxid_machine_updater::sandbox::SandboxApi;
use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path, query_param},
};

use crate::{
    models::{
        machine_free_slot::{FreeSlotState, MachineFreeSlot},
        remote_machine::{ManagedMachine, ResourceState},
        remote_machine_operation::LifecycleAction,
        remote_machine_outbox::{COLLECTION_NAME as OUTBOX, MachineEffectOutbox},
        user::UserType,
    },
    services::{
        remote_machine_manager::Manager,
        remote_machine_service::{self as lifecycle, CreateMachineInput},
    },
    test_utils::{connect_transaction_test_database, test_user},
};

#[tokio::test]
async fn pause_recovery_review_delete_seals_pending_initialized_effect() {
    let f = fixture("review_delete_pending").await;
    let initialized = lifecycle::advance_runtime_generation(
        &f.db,
        &f.machine.node_id,
        f.machine.revision,
        0,
        None,
        None,
    )
    .await
    .unwrap();
    let deleting = delete_request(&f, &initialized).await;
    let deleted = lifecycle::finalize_unallocated_delete(&f.db, &deleting.node_id)
        .await
        .unwrap()
        .expect("unattempted generation can be deleted locally");
    assert_eq!(deleted.resource_state, ResourceState::Deleted);
    let effect =
        f.db.collection::<MachineEffectOutbox>(OUTBOX)
            .find_one(doc! {"_id":&f.effect.id})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(effect.state.as_str(), "applied");
    assert!(effect.submission.unwrap().cancelled_before_dispatch);
    assert!(f.server.received_requests().await.unwrap().is_empty());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn pause_recovery_review_free_resumes_before_submission_pause_at_later_generations() {
    use crate::services::remote_machine_runtime as runtime;
    let f = fixture("review_free_resume_unsubmitted").await;
    let initial = lifecycle::advance_runtime_generation(
        &f.db,
        &f.machine.node_id,
        f.machine.revision,
        0,
        None,
        None,
    )
    .await
    .unwrap();
    let stopping = pause_recovery_stop(&f, &initial).await;
    f.manager.observe(&stopping).await.unwrap();
    Mock::given(method("GET"))
        .and(path(sandbox_path(&f.machine)))
        .respond_with(ResponseTemplate::new(404))
        .mount(&f.server)
        .await;
    for generation in [2, 3] {
        let paused = current(&f).await;
        let resuming = action_request(&f, &paused, LifecycleAction::Resume).await;
        let advanced = lifecycle::advance_runtime_generation(
            &f.db,
            &resuming.node_id,
            resuming.revision,
            resuming.runtime_generation,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(advanced.runtime_generation, generation);
        assert!(advanced.runtime_submission_started_at.is_none());
        let stopping = pause_recovery_stop(&f, &advanced).await;
        if generation == 2 {
            f.manager.observe(&stopping).await.unwrap();
        } else {
            let effect =
                f.db.collection::<MachineEffectOutbox>(OUTBOX)
                    .find_one(doc! {"operation_id":&stopping.active_operation_id})
                    .await
                    .unwrap()
                    .unwrap();
            f.manager.apply_effect(&effect).await.unwrap();
        }
        let paused = current(&f).await;
        assert_eq!(paused.resource_state, ResourceState::Paused);
        assert_eq!(paused.runtime_generation, generation);
        assert_eq!(
            paused.last_runtime_evidence.as_ref().unwrap().source,
            "lifecycle-never-submitted"
        );
        assert!(runtime::has_verified_zero_runtime_stop(&paused));
        assert!(lifecycle::can_resume_without_retained_workspace(&paused));
    }
    let requests = f.server.received_requests().await.unwrap();
    assert!(
        !requests.is_empty(),
        "later-generation stop verifies live absence"
    );
    assert!(requests.iter().all(|r| r.method.as_str() == "GET"));
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn pause_recovery_review_old_replica_pending_successor_binds_its_new_node() {
    let f = fixture("review_old_replica_pending").await;
    let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
    let effect = resume_effect(&f, &resuming).await;
    assert!(f.manager.apply_effect(&effect).await.is_err());
    f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&f.machine.node_id},
            doc! {"$set":{"native_node_bound_generation":mongodb::bson::Bson::Null}},
        )
        .await
        .unwrap();
    let initialized = current(&f).await;
    assert_eq!(initialized.runtime_generation, 2);
    assert!(initialized.pod_uid.is_none());
    assert!(initialized.native_node_name.is_some());
    let mut successor = initialized.clone();
    successor.pod_uid = Some(uuid::Uuid::new_v4().to_string());
    f.server.reset().await;
    mount_bound_resources(&f, &successor, false).await;
    let mut pod =
        controlled_allocation(&successor, "Pod", successor.sandbox_uid.as_deref().unwrap());
    pod["metadata"]["uid"] = json!(successor.pod_uid);
    pod["metadata"]["name"] = json!("pending-successor");
    pod["spec"] = json!({"nodeName":null,"volumes":[{"name":"workspace","persistentVolumeClaim":{"claimName":successor.pvc_name}}]});
    pod["status"] = json!({"phase":"Pending"});
    Mock::given(method("GET")).and(path("/api/v1/namespaces/nyxid-machine/pods"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"kind":"PodList","apiVersion":"v1","metadata":{"resourceVersion":"17"},"items":[pod]})))
        .with_priority(1).mount(&f.server).await;
    f.manager.observe_resource(&initialized).await.unwrap();
    let pending = current(&f).await;
    assert_eq!(pending.native_node_bound_generation, Some(1));
    assert_eq!(pending.native_node_name, initialized.native_node_name);
    assert_eq!(pending.native_node_uid, initialized.native_node_uid);
    f.server.reset().await;
    successor.native_node_name = Some("node-b".into());
    successor.native_node_uid = Some("uid-b".into());
    mount_bound_resources(&f, &successor, false).await;
    f.manager.observe_resource(&pending).await.unwrap();
    let bound = current(&f).await;
    assert!(bound.native_uncertainty.is_none());
    assert_eq!(bound.native_node_name.as_deref(), Some("node-b"));
    assert_eq!(bound.native_node_uid.as_deref(), Some("uid-b"));
    assert_eq!(bound.native_node_bound_generation, Some(2));
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn pause_recovery_review_observer_refusal_finishes_its_dispatch() {
    let f = fixture("review_observer_refusal").await;
    let bound = bind_runtime(&f).await;
    mount_bound_resources(&f, &bound, true).await;
    Mock::given(method("PATCH")).and(path(sandbox_path(&bound)))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({"kind":"Status","apiVersion":"v1","status":"Failure","code":403,
            "reason":"QuotaExceeded","details":{"group":"agents.x-k8s.io","kind":"sandboxes","name":bound.sandbox_name},"message":"exceeded quota: private-detail"})))
        .expect(1).mount(&f.server).await;
    assert!(f.manager.observe_resource(&bound).await.is_err());
    let effect =
        f.db.collection::<MachineEffectOutbox>(OUTBOX)
            .find_one(doc! {"_id":&f.effect.id})
            .await
            .unwrap()
            .unwrap();
    let submission = effect.submission.unwrap();
    assert_eq!(submission.dispatches.len(), 2);
    let refused = &submission.dispatches[1];
    assert!(refused.completed_at.is_some());
    assert!(!refused.cancelled_before_dispatch);
    assert_eq!(
        refused.refused_code.as_deref(),
        Some("create_quota_exceeded")
    );
    assert!(refused.result_sandbox_uid.is_none());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn pause_recovery_review_observer_diagnostic_uses_current_stopping_state() {
    let f = fixture("review_observer_current_state").await;
    let bound = bind_runtime(&f).await;
    let stopping = pause_recovery_stop(&f, &bound).await;
    f.server.reset().await;
    mount_bound_resources(&f, &stopping, false).await;
    Mock::given(method("PATCH"))
        .and(path(sandbox_path(&stopping)))
        .respond_with(ResponseTemplate::new(403))
        .mount(&f.server)
        .await;
    let error = f.manager.observe_resource(&bound).await.unwrap_err();
    assert_eq!(
        super::pause_error_code(&error),
        "pause_kubernetes_access_denied"
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn pause_recovery_review_non_pause_effect_keeps_its_existing_error_code() {
    let f = fixture("review_outbox_error").await;
    Mock::given(method("GET"))
        .and(path(sandbox_path(&f.machine)))
        .respond_with(ResponseTemplate::new(404))
        .mount(&f.server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(sandbox_path(&f.machine)))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&f.server)
        .await;
    assert!(f.manager.tick().await.is_err());
    let effect =
        f.db.collection::<MachineEffectOutbox>(OUTBOX)
            .find_one(doc! {"_id":&f.effect.id})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(effect.attempts, 1);
    assert_eq!(effect.last_error.as_deref(), Some("sandbox_effect_pending"));
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn pause_recovery_review_local_zero_runtime_stop_rejects_uncertainty_and_nodes() {
    let f = fixture("review_zero_runtime_guards").await;
    let advanced = lifecycle::advance_runtime_generation(
        &f.db,
        &f.machine.node_id,
        f.machine.revision,
        0,
        None,
        None,
    )
    .await
    .unwrap();
    let stopping = pause_recovery_stop(&f, &advanced).await;
    for field in ["native_uncertainty", "native_node_name", "native_node_uid"] {
        let mut blocked = stopping.clone();
        match field {
            "native_uncertainty" => {
                blocked.native_uncertainty = Some("retained-investigation".into())
            }
            "native_node_name" => blocked.native_node_name = Some("retained-node".into()),
            _ => blocked.native_node_uid = Some("retained-uid".into()),
        }
        assert!(
            !crate::services::remote_machine_runtime::finalize_never_submitted(
                &f.db, None, &blocked
            )
            .await
            .unwrap(),
            "{field}"
        );
        assert_eq!(current(&f).await.resource_state, ResourceState::Stopping);
    }
    f.db.drop().await.unwrap();
}

struct Fixture {
    db: Database,
    server: MockServer,
    manager: Manager,
    machine: ManagedMachine,
    effect: MachineEffectOutbox,
}

#[tokio::test]
async fn delete_recovery_observation_honors_original_next_attempt_at() {
    let f = fixture("delete_recovery_due").await;
    let deleting = delete_request(&f, &f.machine).await;
    f.db.collection::<Document>(crate::models::remote_machine_operation::COLLECTION_NAME)
        .update_one(doc! {"_id": &deleting.active_operation_id}, doc! {"$set": {"next_attempt_at": mongodb::bson::DateTime::from_chrono(Utc::now()+chrono::Duration::hours(1))}})
        .await.unwrap();
    f.manager.observe(&deleting).await.unwrap();
    assert_eq!(
        current(&f).await.resource_state,
        ResourceState::Deleting,
        "an observation scan must honor the accepted operation retry deadline"
    );
    assert!(f.server.received_requests().await.unwrap().is_empty());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn delete_recovery_generic_progress_preserves_specific_blocker_and_retry_deadline() {
    let f = fixture("mgr_delete_specific_progress").await;
    let deleting = delete_request(&f, &f.machine).await;
    let operation = deleting.active_operation_id.as_deref().unwrap();
    let due = mongodb::bson::DateTime::from_chrono(Utc::now() + chrono::Duration::hours(1));
    f.db.collection::<Document>(crate::models::remote_machine_operation::COLLECTION_NAME)
        .update_one(
            doc! {"_id":operation},
            doc! {"$set":{
            "error_code":"delete_runtime_history_source_unavailable",
            "error_message":"Trusted runtime history is unavailable",
            "retry_count":17_i64,"next_attempt_at":due}},
        )
        .await
        .unwrap();
    f.manager
        .progress(operation, "sandbox_effect_pending")
        .await
        .unwrap();
    f.manager
        .progress(operation, "runtime_evidence_pending")
        .await
        .unwrap();
    let saved =
        f.db.collection::<Document>(crate::models::remote_machine_operation::COLLECTION_NAME)
            .find_one(doc! {"_id":operation})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        saved.get_str("error_code").unwrap(),
        "delete_runtime_history_source_unavailable"
    );
    assert_eq!(
        saved.get_str("error_message").unwrap(),
        "Trusted runtime history is unavailable"
    );
    assert_eq!(saved.get_datetime("next_attempt_at").unwrap(), &due);
    assert_eq!(saved.get_i64("retry_count").unwrap(), 17);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn manager_running_repair_journals_unresolved_external_request() {
    let f = fixture("mgr_running_repair_journal").await;
    let bound = bind_runtime(&f).await;
    mount_bound_resources(&f, &bound, true).await;
    Mock::given(method("PATCH"))
        .and(path(sandbox_path(&bound)))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&f.server)
        .await;
    assert!(f.manager.observe_resource(&bound).await.is_err());
    let effect =
        f.db.collection::<MachineEffectOutbox>(OUTBOX)
            .find_one(doc! {"_id":&f.effect.id})
            .await
            .unwrap()
            .unwrap();
    let submission = effect
        .submission
        .expect("Running repair must journal its original request before HTTP");
    assert_eq!(submission.request_id, effect.id);
    assert_eq!(submission.runtime_generation, bound.runtime_generation);
    assert_eq!(submission.credential_epoch, bound.credential_epoch);
    assert_eq!(submission.writer_fence, bound.writer_fence);
    assert_eq!(submission.dispatches.len(), 2);
    assert!(
        submission.dispatches[1].completed_at.is_none(),
        "HTTP failure cannot certify request terminality"
    );
    let deleting = delete_request(&f, &current(&f).await).await;
    assert_eq!(deleting.resource_state, ResourceState::Deleting);
    assert_slot_retained(&f).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn manager_running_repair_retains_late_result_after_owner_delete_wins() {
    let f = fixture("mgr_running_repair_late_result").await;
    let bound = bind_runtime(&f).await;
    mount_bound_resources(&f, &bound, true).await;
    Mock::given(method("PATCH"))
        .and(path(sandbox_path(&bound)))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(sandbox(&bound, bound.sandbox_uid.as_deref().unwrap()))
                .set_delay(std::time::Duration::from_millis(600)),
        )
        .expect(1)
        .mount(&f.server)
        .await;
    let manager = f.manager.clone();
    let snapshot = bound.clone();
    let repair = tokio::spawn(async move { manager.observe_resource(&snapshot).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if f.server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .any(|request| request.method.as_str() == "PATCH")
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("repair never submitted its Running mutation");
    let deleting = delete_request(&f, &current(&f).await).await;
    assert!(
        repair.await.unwrap().is_err(),
        "late success cannot authorize the deleting lifecycle"
    );
    let effect =
        f.db.collection::<MachineEffectOutbox>(OUTBOX)
            .find_one(doc! {"_id":&f.effect.id})
            .await
            .unwrap()
            .unwrap();
    let submission = effect
        .submission
        .expect("late result must remain bound to the original effect");
    assert_eq!(submission.dispatches.len(), 2);
    assert!(submission.dispatches[1].completed_at.is_some());
    assert_eq!(
        submission.dispatches[1].result_sandbox_uid,
        deleting.sandbox_uid
    );
    let after = current(&f).await;
    assert_eq!(after.resource_state, ResourceState::Deleting);
    assert_eq!(after.active_operation_id, deleting.active_operation_id);
    assert!(!after.writer_admitted);
    assert_slot_retained(&f).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn manager_metadata_only_delete_relabel_cannot_fabricate_current_stop() {
    let f = fixture("mgr_delete_relabel_old_condition").await;
    let bound = bind_runtime(&f).await;
    let deleting = delete_request(&f, &bound).await;
    mount_owned_resources(&f, &deleting, true).await;
    let mut object = sandbox(&deleting, deleting.sandbox_uid.as_deref().unwrap());
    object["spec"]["operatingMode"] = json!("Suspended");
    object["spec"]
        .as_object_mut()
        .unwrap()
        .remove("shutdownTime");
    object["status"]["conditions"][0]["status"] = json!("False");
    object["status"]["conditions"][1]["status"] = json!("True");
    object["status"]["conditions"][1]["reason"] = json!("PodTerminated");
    let observed =
        nyxid_machine_updater::sandbox::SandboxObservation::from_object(&object).unwrap();
    f.manager
        .record_observation(&deleting, &observed)
        .await
        .unwrap();
    let after = current(&f).await;
    assert!(
        !after.native_observation.as_ref().unwrap().stop_confirmed,
        "unchanged spec generation cannot relabel the old controller stop into this delete"
    );
    assert_eq!(after.resource_state, ResourceState::Deleting);
    assert!(after.delete_suspension_generation.is_none());
    assert_slot_retained(&f).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn delete_recovery_due_original_operation_is_not_starved_by_regular_scan() {
    let f = fixture("mgr_delete_scan_fairness").await;
    let deleting = delete_request(&f, &f.machine).await;
    f.db.collection::<Document>(OUTBOX)
        .update_many(
            doc! {"kind":"delete_sandbox"},
            doc! {"$set":{"state":"applied"}},
        )
        .await
        .unwrap();
    let collection =
        f.db.collection::<ManagedMachine>(crate::models::remote_machine::COLLECTION_NAME);
    for _ in 0..65 {
        let mut ordinary = f.machine.clone();
        ordinary.node_id = uuid::Uuid::new_v4().to_string();
        ordinary.sandbox_name = format!("machine-{}", ordinary.node_id.replace('-', ""));
        ordinary.resource_state = ResourceState::Paused;
        ordinary.active_operation_id = None;
        collection.insert_one(ordinary).await.unwrap();
    }
    f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&deleting.node_id},
            doc! {"$set":{"manager_observed_at":mongodb::bson::DateTime::now()}},
        )
        .await
        .unwrap();
    // Inventory has no fixture in this test; its later read failure does not
    // change whether the bounded recovery pass reached the original delete.
    let _ = f.manager.tick().await;
    assert_eq!(
        current(&f).await.resource_state,
        ResourceState::Deleted,
        "due original deletes need a fair share independent of regular machine observations"
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn delete_recovery_scan_selects_only_due_live_original_operations() {
    let f = fixture("mgr_delete_scan_original_states").await;
    let deleting = delete_request(&f, &f.machine).await;
    let operation = deleting.active_operation_id.as_deref().unwrap();
    let operations =
        f.db.collection::<Document>(crate::models::remote_machine_operation::COLLECTION_NAME);
    for state in ["accepted", "applying", "reconciling"] {
        operations.update_one(doc! {"_id":operation}, doc! {"$set":{"state":state,
            "created_at":mongodb::bson::DateTime::from_chrono(Utc::now()-chrono::Duration::days(90)),
            "next_attempt_at":mongodb::bson::DateTime::from_chrono(Utc::now()-chrono::Duration::hours(1))}})
            .await.unwrap();
        let candidates = f.manager.observation_candidates().await.unwrap();
        assert_eq!(
            candidates.len(),
            1,
            "old {state} original delete must remain automatically recoverable"
        );
        assert_eq!(
            candidates[0].active_operation_id.as_deref(),
            Some(operation)
        );
    }
    for change in [
        doc! {"retry_count":10_i64},
        doc! {"retry_count":15_639_i64},
        doc! {"retry_count":1_i64,"delete_retry":{"attempts":1_i64,
        "claim_until":mongodb::bson::DateTime::from_chrono(Utc::now()+chrono::Duration::seconds(60))}},
    ] {
        operations
            .update_one(doc! {"_id":operation}, doc! {"$set":change})
            .await
            .unwrap();
        assert!(f.manager.observation_candidates().await.unwrap().is_empty());
    }
    operations
        .update_one(
            doc! {"_id":operation},
            doc! {"$set":{"retry_count":15_639_i64,
            "delete_retry":{"attempts":0_i64}}},
        )
        .await
        .unwrap();
    assert_eq!(
        f.manager.observation_candidates().await.unwrap().len(),
        1,
        "a manually renewed round is due regardless of its lifetime count"
    );
    operations.update_one(doc! {"_id":operation}, doc! {"$set":{
        "next_attempt_at":mongodb::bson::DateTime::from_chrono(Utc::now()+chrono::Duration::hours(1))}})
        .await.unwrap();
    assert!(f.manager.observation_candidates().await.unwrap().is_empty());
    operations
        .update_one(
            doc! {"_id":operation},
            doc! {"$set":{"next_attempt_at":mongodb::bson::Bson::Null,
            "state":"succeeded"}},
        )
        .await
        .unwrap();
    assert!(f.manager.observation_candidates().await.unwrap().is_empty());
    operations
        .update_one(
            doc! {"_id":operation},
            doc! {"$set":{"state":"reconciling"}},
        )
        .await
        .unwrap();
    f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&deleting.node_id},
            doc! {"$set":{"active_operation_id":&f.effect.operation_id}},
        )
        .await
        .unwrap();
    assert!(
        f.manager.observation_candidates().await.unwrap().is_empty(),
        "superseded delete rows cannot acquire recovery authority"
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn finalized_delete_scan_is_bounded_and_rotates_blocked_tombstones_independently() {
    use crate::models::remote_machine::{
        AuthorizationState, BillingState, DeleteRecoveryProgress, DeleteStopEvidence,
        DeleteStopKind, DeleteStorageDisposition,
    };
    let f = fixture("mgr_finalized_cleanup_fairness").await;
    let bound = bind_runtime(&f).await;
    let deleting = delete_request(&f, &bound).await;
    let collection =
        f.db.collection::<ManagedMachine>(crate::models::remote_machine::COLLECTION_NAME);
    let oldest = Utc::now() - chrono::Duration::days(1);
    let mut ids = Vec::new();
    for index in 0..10 {
        let mut tombstone = deleting.clone();
        tombstone.node_id = uuid::Uuid::new_v4().to_string();
        tombstone.sandbox_name = format!("machine-{}", tombstone.node_id.replace('-', ""));
        tombstone.resource_state = ResourceState::Deleted;
        tombstone.billing_state = BillingState::Closed;
        tombstone.authorization_state = AuthorizationState::Revoked;
        let evidence_id = uuid::Uuid::new_v4().to_string();
        tombstone.cleanup_evidence_digest = Some(evidence_id.clone());
        tombstone.delete_recovery = Some(DeleteRecoveryProgress {
            // Old successful rows must enter the same fair, read-only scan
            // so the versioned object contract can be freshly observed.
            evidence_version: if index % 2 == 0 {
                1
            } else {
                crate::services::remote_machine_delete_recovery::EVIDENCE_VERSION
            },
            evidence_id,
            operation_id: tombstone.active_operation_id.clone().unwrap(),
            owner_id: tombstone.owner_id.clone(),
            runtime_generation: tombstone.runtime_generation,
            credential_epoch: tombstone.credential_epoch,
            writer_fence: tombstone.writer_fence.clone(),
            deletion_basis_digest: crate::services::remote_machine_delete_recovery::basis_digest(
                &tombstone,
            )
            .unwrap(),
            evaluated_revision: tombstone.revision,
            original_uncertainty: tombstone.native_uncertainty.clone(),
            sandbox_uid: tombstone.sandbox_uid.clone(),
            pod_uid: tombstone.pod_uid.clone(),
            node_uid: tombstone.native_node_uid.clone(),
            pvc_uid: tombstone.pvc_uid.clone(),
            provisioning_request_id: None,
            provisioning_terminal: None,
            volume: None,
            stop: Some(DeleteStopEvidence {
                kind: DeleteStopKind::ControlPlaneWorkloadAbsent,
                source_operation_id: tombstone.active_operation_id.clone(),
                evidence_ref: uuid::Uuid::new_v4().to_string(),
                source: "sandbox-kubernetes-control-plane".into(),
                observed_at: oldest,
                sandbox_generation: 0,
                sandbox_resource_version: String::new(),
            }),
            storage: DeleteStorageDisposition::SandboxCascadeObserved,
            creation_terminal: true,
            resources_complete: true,
            blocker: None,
            observed_at: oldest,
        });
        let tombstone_id = tombstone.node_id.clone();
        ids.push(tombstone_id.clone());
        collection.insert_one(tombstone).await.unwrap();
        f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
            .update_one(doc! {"_id":&tombstone_id}, doc! {"$set":{"manager_observed_at":mongodb::bson::DateTime::from_chrono(oldest + chrono::Duration::seconds(index))}})
            .await.unwrap();
    }
    let first = f.manager.finalized_cleanup_candidates().await.unwrap();
    assert_eq!(
        first.iter().map(|m| &m.node_id).collect::<Vec<_>>(),
        ids[..8].iter().collect::<Vec<_>>()
    );
    // The cloned scopes deliberately fail the original successful-operation
    // gate. Each still rotates, so one blocked authority cannot occupy a batch
    // forever and no remote mutation is attempted for it.
    f.manager.reconcile_finalized_cleanup().await.unwrap();
    assert!(f.server.received_requests().await.unwrap().is_empty());
    let next = f.manager.finalized_cleanup_candidates().await.unwrap();
    assert_eq!(next.len(), 8);
    assert_eq!(next[0].node_id, ids[8]);
    assert_eq!(next[1].node_id, ids[9]);
    for id in &ids[..8] {
        let observed = collection.find_one(doc! {"_id":id}).await.unwrap().unwrap();
        let row =
            f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
                .find_one(doc! {"_id":id})
                .await
                .unwrap()
                .unwrap();
        assert!(
            row.get_datetime("manager_observed_at").unwrap().to_chrono()
                > oldest + chrono::Duration::hours(1)
        );
        assert_eq!(observed.resource_state, ResourceState::Deleted);
        assert!(!observed.writer_admitted);
    }
    let due = f.manager.observation_candidates().await.unwrap();
    assert_eq!(
        due.len(),
        1,
        "finalized cleanup has a share independent of due original deletes"
    );
    assert_eq!(due[0].node_id, deleting.node_id);
    f.db.drop().await.unwrap();
}

async fn fixture(label: &str) -> Fixture {
    fixture_with_rollout(label, false).await
}

async fn fixture_with_rollout(label: &str, enabled: bool) -> Fixture {
    let db = connect_transaction_test_database(label).await;
    lifecycle::ensure_indexes(&db).await.unwrap();
    crate::services::remote_machine_events::ensure_indexes(&db)
        .await
        .unwrap();
    let owner = uuid::Uuid::new_v4().to_string();
    db.collection(crate::models::user::COLLECTION_NAME)
        .insert_one(test_user(&owner, UserType::Person))
        .await
        .unwrap();
    {
        use crate::services::feature_flag_service::{self, FlagTarget, REMOTE_MACHINES_FLAG_KEY};
        feature_flag_service::set_platform_override(
            &db,
            REMOTE_MACHINES_FLAG_KEY,
            &FlagTarget::User(owner.clone()),
            enabled,
            &owner,
        )
        .await
        .unwrap();
    }
    let mut input = CreateMachineInput::fixed(
        &owner,
        true,
        &format!("registry.test/node@sha256:{}", "a".repeat(64)),
    );
    input.idempotency_key = uuid::Uuid::new_v4().to_string();
    let created = Box::pin(lifecycle::create_machine(&db, input))
        .await
        .unwrap();
    let effect = db
        .collection::<MachineEffectOutbox>(OUTBOX)
        .find_one(doc! {"operation_id": &created.operation.id})
        .await
        .unwrap()
        .unwrap();
    let server = MockServer::start().await;
    Mock::given(method("GET")).and(path("/apis/storage.k8s.io/v1/storageclasses/local-fixture-csi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"kind":"StorageClass","apiVersion":"storage.k8s.io/v1","metadata":{"name":"local-fixture-csi","uid":"storage-fixture"},"provisioner":"fixture.csi.example"})))
        .with_priority(1).mount(&server).await;
    let manager = Manager {
        db: db.clone(),
        billing: None,
        api: SandboxApi::new(server.uri().parse().unwrap(), None).unwrap(),
        storage_class: Some("local-fixture-csi".into()),
        namespace: "nyxid-machine".into(),
        bootstrap_base_url: "https://nyxid.test".into(),
    };
    Fixture {
        db,
        server,
        manager,
        machine: created.machine,
        effect,
    }
}

async fn disable_rollout(f: &Fixture) {
    use crate::services::feature_flag_service::{self, FlagTarget, REMOTE_MACHINES_FLAG_KEY};
    feature_flag_service::set_platform_override(
        &f.db,
        REMOTE_MACHINES_FLAG_KEY,
        &FlagTarget::User(f.machine.owner_id.clone()),
        false,
        &f.machine.owner_id,
    )
    .await
    .unwrap();
    assert!(
        !feature_flag_service::personal_flag_enabled(
            &f.db,
            &f.machine.owner_id,
            REMOTE_MACHINES_FLAG_KEY
        )
        .await
        .unwrap()
    );
}

fn sandbox_path(machine: &ManagedMachine) -> String {
    format!(
        "/apis/agents.x-k8s.io/v1beta1/namespaces/{}/sandboxes/{}",
        machine.sandbox_namespace, machine.sandbox_name
    )
}

fn sandbox(machine: &ManagedMachine, uid: &str) -> Value {
    let mut object = crate::services::remote_machine_adapter::intent(
        machine,
        machine.active_operation_id.as_deref().unwrap(),
        Some("local-fixture-csi"),
        true,
        "https://nyxid.test",
    )
    .apply_object();
    object["metadata"]["uid"] = json!(uid);
    object["metadata"]["resourceVersion"] = json!("17");
    object["metadata"]["generation"] = json!(1);
    // Match the pinned metav1.Condition schema, including required message,
    // reason and transition time; observedGeneration belongs to each condition.
    let transition = Utc::now().to_rfc3339();
    object["status"] = json!({"conditions":[
        {"type":"Ready","status":"True","observedGeneration":1,
            "reason":"DependenciesReady","message":"All dependent resources are ready","lastTransitionTime":transition},
        {"type":"Suspended","status":"False","reason":"NotSuspended","observedGeneration":1,
            "message":"Sandbox is not suspended","lastTransitionTime":transition}
    ]});
    object
}

async fn current(f: &Fixture) -> ManagedMachine {
    lifecycle::get_machine(&f.db, &f.machine.owner_id, &f.machine.node_id)
        .await
        .unwrap()
        .unwrap()
}

async fn owned_objects(f: &Fixture, machine: &ManagedMachine, sandbox_uid: &str) {
    let mut observed = machine.clone();
    observed.sandbox_uid = Some(sandbox_uid.into());
    observed.pod_uid = Some(uuid::Uuid::new_v4().to_string());
    observed.pvc_uid = Some(uuid::Uuid::new_v4().to_string());
    observed.pvc_name = Some("workspace".into());
    mount_owned_resources(f, &observed, false).await;
}

async fn bind_runtime(f: &Fixture) -> ManagedMachine {
    let machine = current(f).await;
    let machine = lifecycle::advance_runtime_generation(
        &f.db,
        &machine.node_id,
        machine.revision,
        0,
        None,
        None,
    )
    .await
    .unwrap();
    let machine = lifecycle::apply_runtime_observation(
        &f.db,
        lifecycle::RuntimeObservationInput {
            machine_id: machine.node_id,
            sandbox_uid: uuid::Uuid::new_v4().to_string(),
            pod_uid: Some(uuid::Uuid::new_v4().to_string()),
            pvc_name: Some("workspace".into()),
            pvc_uid: Some(uuid::Uuid::new_v4().to_string()),
            ready: true,
            physically_stopped: false,
            source: "local-http-fixture".into(),
            now: Some(Utc::now()),
        },
    )
    .await
    .unwrap();
    // This fixture represents a successful allocation response. Delivery
    // state alone is deliberately insufficient to discharge its request.
    let at = mongodb::bson::DateTime::now();
    f.db.collection::<Document>(OUTBOX).update_one(doc! {"_id":&f.effect.id},doc! {"$set":{
        "submission":{"request_id":&f.effect.id,"runtime_generation":machine.runtime_generation,
            "credential_epoch":machine.credential_epoch,"writer_fence":&machine.writer_fence,
            "started_at":at,"completed_at":at,"cancelled_before_dispatch":false,
            "result_sandbox_uid":&machine.sandbox_uid,"result_resource_version":"fixture-allocation-response",
            "dispatches":[{"id":"fixture-original-allocation","started_at":at,"completed_at":at,
                "cancelled_before_dispatch":false,"result_sandbox_uid":&machine.sandbox_uid,
                "result_resource_version":"fixture-allocation-response"}]},
    }}).await.unwrap();
    f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&machine.node_id},
            doc! {"$set":{"native_pod_name":"node", "native_node_name":"fixture-node"}},
        )
        .await
        .unwrap();
    crate::services::remote_machine_runtime::install_test_coverage(
        &f.db,
        &machine,
        Utc::now() + chrono::Duration::minutes(2),
    )
    .await
    .unwrap()
}

async fn delete_request(f: &Fixture, machine: &ManagedMachine) -> ManagedMachine {
    Box::pin(lifecycle::request_action(
        &f.db,
        lifecycle::LifecycleRequest {
            owner_id: machine.owner_id.clone(),
            machine_id: machine.node_id.clone(),
            action: LifecycleAction::Delete,
            expected_revision: Some(machine.revision),
            idempotency_key: uuid::Uuid::new_v4().to_string(),
            request_body: json!({"action":"delete","revision":machine.revision,"policy_version":crate::models::remote_machine::POLICY_VERSION,"data_policy_version":crate::models::remote_machine::DATA_POLICY_VERSION,"acknowledge_shared_environment":true,"acknowledge_data_loss":true}),
            now: None,
        },
    ))
    .await
    .unwrap()
    .machine
}

async fn assert_slot_retained(f: &Fixture) {
    let slot =
        f.db.collection::<MachineFreeSlot>(lifecycle::FREE_SLOTS)
            .find_one(doc! {"_id":&f.machine.owner_id})
            .await
            .unwrap()
            .unwrap();
    assert_ne!(slot.state, FreeSlotState::Released);
    assert_eq!(slot.machine_id.as_deref(), Some(f.machine.node_id.as_str()));
}

#[tokio::test]
async fn manager_lost_create_response_recovers_original_allocation_without_recreating() {
    let f = fixture_with_rollout("mgr_lost_response", true).await;
    disable_rollout(&f).await;
    Mock::given(method("GET"))
        .and(path(sandbox_path(&f.machine)))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&f.server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(sandbox_path(&f.machine)))
        .respond_with(ResponseTemplate::new(503).set_body_string("provider-secret-in-raw-error"))
        .expect(1)
        .mount(&f.server)
        .await;
    let error = f.manager.apply_effect(&f.effect).await.unwrap_err();
    assert!(!error.to_string().contains("provider-secret"));
    let after_failure = current(&f).await;
    assert_eq!(after_failure.runtime_generation, 1);
    assert!(after_failure.sandbox_uid.is_none());

    // The controller did create the original resource but its response was
    // lost. Retry must recover the same immutable intent by deterministic name.
    f.server.reset().await;
    let uid = uuid::Uuid::new_v4().to_string();
    Mock::given(method("GET"))
        .and(path(sandbox_path(&f.machine)))
        .respond_with(ResponseTemplate::new(200).set_body_json(sandbox(&after_failure, &uid)))
        .mount(&f.server)
        .await;
    owned_objects(&f, &after_failure, &uid).await;
    f.manager.apply_effect(&f.effect).await.unwrap();
    let recovered = current(&f).await;
    assert_eq!(recovered.sandbox_uid.as_deref(), Some(uid.as_str()));
    assert_eq!(recovered.runtime_generation, 1);
    assert_ne!(recovered.resource_state, ResourceState::Ready);
    assert!(
        f.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.method.as_str() == "GET")
    );
    assert_slot_retained(&f).await;
}

#[tokio::test]
async fn manager_uid_replacement_never_receives_a_mutation_or_is_adopted() {
    let f = fixture("mgr_uid_replacement").await;
    let bound = bind_runtime(&f).await;
    let foreign_uid = uuid::Uuid::new_v4().to_string();
    Mock::given(method("GET"))
        .and(path(sandbox_path(&bound)))
        .respond_with(ResponseTemplate::new(200).set_body_json(sandbox(&bound, &foreign_uid)))
        .mount(&f.server)
        .await;
    assert!(f.manager.apply_effect(&f.effect).await.is_err());
    let after = current(&f).await;
    assert_eq!(after.sandbox_uid, bound.sandbox_uid);
    assert_eq!(after.pvc_uid, bound.pvc_uid);
    assert!(
        f.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.method.as_str() == "GET")
    );
    assert_slot_retained(&f).await;
}

#[tokio::test]
async fn manager_missing_sandbox_without_native_stop_cannot_finalize_delete() {
    let f = fixture("mgr_no_stop_proof").await;
    let bound = bind_runtime(&f).await;
    let deleting = delete_request(&f, &bound).await;
    Mock::given(method("GET"))
        .and(path(sandbox_path(&bound)))
        .respond_with(ResponseTemplate::new(404))
        .mount(&f.server)
        .await;
    assert!(f.manager.observe(&deleting).await.is_err());
    let after = current(&f).await;
    assert_eq!(after.resource_state, ResourceState::Deleting);
    assert_eq!(after.pod_uid, bound.pod_uid);
    assert_eq!(after.pvc_uid, bound.pvc_uid);
    assert_slot_retained(&f).await;
}

#[tokio::test]
async fn manager_native_stop_without_storage_cleanup_retains_the_free_slot() {
    let f = fixture("mgr_native_stop_pending_cleanup").await;
    let bound = bind_runtime(&f).await;
    let deleting = delete_request(&f, &bound).await;
    // Represent the spec-changing suspension submitted for this delete. A
    // metadata-only relabel of generation 1 cannot create a current stop fact.
    f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&deleting.node_id,"revision":deleting.revision},
            doc! {"$set":{"delete_suspension_generation":2_i64,
            "delete_suspension_operation_id":&deleting.active_operation_id}},
        )
        .await
        .unwrap();
    let deleting = current(&f).await;
    mount_bound_resources(&f, &deleting, true).await;
    Mock::given(method("DELETE"))
        .and(path(sandbox_path(&deleting)))
        .respond_with(ResponseTemplate::new(202))
        .expect(1..)
        .mount(&f.server)
        .await;
    assert!(f.manager.observe(&deleting).await.is_err());
    let stopped = current(&f).await;
    assert!(super::super::remote_machine_delete_recovery::stop_is_valid(
        &stopped,
        stopped.delete_recovery.as_ref().unwrap()
    ));
    assert_eq!(stopped.resource_state, ResourceState::Deleting);
    assert_ne!(stopped.cleanup_state, "complete");
    assert_slot_retained(&f).await;
    // A future retry deadline is a no-op, not cleanup completion. Preserve the
    // exact original pending operation and evidence while no HTTP is issued.
    let operations =
        f.db.collection::<Document>(crate::models::remote_machine_operation::COLLECTION_NAME);
    let operation_id = stopped.active_operation_id.as_deref().unwrap();
    let pending_operation = operations
        .find_one(doc! {"_id":operation_id})
        .await
        .unwrap()
        .unwrap();
    assert!(
        pending_operation
            .get_datetime("next_attempt_at")
            .unwrap()
            .to_chrono()
            > Utc::now()
    );
    let request_count = f.server.received_requests().await.unwrap().len();
    f.manager.observe(&stopped).await.unwrap();
    assert_eq!(
        f.server.received_requests().await.unwrap().len(),
        request_count
    );
    assert_eq!(
        operations
            .find_one(doc! {"_id":operation_id})
            .await
            .unwrap()
            .unwrap(),
        pending_operation
    );
    let deferred = current(&f).await;
    assert_eq!(deferred.delete_recovery, stopped.delete_recovery);
    assert_eq!(deferred.resource_state, ResourceState::Deleting);
    assert_eq!(deferred.cleanup_state, stopped.cleanup_state);
    assert_eq!(deferred.billing_state, stopped.billing_state);
    assert_eq!(deferred.active_operation_id, stopped.active_operation_id);
    assert_eq!(deferred.runtime_generation, stopped.runtime_generation);
    assert_eq!(deferred.credential_epoch, stopped.credential_epoch);
    assert_eq!(deferred.writer_fence, stopped.writer_fence);
    assert!(!deferred.writer_admitted);
    assert_slot_retained(&f).await;
    // Once the original operation is due, another accepted Sandbox DELETE is
    // still submission, never storage closure.
    operations.update_one(doc! {"_id":operation_id,"machine_id":&stopped.node_id,"terminal_at":mongodb::bson::Bson::Null},
        doc! {"$set":{"next_attempt_at":mongodb::bson::Bson::Null}}).await.unwrap();
    assert!(f.manager.observe(&deferred).await.is_err());
    assert_eq!(current(&f).await.pvc_uid, bound.pvc_uid);
    let requests = f.server.received_requests().await.unwrap();
    let deletion = requests
        .iter()
        .find(|request| {
            request.method.as_str() == "DELETE" && request.url.path() == sandbox_path(&deleting)
        })
        .expect("storage-pending cleanup must reach the original Sandbox DELETE");
    assert_eq!(
        deletion.body_json::<Value>().unwrap()["preconditions"]["uid"],
        json!(bound.sandbox_uid),
        "cleanup must retain the original Sandbox identity"
    );
    assert_slot_retained(&f).await;
}

#[tokio::test]
async fn manager_superseded_create_effect_never_restarts_a_deleting_machine() {
    let f = fixture("mgr_superseded_effect").await;
    let deleting = delete_request(&f, &f.machine).await;
    f.manager.apply_effect(&f.effect).await.unwrap();
    assert!(f.server.received_requests().await.unwrap().is_empty());
    assert_eq!(
        current(&f).await.active_operation_id,
        deleting.active_operation_id
    );
    assert_eq!(current(&f).await.resource_state, ResourceState::Deleting);
}

#[tokio::test]
async fn manager_orphan_inventory_records_investigation_and_never_deletes_data() {
    let f = fixture("mgr_orphan_inventory").await;
    let mut orphan = f.machine.clone();
    orphan.node_id = uuid::Uuid::new_v4().to_string();
    orphan.runtime_generation = 1;
    orphan.credential_epoch = 1;
    let uid = uuid::Uuid::new_v4().to_string();
    Mock::given(method("GET"))
        .and(path(
            "/apis/agents.x-k8s.io/v1beta1/namespaces/nyxid-machine/sandboxes",
        ))
        .and(query_param("labelSelector", "nyxid.dev/managed=true"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"items":[sandbox(&orphan, &uid)]})),
        )
        .mount(&f.server)
        .await;
    for resource in ["pods", "persistentvolumeclaims"] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/namespaces/nyxid-machine/{resource}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[]})))
            .mount(&f.server)
            .await;
    }
    f.manager.inventory().await.unwrap();
    f.manager.inventory().await.unwrap();
    let rows = f.db.collection::<Document>("machine_orphan_inventory");
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 1);
    let row = rows
        .find_one(doc! {"sandbox_uid":&uid})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.get_str("state").unwrap(), "investigation_required");
    assert!(
        f.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.method.as_str() == "GET")
    );
    assert_slot_retained(&f).await;
}

fn controlled_allocation(machine: &ManagedMachine, kind: &str, sandbox_uid: &str) -> Value {
    let mut object = sandbox(machine, sandbox_uid);
    let (name, uid) = if kind == "Pod" {
        ("node".to_owned(), machine.pod_uid.clone())
    } else {
        (
            machine
                .pvc_name
                .clone()
                .unwrap_or_else(|| "workspace".into()),
            machine.pvc_uid.clone(),
        )
    };
    object["kind"] = json!(kind);
    object["apiVersion"] = json!("v1");
    object["metadata"]["name"] = json!(name);
    object["metadata"]["uid"] = json!(uid.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()));
    object["metadata"]["ownerReferences"] = json!([{"apiVersion":"agents.x-k8s.io/v1beta1","kind":"Sandbox","name":machine.sandbox_name,"controller":true,"uid":sandbox_uid}]);
    // An unrelated secret-bearing field must never enter an investigation DTO.
    object["spec"] = json!({"containers":[{"env":[{"name":"TOKEN","value":"fixture-secret-not-in-diagnostics"}]}]});
    object
}

async fn inventory_fixture(
    server: &MockServer,
    sandboxes: Vec<Value>,
    pods: Vec<Value>,
    pvcs: Vec<Value>,
) {
    for (path, items) in [
        (
            "/apis/agents.x-k8s.io/v1beta1/namespaces/nyxid-machine/sandboxes",
            sandboxes,
        ),
        ("/api/v1/namespaces/nyxid-machine/pods", pods),
        (
            "/api/v1/namespaces/nyxid-machine/persistentvolumeclaims",
            pvcs,
        ),
    ] {
        Mock::given(method("GET"))
            .and(wiremock::matchers::path(path))
            .and(query_param("labelSelector", "nyxid.dev/managed=true"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":items})))
            .mount(server)
            .await;
    }
}

#[tokio::test]
async fn manager_inventory_finds_pod_and_pvc_after_sandbox_disappears_without_cleanup() {
    use crate::services::remote_machine_events as events;
    let f = fixture("mgr_inventory_missing_sandbox").await;
    let bound = bind_runtime(&f).await;
    let sandbox_uid = bound.sandbox_uid.as_deref().unwrap();
    inventory_fixture(
        &f.server,
        vec![],
        vec![controlled_allocation(&bound, "Pod", sandbox_uid)],
        vec![controlled_allocation(
            &bound,
            "PersistentVolumeClaim",
            sandbox_uid,
        )],
    )
    .await;
    f.manager.inventory().await.unwrap();
    let first = events::list_investigations(&f.db, None, None)
        .await
        .unwrap();
    assert_eq!(first.rows.len(), 2);
    for row in &first.rows {
        assert_eq!(row.get_str("reason"), Ok("resource_sandbox_missing"));
        assert_eq!(row.get_str("machine_id"), Ok(bound.node_id.as_str()));
        assert_eq!(row.get_str("sandbox_uid"), Ok(sandbox_uid));
        assert!(
            !serde_json::to_string(row)
                .unwrap()
                .contains("fixture-secret")
        );
    }
    f.manager.inventory().await.unwrap();
    let repeated = events::list_investigations(&f.db, None, None)
        .await
        .unwrap();
    assert_eq!(repeated.rows.len(), 2);
    assert_eq!(
        first
            .rows
            .iter()
            .map(|row| row.get_str("_id").unwrap())
            .collect::<Vec<_>>(),
        repeated
            .rows
            .iter()
            .map(|row| row.get_str("_id").unwrap())
            .collect::<Vec<_>>()
    );
    let retained = current(&f).await;
    assert_eq!(retained.pvc_uid, bound.pvc_uid);
    assert_eq!(retained.resource_state, bound.resource_state);
    assert_slot_retained(&f).await;
    assert!(
        f.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|request| request.method.as_str() == "GET")
    );
}

#[tokio::test]
async fn manager_inventory_preserves_exact_paused_workspace_without_a_sandbox() {
    let f = fixture("mgr_inventory_paused_pvc").await;
    let bound = bind_runtime(&f).await;
    f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&bound.node_id},
            doc! {"$set":{"resource_state":"paused","writer_admitted":false}},
        )
        .await
        .unwrap();
    inventory_fixture(
        &f.server,
        vec![],
        vec![],
        vec![controlled_allocation(
            &bound,
            "PersistentVolumeClaim",
            bound.sandbox_uid.as_deref().unwrap(),
        )],
    )
    .await;
    f.manager.inventory().await.unwrap();
    f.manager.inventory().await.unwrap();
    assert_eq!(
        f.db.collection::<Document>(crate::services::remote_machine_events::ORPHAN_INVENTORY)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    let retained = current(&f).await;
    assert_eq!(retained.resource_state, ResourceState::Paused);
    assert_eq!(retained.pvc_uid, bound.pvc_uid);
    assert!(!retained.writer_admitted);
    assert_slot_retained(&f).await;
    assert!(
        f.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|request| request.method.as_str() == "GET")
    );
}

#[tokio::test]
async fn manager_inventory_flags_unbound_and_untrusted_resources_without_adopting_them() {
    use crate::services::remote_machine_events as events;
    let f = fixture("mgr_inventory_unbound_untrusted").await;
    let mut allocation = f.machine.clone();
    allocation.runtime_generation = 1;
    allocation.credential_epoch = 1;
    let uid = uuid::Uuid::new_v4().to_string();
    let unbound = controlled_allocation(&allocation, "Pod", &uid);
    let mut forged = controlled_allocation(&allocation, "Pod", &uid);
    forged["metadata"]["labels"]["nyxid.dev/operation-id"] =
        json!(uuid::Uuid::new_v4().to_string());
    let mut malformed = controlled_allocation(&allocation, "PersistentVolumeClaim", &uid);
    malformed["metadata"]["uid"] = json!("invalid-secret-bearing-uid");
    malformed["metadata"]["labels"]["nyxid.dev/owner-id"] = json!("untrusted-owner");
    inventory_fixture(&f.server, vec![], vec![unbound, forged], vec![malformed]).await;
    f.manager.inventory().await.unwrap();
    f.manager.inventory().await.unwrap();
    let rows = events::list_investigations(&f.db, None, None)
        .await
        .unwrap()
        .rows;
    let reasons = rows
        .iter()
        .map(|row| row.get_str("reason").unwrap())
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        reasons,
        std::collections::HashSet::from([
            "allocated_resource_unbound",
            "resource_intent_unmatched",
            "resource_metadata_untrusted"
        ])
    );
    assert!(
        !serde_json::to_string(&rows)
            .unwrap()
            .contains("secret-bearing")
    );
    let retained = current(&f).await;
    assert!(
        retained.pod_uid.is_none() && retained.pvc_uid.is_none() && retained.sandbox_uid.is_none()
    );
    assert_slot_retained(&f).await;
}

#[tokio::test]
async fn manager_inventory_live_durable_intent_explains_allocation_awaiting_binding() {
    let f = fixture("mgr_inventory_live_unbound").await;
    let mut allocation = f.machine.clone();
    allocation.runtime_generation = 1;
    allocation.credential_epoch = 1;
    let uid = uuid::Uuid::new_v4().to_string();
    inventory_fixture(
        &f.server,
        vec![sandbox(&allocation, &uid)],
        vec![controlled_allocation(&allocation, "Pod", &uid)],
        vec![controlled_allocation(
            &allocation,
            "PersistentVolumeClaim",
            &uid,
        )],
    )
    .await;
    f.manager.inventory().await.unwrap();
    assert_eq!(
        f.db.collection::<Document>(crate::services::remote_machine_events::ORPHAN_INVENTORY)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    // Inventory does not adopt the allocation, admit a writer, or replace the
    // ordinary Sandbox effect/observation transaction.
    let retained = current(&f).await;
    assert!(
        retained.sandbox_uid.is_none() && retained.pvc_uid.is_none() && !retained.writer_admitted
    );
}

#[tokio::test]
async fn manager_inventory_rejects_different_owner_and_resource_uids_for_paused_pvc() {
    use crate::services::remote_machine_events as events;
    let f = fixture("mgr_inventory_paused_uid_mismatch").await;
    let bound = bind_runtime(&f).await;
    f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&bound.node_id},
            doc! {"$set":{"resource_state":"paused","writer_admitted":false}},
        )
        .await
        .unwrap();
    let wrong_owner = controlled_allocation(
        &bound,
        "PersistentVolumeClaim",
        &uuid::Uuid::new_v4().to_string(),
    );
    let mut wrong_resource = controlled_allocation(
        &bound,
        "PersistentVolumeClaim",
        bound.sandbox_uid.as_deref().unwrap(),
    );
    wrong_resource["metadata"]["uid"] = json!(uuid::Uuid::new_v4().to_string());
    inventory_fixture(&f.server, vec![], vec![], vec![wrong_owner, wrong_resource]).await;
    f.manager.inventory().await.unwrap();
    let rows = events::list_investigations(&f.db, None, None)
        .await
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 2);
    let reasons = rows
        .iter()
        .map(|row| row.get_str("reason").unwrap())
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(
        reasons,
        std::collections::HashSet::from(["resource_owner_uid_unmatched", "resource_uid_unmatched"])
    );
    assert_eq!(current(&f).await.pvc_uid, bound.pvc_uid);
}

#[tokio::test]
async fn manager_inventory_operator_pages_remain_bounded_and_escalation_replays_once() {
    use crate::services::remote_machine_events as events;
    let f = fixture("mgr_inventory_operator_pages").await;
    let rows = f.db.collection::<Document>(events::ORPHAN_INVENTORY);
    let at = mongodb::bson::DateTime::from_chrono(Utc::now() - chrono::Duration::hours(25));
    for _ in 0..103 {
        let uid = uuid::Uuid::new_v4().to_string();
        events::record_investigation(
            &f.db,
            events::InvestigationIdentity {
                kind: "Pod",
                namespace: "nyxid-machine".into(),
                name: Some("retained".into()),
                resource_uid: Some(uid.clone()),
                sandbox_uid: None,
                machine_id: None,
                owner_id: None,
                operation_id: None,
                identity_hash: uid,
            },
            "resource_machine_unmatched",
        )
        .await
        .unwrap();
    }
    rows.update_many(doc! {}, doc! {"$set":{"created_at":at}})
        .await
        .unwrap();
    let first = events::list_investigations(&f.db, None, Some(u32::MAX))
        .await
        .unwrap();
    assert_eq!(first.rows.len(), 100);
    assert!(first.next_cursor.is_some());
    rows.update_many(
        doc! {},
        doc! {"$set":{"last_seen_at":mongodb::bson::DateTime::now()}},
    )
    .await
    .unwrap();
    let second = events::list_investigations(&f.db, first.next_cursor.as_deref(), Some(100))
        .await
        .unwrap();
    assert_eq!(second.rows.len(), 3);
    assert!(second.next_cursor.is_none());
    let ids = first
        .rows
        .iter()
        .chain(second.rows.iter())
        .map(|row| row.get_str("_id").unwrap())
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(ids.len(), 103);
    assert!(
        events::list_investigations(&f.db, Some("not-a-cursor"), None)
            .await
            .is_err()
    );
    let now = Utc::now();
    events::sweep(&f.db, now).await.unwrap();
    assert_eq!(
        rows.count_documents(
            doc! {"operator_escalated_at":mongodb::bson::DateTime::from_chrono(now)}
        )
        .await
        .unwrap(),
        103
    );
    events::sweep(&f.db, now + chrono::Duration::minutes(1))
        .await
        .unwrap();
    assert_eq!(
        rows.count_documents(
            doc! {"operator_escalated_at":mongodb::bson::DateTime::from_chrono(now)}
        )
        .await
        .unwrap(),
        103
    );
    assert_eq!(
        rows.count_documents(doc! {"state":"investigation_required"})
            .await
            .unwrap(),
        103
    );
}

#[tokio::test]
async fn manager_timeline_owner_filter_and_expiry_do_not_prune_machine_or_internal_operation() {
    use crate::services::{
        remote_machine_events as events, remote_machine_operation_service as operations,
    };
    let f = fixture("mgr_timeline_retention").await;
    let mut operation =
        operations::get_operation(&f.db, &f.machine.owner_id, &f.effect.operation_id)
            .await
            .unwrap()
            .unwrap();
    events::record(
        &f.db,
        &operation,
        "accepted",
        "Lifecycle operation accepted",
        true,
    )
    .await
    .unwrap();
    events::record(
        &f.db,
        &operation,
        "accepted",
        "Lifecycle operation accepted",
        true,
    )
    .await
    .unwrap();
    let own = events::list(&f.db, &f.machine.owner_id, &f.machine.node_id, None)
        .await
        .unwrap();
    assert_eq!(own.len(), 1);
    let safe = serde_json::to_value(&own[0]).unwrap();
    for forbidden in [
        "owner_id",
        "expires_at",
        "auth_token",
        "signing_secret",
        "command",
        "stdout",
        "ciphertext",
    ] {
        assert!(safe.get(forbidden).is_none());
    }
    assert!(
        events::list(
            &f.db,
            &uuid::Uuid::new_v4().to_string(),
            &f.machine.node_id,
            None
        )
        .await
        .unwrap()
        .is_empty()
    );
    let terminal = Utc::now() - chrono::Duration::days(89);
    operation.terminal_at = Some(terminal);
    f.db.collection::<Document>(crate::models::remote_machine_operation::COLLECTION_NAME)
        .update_one(doc! {"_id": &operation.id}, doc! {"$set":{"terminal_at":mongodb::bson::DateTime::from_chrono(terminal),"state":"succeeded"}})
        .await.unwrap();
    events::sweep(&f.db, Utc::now()).await.unwrap();
    assert!(
        !events::list(&f.db, &f.machine.owner_id, &f.machine.node_id, None)
            .await
            .unwrap()
            .is_empty()
    );
    events::sweep(&f.db, Utc::now() + chrono::Duration::days(2))
        .await
        .unwrap();
    assert_eq!(
        f.db.collection::<Document>(crate::models::remote_machine_event::COLLECTION_NAME)
            .count_documents(doc! {"operation_id":&operation.id})
            .await
            .unwrap(),
        0
    );
    assert!(
        operations::get_operation(&f.db, &f.machine.owner_id, &operation.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        lifecycle::get_machine(&f.db, &f.machine.owner_id, &f.machine.node_id)
            .await
            .unwrap()
            .is_some()
    );
    assert_slot_retained(&f).await;
}

#[tokio::test]
async fn manager_overdue_cleanup_notifies_once_and_preserves_pending_resources() {
    use crate::services::{
        remote_machine_events as events, remote_machine_operation_service as operations,
    };
    let f = fixture("mgr_overdue_cleanup").await;
    let deleting = delete_request(&f, &f.machine).await;
    let operation_id = deleting.active_operation_id.as_deref().unwrap();
    let accepted = Utc::now() - chrono::Duration::hours(25);
    f.db.collection::<Document>(crate::models::remote_machine_operation::COLLECTION_NAME)
        .update_one(
            doc! {"_id":operation_id},
            doc! {"$set":{"created_at":mongodb::bson::DateTime::from_chrono(accepted)}},
        )
        .await
        .unwrap();
    events::sweep(&f.db, Utc::now()).await.unwrap();
    events::sweep(&f.db, Utc::now()).await.unwrap();
    let operation = operations::get_operation(&f.db, &f.machine.owner_id, operation_id)
        .await
        .unwrap()
        .unwrap();
    assert!(operation.terminal_at.is_none());
    assert!(operation.error_code.is_none());
    assert_eq!(f.db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
        .count_documents(doc!{"event_type":"machine_cleanup_overdue_operator_action","event_data.operation_id":operation_id})
        .await.unwrap(),1);
    let timeline = events::list(&f.db, &f.machine.owner_id, &f.machine.node_id, None)
        .await
        .unwrap();
    assert_eq!(
        timeline
            .iter()
            .filter(|event| event.kind == "cleanup_overdue" && event.notification)
            .count(),
        1
    );
    assert_eq!(current(&f).await.resource_state, ResourceState::Deleting);
    assert_slot_retained(&f).await;
}

#[tokio::test]
async fn manager_ready_requires_native_running_and_current_wss_with_fixed_capabilities() {
    use crate::services::remote_machine_manager::mark_runtime_online;
    let f = fixture("mgr_ready_handshake").await;
    let bound = bind_runtime(&f).await;
    let mut stopped = bound.clone();
    let observation = stopped.native_observation.as_mut().unwrap();
    observation.running = false;
    observation.suspended = true;
    observation.stop_confirmed = true;
    assert!(
        crate::services::remote_machine_native::activate(&f.db, &stopped)
            .await
            .is_err()
    );
    crate::services::remote_machine_native::activate(&f.db, &bound)
        .await
        .unwrap();
    assert_ne!(current(&f).await.resource_state, ResourceState::Ready);
    let delivery_id = uuid::Uuid::new_v4().to_string();
    lifecycle::accept_bootstrap_delivery(
        &f.db,
        &bound.node_id,
        bound.runtime_generation,
        bound.credential_epoch,
        &delivery_id,
        "local-sealed-delivery-digest",
    )
    .await
    .unwrap();
    let binding = nyxid_machine::managed::Binding {
        node_id: bound.node_id.clone(),
        sandbox_uid: bound.sandbox_uid.clone().unwrap(),
        pod_uid: bound.pod_uid.clone().unwrap(),
        runtime_generation: bound.runtime_generation as u64,
        credential_epoch: bound.credential_epoch as u64,
        writer_fence: bound.writer_fence.clone(),
        operation_id: bound.active_operation_id.clone().unwrap(),
        delivery_id,
    };
    let connection = uuid::Uuid::new_v4().to_string();
    // A native running observation alone cannot complete provisioning.
    assert!(
        mark_runtime_online(&f.db, &bound.node_id, &binding, &connection)
            .await
            .is_err()
    );
    let profile = nyxid_machine::MachineProfile {
        version: nyxid_machine::PROTOCOL_VERSION,
        runtime_id: uuid::Uuid::new_v4().to_string(),
        shell: true,
        files: true,
        browser: Some(false),
        roots: vec!["/workspace".into()],
        authority_versions: vec![nyxid_machine::authority::VERSION],
        commands_isolated: Some(true),
        os: "linux".into(),
        arch: "aarch64".into(),
        ..Default::default()
    };
    let now = Utc::now();
    let lease = doc! {
        "instance_name":"local-manager-test", "generation_id":uuid::Uuid::new_v4().to_string(),
        "connection_id":&connection,"internal_base_url":"http://127.0.0.1",
        "claimed_at":mongodb::bson::DateTime::from_chrono(now),
        "renewed_at":mongodb::bson::DateTime::from_chrono(now),
        "expires_at":mongodb::bson::DateTime::from_chrono(now+chrono::Duration::minutes(5)),
        "capabilities_resolved":true,
    };
    let nodes =
        f.db.collection::<Document>(crate::models::node::COLLECTION_NAME);
    nodes
        .update_one(
            doc! {"_id":&bound.node_id},
            doc! {"$set":{
                "is_active":true,"status":"online","connection_owner":lease,
                "machine":mongodb::bson::to_bson(&profile).unwrap(),
            }},
        )
        .await
        .unwrap();
    let mut stale = binding.clone();
    stale.credential_epoch += 1;
    assert!(
        mark_runtime_online(&f.db, &bound.node_id, &stale, &connection)
            .await
            .is_err()
    );
    assert!(
        mark_runtime_online(&f.db, &bound.node_id, &binding, "another-connection")
            .await
            .is_err()
    );
    nodes
        .update_one(
            doc! {"_id":&bound.node_id},
            doc! {"$set":{"machine.commands_isolated":false}},
        )
        .await
        .unwrap();
    assert!(
        mark_runtime_online(&f.db, &bound.node_id, &binding, &connection)
            .await
            .is_err()
    );
    nodes
        .update_one(
            doc! {"_id":&bound.node_id},
            doc! {"$set":{"machine.commands_isolated":true}},
        )
        .await
        .unwrap();
    mark_runtime_online(&f.db, &bound.node_id, &binding, &connection)
        .await
        .unwrap();
    assert_eq!(current(&f).await.resource_state, ResourceState::Ready);
    nodes.update_one(doc! {"_id":&bound.node_id}, doc! {"$set":{"connection_owner.expires_at":mongodb::bson::DateTime::from_chrono(now-chrono::Duration::seconds(1))}}).await.unwrap();
    assert!(
        mark_runtime_online(&f.db, &bound.node_id, &binding, &connection)
            .await
            .is_err()
    );
}

async fn action_request(
    f: &Fixture,
    machine: &ManagedMachine,
    action: LifecycleAction,
) -> ManagedMachine {
    Box::pin(lifecycle::request_action(
        &f.db,
        lifecycle::LifecycleRequest {
            owner_id: machine.owner_id.clone(),
            machine_id: machine.node_id.clone(),
            action,
            expected_revision: Some(machine.revision),
            idempotency_key: uuid::Uuid::new_v4().to_string(),
            request_body: json!({"action":action.as_str(),"revision":machine.revision,"policy_version":crate::models::remote_machine::POLICY_VERSION,"data_policy_version":crate::models::remote_machine::DATA_POLICY_VERSION,"acknowledge_shared_environment":true,"acknowledge_data_loss":true}),
            now: None,
        },
    ))
    .await
    .unwrap()
    .machine
}

async fn mount_bound_resources(f: &Fixture, machine: &ManagedMachine, suspended: bool) {
    mount_bound_resources_with_readiness(f, machine, suspended, true).await;
}

async fn mount_bound_resources_with_readiness(
    f: &Fixture,
    machine: &ManagedMachine,
    suspended: bool,
    ready: bool,
) {
    let uid = machine.sandbox_uid.as_deref().unwrap();
    let mut object = sandbox(machine, uid);
    if machine.delete_suspension_operation_id == machine.active_operation_id
        && let Some(generation) = machine.delete_suspension_generation
    {
        object["metadata"]["generation"] = json!(generation);
        for condition in object["status"]["conditions"].as_array_mut().unwrap() {
            condition["observedGeneration"] = json!(generation);
        }
    }
    object["status"]["conditions"][0]["status"] =
        json!(if ready && !suspended { "True" } else { "False" });
    object["status"]["conditions"][0]["reason"] = json!(if suspended {
        "SandboxSuspended"
    } else if ready {
        "DependenciesReady"
    } else {
        "DependenciesNotReady"
    });
    object["status"]["conditions"][1]["status"] = json!(if suspended { "True" } else { "False" });
    object["status"]["conditions"][1]["reason"] = json!(if suspended {
        "PodTerminated"
    } else {
        "NotSuspended"
    });
    object["status"]["conditions"][1]["message"] = json!(if suspended {
        "Pod has been terminated. Sandbox is suspended"
    } else {
        "Sandbox is not suspended"
    });
    object["spec"]["operatingMode"] = json!(if suspended { "Suspended" } else { "Running" });
    if suspended {
        object["spec"]
            .as_object_mut()
            .unwrap()
            .remove("shutdownTime");
    }
    Mock::given(method("GET"))
        .and(path(sandbox_path(machine)))
        .respond_with(ResponseTemplate::new(200).set_body_json(object))
        .mount(&f.server)
        .await;
    mount_owned_resources(f, machine, suspended).await;
}

async fn mount_owned_resources(f: &Fixture, machine: &ManagedMachine, suspended: bool) {
    let uid = machine.sandbox_uid.as_deref().unwrap();
    let node_name = machine
        .native_node_name
        .as_deref()
        .unwrap_or("fixture-node");
    let pod_name = machine.native_pod_name.as_deref().unwrap_or("node");
    let pvc_name = machine.pvc_name.as_deref().unwrap_or("workspace");
    let pv_name = machine.native_pv_name.as_deref().unwrap_or("workspace-pv");
    for (resource, kind, name, resource_uid) in [
        ("pods", "Pod", pod_name, machine.pod_uid.as_deref()),
        (
            "persistentvolumeclaims",
            "PersistentVolumeClaim",
            pvc_name,
            machine.pvc_uid.as_deref(),
        ),
    ] {
        let object = resource_uid.filter(|_| resource != "pods" || !suspended).map(|resource_uid| {
            let mut object = controlled_allocation(machine, kind, uid);
            object["metadata"]["name"] = json!(name);
            object["metadata"]["uid"] = json!(resource_uid);
            object["spec"] = if resource == "pods" {
                json!({"nodeName":node_name,"containers":[{"name":"node"}],
                    "volumes":[{"name":"workspace","persistentVolumeClaim":{"claimName":pvc_name}}]})
            } else { json!({"volumeName":pv_name}) };
            object["status"] = json!({"phase":if resource == "pods" {"Running"} else {"Bound"}});
            object
        });
        let items: Vec<_> = object
            .iter()
            .cloned()
            .map(|mut item| {
                let fields = item.as_object_mut().unwrap();
                fields.remove("kind");
                fields.remove("apiVersion");
                item
            })
            .collect();
        if resource == "pods" {
            Mock::given(method("GET"))
                .and(path("/api/v1/pods"))
                .respond_with(ResponseTemplate::new(403))
                .mount(&f.server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/namespaces/nyxid-machine/{resource}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"kind":format!("{kind}List"),"apiVersion":"v1","metadata":{"resourceVersion":"17"},"items":items})))
            .mount(&f.server)
            .await;
        let response = object.map_or_else(
            || ResponseTemplate::new(404),
            |object| ResponseTemplate::new(200).set_body_json(object),
        );
        Mock::given(method("GET"))
            .and(path(format!(
                "/api/v1/namespaces/nyxid-machine/{resource}/{name}"
            )))
            .respond_with(response)
            .mount(&f.server)
            .await;
    }
    Mock::given(method("GET")).and(path(format!("/api/v1/nodes/{node_name}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "metadata":{"name":node_name,"uid":machine.native_node_uid.as_deref().unwrap_or(&machine.node_id),"resourceVersion":"9"},
            "status":{"conditions":[{"type":"Ready","status":"True","lastHeartbeatTime":Utc::now().to_rfc3339()}],
                "nodeInfo":{"containerRuntimeVersion":"containerd://2.0-fixture"}}
        }))).mount(&f.server).await;
    Mock::given(method("GET")).and(path(format!("/apis/coordination.k8s.io/v1/namespaces/kube-node-lease/leases/{node_name}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "kind":"Lease","apiVersion":"coordination.k8s.io/v1",
            "metadata":{"name":node_name,"namespace":"kube-node-lease","uid":"lease-uid","resourceVersion":"10",
                "ownerReferences":[{"apiVersion":"v1","kind":"Node","name":node_name,"uid":machine.native_node_uid.as_deref().unwrap_or(&machine.node_id)}]},
            "spec":{"holderIdentity":node_name,"renewTime":Utc::now().to_rfc3339(),"leaseDurationSeconds":40}
        }))).mount(&f.server).await;
    Mock::given(method("GET")).and(path("/api/v1/persistentvolumes"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "kind":"PersistentVolumeList","apiVersion":"v1","metadata":{"resourceVersion":"17"},"items":[{
                "metadata":{"name":pv_name,"uid":machine.native_pv_uid.as_deref().unwrap_or(&machine.node_id),"resourceVersion":"13"},
                "spec":{"claimRef":{"uid":machine.pvc_uid,"name":pvc_name,"namespace":machine.sandbox_namespace},"persistentVolumeReclaimPolicy":"Delete"},"status":{"phase":"Bound"}
            }]
        }))).mount(&f.server).await;
    Mock::given(method("GET")).and(path("/apis/storage.k8s.io/v1/volumeattachments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"kind":"VolumeAttachmentList","apiVersion":"storage.k8s.io/v1","metadata":{"resourceVersion":"17"},"items":[]})))
        .mount(&f.server).await;
    Mock::given(method("GET")).and(path(format!("/api/v1/persistentvolumes/{pv_name}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "metadata":{"name":pv_name,"uid":machine.native_pv_uid.as_deref().unwrap_or(&machine.node_id),"resourceVersion":"13"},
            "spec":{"claimRef":{"uid":machine.pvc_uid,"name":pvc_name,"namespace":machine.sandbox_namespace},
                "persistentVolumeReclaimPolicy":"Delete"},"status":{"phase":"Bound"}
        }))).mount(&f.server).await;
}

#[tokio::test]
async fn manager_cancelled_tick_drops_inflight_native_api_observation() {
    use std::time::Duration;
    use tokio::{io::AsyncReadExt, net::TcpListener, sync::oneshot};

    let mut f = fixture("mgr_native_observation_cancel").await;
    let bound = bind_runtime(&f).await;
    // Skip only fixture effects already represented by its persisted allocation.
    f.db.collection::<Document>(OUTBOX)
        .update_many(
            doc! {"machine_id":&bound.node_id},
            doc! {"$set":{"state":"applied"}},
        )
        .await
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    f.manager.api = SandboxApi::new(
        format!("http://{}", listener.local_addr().unwrap())
            .parse()
            .unwrap(),
        None,
    )
    .unwrap();
    let (entered_tx, entered_rx) = oneshot::channel();
    let (closed_tx, closed_rx) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buffer = [0_u8; 4096];
        let read = stream.read(&mut buffer).await.unwrap();
        let _ = entered_tx.send(String::from_utf8_lossy(&buffer[..read]).to_string());
        // Deliberately return no HTTP response. Dropping the actual reqwest
        // observation future must close this in-flight TCP request.
        let read = stream.read(&mut buffer).await;
        let _ = closed_tx.send(read);
    });
    let manager = f.manager.clone();
    let tick = tokio::spawn(async move { manager.tick().await });
    let entered = tokio::time::timeout(Duration::from_secs(10), entered_rx).await;
    tick.abort();
    let cancelled = tick.await;
    let closed = tokio::time::timeout(Duration::from_secs(5), closed_rx).await;
    server.abort();
    let _ = server.await;
    let request = entered.expect("tick did not reach native API").unwrap();
    assert!(request.starts_with("GET "));
    assert!(request.contains(&sandbox_path(&bound)));
    assert!(cancelled.unwrap_err().is_cancelled());
    assert!(matches!(
        closed
            .expect("cancelled tick retained native HTTP request")
            .unwrap(),
        Ok(0) | Err(_)
    ));
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn manager_native_running_can_bootstrap_before_startup_probe_ready() {
    let f = fixture("mgr_bootstrap_before_ready").await;
    let bound = bind_runtime(&f).await;
    mount_bound_resources_with_readiness(&f, &bound, false, false).await;
    // Current applied generation + owned Pod/PVC + healthy Node and exact
    // native cutoff admit controlled bootstrap before the application probe.
    f.manager.observe(&bound).await.unwrap();
    let admitted = current(&f).await;
    assert!(lifecycle::runtime_fence_allows_bootstrap(&admitted));
    assert_ne!(admitted.resource_state, ResourceState::Ready);
    assert!(admitted.native_observation.as_ref().unwrap().running);
    // Commercial Ready still requires the authenticated WSS capability report.
    assert!(
        !lifecycle::runtime_fence_allows_writer(
            &f.db,
            &admitted.node_id,
            admitted.runtime_generation,
            admitted.credential_epoch,
            &admitted.writer_fence,
        )
        .await
        .unwrap()
    );
}

#[tokio::test]
async fn manager_automatic_replacement_is_quarantined_without_adopting_old_jobs() {
    for state in [ResourceState::Ready, ResourceState::Degraded] {
        let f = fixture("mgr_automatic_replacement").await;
        let bound = bind_runtime(&f).await;
        f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&bound.node_id},
                doc! {"$set":{"resource_state":state.as_str()}},
            )
            .await
            .unwrap();
        let predecessor = current(&f).await;
        let mut replacement = predecessor.clone();
        replacement.pod_uid = Some(uuid::Uuid::new_v4().to_string());
        mount_bound_resources(&f, &replacement, false).await;
        assert!(f.manager.observe(&predecessor).await.is_err());
        assert_eq!(
            current(&f).await.runtime_generation,
            predecessor.runtime_generation
        );
        // Revision4 explicitly forbids automatic successor writers when the
        // old instance became indeterminate. Repeated healthy replacement
        // observations cannot clear the durable uncertainty latch.
        assert!(f.manager.observe(&predecessor).await.is_err());
        let retained = current(&f).await;
        assert_eq!(retained.runtime_generation, predecessor.runtime_generation);
        assert_eq!(retained.credential_epoch, predecessor.credential_epoch);
        assert_eq!(retained.pod_uid, predecessor.pod_uid);
        assert_eq!(retained.pvc_uid, predecessor.pvc_uid);
        assert_eq!(
            retained.native_uncertainty.as_deref(),
            Some("unexpected_pod_replacement")
        );
        assert!(!retained.writer_admitted);
        assert!(!lifecycle::runtime_fence_allows_bootstrap(&retained));
        assert_slot_retained(&f).await;
    }
}

#[tokio::test]
async fn manager_pending_resume_cannot_repair_running_without_predecessor_stop() {
    let f = fixture("mgr_resume_requires_stop").await;
    let bound = bind_runtime(&f).await;
    f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&bound.node_id},
            doc! {"$set":{"resource_state":"stopping"}},
        )
        .await
        .unwrap();
    let stopping = current(&f).await;
    mount_bound_resources(&f, &stopping, true).await;
    f.manager.observe(&stopping).await.unwrap();
    let paused = current(&f).await;
    assert_eq!(paused.resource_state, ResourceState::Paused);
    let resuming = action_request(&f, &paused, LifecycleAction::Resume).await;
    // A corrupted/legacy missing stop row is not permission to write. This
    // case tests pending recovery, not a claim that missing evidence is normal.
    f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&resuming.node_id},
            doc! {"$unset":{"native_observation":""}},
        )
        .await
        .unwrap();
    let resuming = current(&f).await;
    f.server.reset().await;
    mount_bound_resources(&f, &resuming, false).await;
    let mut suspended = sandbox(&resuming, resuming.sandbox_uid.as_deref().unwrap());
    suspended["spec"]["operatingMode"] = json!("Suspended");
    suspended["spec"]
        .as_object_mut()
        .unwrap()
        .remove("shutdownTime");
    suspended["status"]["conditions"][0]["status"] = json!("False");
    suspended["status"]["conditions"][0]["reason"] = json!("SandboxSuspended");
    suspended["status"]["conditions"][1]["status"] = json!("False");
    suspended["status"]["conditions"][1]["reason"] = json!("PodTerminating");
    suspended["status"]["conditions"][1]["message"] =
        json!("Pod is terminating. Sandbox is suspending");
    Mock::given(method("PATCH"))
        .and(path(sandbox_path(&resuming)))
        .respond_with(ResponseTemplate::new(200).set_body_json(suspended))
        .expect(1)
        .mount(&f.server)
        .await;
    assert!(f.manager.observe(&resuming).await.is_err());
    let after = current(&f).await;
    assert_eq!(after.runtime_generation, bound.runtime_generation);
    assert_eq!(after.credential_epoch, bound.credential_epoch);
    assert!(!after.writer_admitted);
    let requests = f.server.received_requests().await.unwrap();
    let patches: Vec<_> = requests
        .iter()
        .filter(|r| r.method.as_str() == "PATCH")
        .collect();
    assert_eq!(patches.len(), 1);
    assert_eq!(
        patches[0].body_json::<Value>().unwrap()["spec"]["operatingMode"],
        "Suspended"
    );
    assert_slot_retained(&f).await;
}

#[tokio::test]
async fn manager_never_submitted_delete_finishes_without_external_requests() {
    let f = fixture_with_rollout("mgr_unallocated_delete", true).await;
    disable_rollout(&f).await;
    let deleting = delete_request(&f, &f.machine).await;
    let effect =
        f.db.collection::<MachineEffectOutbox>(OUTBOX)
            .find_one(doc! {"operation_id":deleting.active_operation_id.as_deref().unwrap()})
            .await
            .unwrap()
            .unwrap();
    f.manager.apply_effect(&effect).await.unwrap();
    f.manager.observe(&deleting).await.unwrap();
    let deleted = current(&f).await;
    assert_eq!(deleted.resource_state, ResourceState::Deleted);
    assert_eq!(deleted.runtime_generation, 0);
    assert!(deleted.cleanup_evidence_digest.is_some());
    assert!(f.server.received_requests().await.unwrap().is_empty());
    let slot =
        f.db.collection::<MachineFreeSlot>(lifecycle::FREE_SLOTS)
            .find_one(doc! {"_id":&f.machine.owner_id})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(slot.state, FreeSlotState::Released);
    let audit =
        f.db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
            .find_one(doc! {"event_type":"machine_unallocated_delete_proven"})
            .await
            .unwrap()
            .unwrap();
    assert!(audit.get("seq").is_some());
    assert_eq!(
        audit
            .get_document("event_data")
            .unwrap()
            .get_str("proof")
            .unwrap(),
        "generation_zero_never_submitted"
    );
}

#[tokio::test]
async fn manager_historical_unconsented_delete_replay_retains_resources_and_safety_pauses() {
    for owner_state in ["admin_deleted", "absent", "eligible_again"] {
        let f = fixture(&format!("mgr_old_delete_{owner_state}")).await;
        let bound = bind_runtime(&f).await;
        let operation_id = bound.active_operation_id.as_deref().unwrap();
        // Seed the old account-safety shape without creating an owner Delete
        // acceptance audit. Reuse the fixture's durable operation/outbox:
        // bind_runtime intentionally leaves the Machine reconciling, so it
        // must not issue an unrelated owner Pause requiring Ready/Degraded.
        // This is a persisted replay, not new ingress.
        f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
            .update_one(
                doc! {"_id": &bound.node_id},
                doc! {"$set":{"resource_state":"deleting","stop_reason":"owner_not_found","cleanup_state":"pending"},"$unset":{"deletion_basis":""}},
            )
            .await
            .unwrap();
        f.db.collection::<Document>(crate::models::remote_machine_operation::COLLECTION_NAME)
            .update_one(
                doc! {"_id":operation_id},
                doc! {"$set":{"action":"delete","cleanup_state":"pending","idempotency_key_hash":"system:historical-account-delete"}},
            )
            .await
            .unwrap();
        f.db.collection::<Document>(OUTBOX)
            .update_one(
                doc! {"operation_id":operation_id},
                doc! {"$set":{"kind":"delete_sandbox","desired_mode":"suspended"}},
            )
            .await
            .unwrap();
        if owner_state == "absent" {
            f.db.collection::<Document>(crate::models::user::COLLECTION_NAME)
                .delete_one(doc! {"_id":&bound.owner_id})
                .await
                .unwrap();
        } else if owner_state == "admin_deleted" {
            f.db.collection::<Document>(crate::models::user::COLLECTION_NAME)
                .update_one(
                    doc! {"_id":&bound.owner_id},
                    doc! {"$set":{"is_active":false,"deletion_requested_at":mongodb::bson::DateTime::now()}},
                )
                .await
                .unwrap();
        }
        let effect =
            f.db.collection::<MachineEffectOutbox>(OUTBOX)
                .find_one(doc! {"operation_id":operation_id})
                .await
                .unwrap()
                .unwrap();
        for _ in 0..2 {
            let deleting = current(&f).await;
            for error in [
                f.manager.apply_effect(&effect).await.unwrap_err(),
                f.manager.observe(&deleting).await.unwrap_err(),
            ] {
                assert!(
                    error
                        .to_string()
                        .contains("machine_owner_deletion_basis_required")
                );
            }
            assert_slot_retained(&f).await;
            assert_eq!(current(&f).await.pvc_uid, bound.pvc_uid);
        }
        assert!(f.server.received_requests().await.unwrap().is_empty());
        assert_eq!(lifecycle::suspend_ineligible(&f.db).await.unwrap(), 1);
        let retained = current(&f).await;
        assert_eq!(retained.resource_state, ResourceState::Stopping);
        assert_eq!(
            retained.authorization_state,
            crate::models::remote_machine::AuthorizationState::Revoked
        );
        assert!(!retained.writer_admitted);
        assert_eq!(retained.pvc_uid, bound.pvc_uid);
        assert_ne!(retained.active_operation_id.as_deref(), Some(operation_id));
        assert_eq!(lifecycle::suspend_ineligible(&f.db).await.unwrap(), 0);
        f.manager.apply_effect(&effect).await.unwrap();
        assert!(f.server.received_requests().await.unwrap().is_empty());
        assert_slot_retained(&f).await;
    }
}

#[tokio::test]
async fn manager_missing_owner_basis_cannot_be_reconstructed_from_audit() {
    assert_missing_owner_basis_rejected(false).await;
}

#[tokio::test]
async fn manager_missing_owner_basis_with_pending_progress_stays_closed() {
    assert_missing_owner_basis_rejected(true).await;
}

async fn assert_missing_owner_basis_rejected(record_pending_progress: bool) {
    let f = fixture("mgr_legacy_owner_delete").await;
    let deleting = delete_request(&f, &f.machine).await;
    if record_pending_progress {
        f.manager
            .progress(
                deleting.active_operation_id.as_deref().unwrap(),
                "runtime_evidence_pending",
            )
            .await
            .unwrap();
    }
    f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&deleting.node_id},
            doc! {"$unset":{"deletion_basis":""}},
        )
        .await
        .unwrap();
    let effect =
        f.db.collection::<MachineEffectOutbox>(OUTBOX)
            .find_one(doc! {"operation_id":deleting.active_operation_id.as_deref().unwrap()})
            .await
            .unwrap()
            .unwrap();
    assert!(f.manager.apply_effect(&effect).await.is_err());
    let stored = current(&f).await;
    assert!(f.manager.observe(&stored).await.is_err());
    assert_eq!(stored.resource_state, ResourceState::Deleting);
    assert!(stored.deletion_basis.is_none());
    assert!(f.server.received_requests().await.unwrap().is_empty());
    assert_slot_retained(&f).await;
}

#[tokio::test]
async fn manager_staged_rekey_advances_once_and_successor_wss_cannot_skip_admission() {
    let f = fixture("mgr_staged_rekey").await;
    let bound = bind_runtime(&f).await;
    let rekeying = action_request(&f, &bound, LifecycleAction::Rekey).await;
    assert_eq!(rekeying.resource_state, ResourceState::Stopping);
    mount_bound_resources(&f, &rekeying, true).await;
    assert!(f.manager.observe(&rekeying).await.is_err());
    let successor = current(&f).await;
    assert_eq!(successor.runtime_generation, bound.runtime_generation + 1);
    assert_eq!(successor.credential_epoch, bound.credential_epoch + 1);
    assert_ne!(successor.writer_fence, bound.writer_fence);
    assert_eq!(successor.node_id, bound.node_id);
    assert_eq!(successor.sandbox_uid, bound.sandbox_uid);
    assert_eq!(successor.pvc_uid, bound.pvc_uid);
    assert!(successor.pod_uid.is_none());
    assert!(!successor.writer_admitted);
    let mut observed_successor = successor.clone();
    observed_successor.pod_uid = Some(uuid::Uuid::new_v4().to_string());
    // Repeating reconciliation cannot consume the old stop a second time.
    // The native successor first receives a finite desired runtime window.
    let successor = crate::services::remote_machine_runtime::mark_submission(&f.db, &successor)
        .await
        .unwrap();
    f.server.reset().await;
    observed_successor.native_run_not_after = successor.native_run_not_after;
    mount_bound_resources(&f, &observed_successor, false).await;
    f.manager.observe(&successor).await.unwrap();
    let after = current(&f).await;
    assert_eq!(after.runtime_generation, successor.runtime_generation);
    assert_eq!(after.credential_epoch, successor.credential_epoch);
    let binding = nyxid_machine::managed::Binding {
        node_id: after.node_id.clone(),
        sandbox_uid: after.sandbox_uid.clone().unwrap(),
        pod_uid: after.pod_uid.clone().unwrap(),
        runtime_generation: after.runtime_generation as u64,
        credential_epoch: after.credential_epoch as u64,
        writer_fence: after.writer_fence.clone(),
        operation_id: after.active_operation_id.clone().unwrap(),
        delivery_id: uuid::Uuid::new_v4().to_string(),
    };
    assert!(
        crate::services::remote_machine_manager::mark_runtime_online(
            &f.db,
            &after.node_id,
            &binding,
            &uuid::Uuid::new_v4().to_string()
        )
        .await
        .is_err()
    );
    assert_ne!(current(&f).await.resource_state, ResourceState::Ready);
    assert_slot_retained(&f).await;
}

#[test]
fn hosted_profile_accepts_only_the_selected_capability_ceiling() {
    let mut machine =
        lifecycle::CreateMachineInput::fixed("owner", true, "image").preview("machine", Utc::now());
    let mut profile = nyxid_machine::MachineProfile {
        version: nyxid_machine::PROTOCOL_VERSION,
        runtime_id: uuid::Uuid::new_v4().to_string(),
        roots: vec!["/workspace".into()],
        authority_versions: vec![2],
        commands_isolated: Some(true),
        shell: true,
        files: true,
        browser: Some(false),
        ..Default::default()
    };
    assert!(super::accepts_selected_profile(&machine, &profile));
    profile.browser = Some(true);
    assert!(!super::accepts_selected_profile(&machine, &profile));
    machine.capabilities = vec!["browser".into(), "computer".into()];
    profile.shell = false;
    profile.files = false;
    profile.computer = true;
    profile.browser_tools = true;
    assert!(super::accepts_selected_profile(&machine, &profile));
    machine.capabilities = vec!["browser".into()];
    profile.computer = false;
    profile.computer_ready = true;
    profile.computer_tools = vec!["screenshot".into()];
    assert!(
        super::accepts_selected_profile(&machine, &profile),
        "browser-only uses cua without granting Computer"
    );
    profile.computer = true;
    assert!(!super::accepts_selected_profile(&machine, &profile));
    machine.capabilities.push("computer".into());
    profile.browser = Some(false);
    assert!(!super::accepts_selected_profile(&machine, &profile));
    profile.browser = Some(true);
    profile.commands_isolated = Some(false);
    assert!(!super::accepts_selected_profile(&machine, &profile));
}

#[tokio::test]
async fn manager_tick_cancels_owner_superseded_create_before_any_dispatch() {
    let f = fixture("mgr_delete_before_dispatch_tick").await;
    let deleting = delete_request(&f, &f.machine).await;
    let _ = f.manager.tick().await; // diagnostic inventory may be unavailable
    let after = current(&f).await;
    assert_eq!(after.resource_state, ResourceState::Deleted);
    assert_eq!(after.active_operation_id, deleting.active_operation_id);
    let creation =
        f.db.collection::<MachineEffectOutbox>(OUTBOX)
            .find_one(doc! {"_id":&f.effect.id})
            .await
            .unwrap()
            .unwrap();
    let cancellation = creation
        .submission
        .expect("a durable non-dispatch decision is required");
    assert!(cancellation.cancelled_before_dispatch);
    assert!(cancellation.completed_at.is_some());
    assert!(cancellation.dispatches.is_empty());
    assert_eq!(creation.attempts, 0);
    assert!(
        f.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.method.as_str() == "GET"),
        "neither create nor delete may issue an external mutation for an undispatched allocation"
    );
    let slot =
        f.db.collection::<MachineFreeSlot>(lifecycle::FREE_SLOTS)
            .find_one(doc! {"_id":&f.machine.owner_id})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(slot.state, FreeSlotState::Released);
    let op = crate::services::remote_machine_operation_service::get_operation(
        &f.db,
        &after.owner_id,
        after.active_operation_id.as_deref().unwrap(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        op.state,
        crate::models::remote_machine_operation::OperationState::Succeeded
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn manager_tick_applied_bookkeeping_never_discharges_legacy_unknown_creation() {
    let f = fixture("mgr_delete_legacy_unknown_tick").await;
    let bound = bind_runtime(&f).await;
    f.db.collection::<Document>(OUTBOX).update_one(doc! {"_id":&f.effect.id},
        doc! {"$set":{"state":"retry","attempts":1_i64,"submission":mongodb::bson::Bson::Null,
        "available_at":mongodb::bson::DateTime::from_chrono(Utc::now()-chrono::Duration::seconds(1))}})
        .await.unwrap();
    let deleting = delete_request(&f, &bound).await;
    let _ = f.manager.tick().await;
    let after = current(&f).await;
    let effect =
        f.db.collection::<MachineEffectOutbox>(OUTBOX)
            .find_one(doc! {"_id":&f.effect.id})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        effect.state,
        crate::models::remote_machine_outbox::EffectState::Applied
    );
    assert!(effect.submission.is_none());
    assert!(effect.undispatched_claim_id.is_none());
    assert!(
        !crate::services::remote_machine_operation_service::creation_responsibilities_terminal(
            &f.db, &after
        )
        .await
        .unwrap(),
        "delivery claim/ack cannot create missing request evidence"
    );
    assert_eq!(after.resource_state, ResourceState::Deleting);
    assert_eq!(after.active_operation_id, deleting.active_operation_id);
    assert!(!after.writer_admitted);
    assert_slot_retained(&f).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn manager_async_stage_entries_have_bounded_inline_futures() {
    let f = fixture("mgr_stage_future_sizes").await;
    let observed = nyxid_machine_updater::sandbox::SandboxObservation::from_object(&sandbox(
        &f.machine,
        "size-fixture-sandbox",
    ))
    .unwrap();
    let mut delete_snapshot = f.machine.clone();
    let sizes = [
        std::mem::size_of_val(&f.manager.observe_delete_resource(&mut delete_snapshot)),
        std::mem::size_of_val(&f.manager.observe(&f.machine)),
        std::mem::size_of_val(&f.manager.observe_resource(&f.machine)),
        std::mem::size_of_val(&f.manager.record_observation(&f.machine, &observed)),
        std::mem::size_of_val(&f.manager.apply_effect(&f.effect)),
        std::mem::size_of_val(&crate::services::remote_machine_delete_recovery::advance(
            &f.manager, &f.machine,
        )),
    ];
    assert!(
        sizes.into_iter().all(|size| size <= 128),
        "production stage futures grew inline: {sizes:?}"
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn manager_delete_cancels_a_fresh_claim_before_its_first_remote_dispatch() {
    let f = fixture("mgr_delete_claimed_before_dispatch").await;
    let claimed = crate::services::remote_machine_operation_service::claim_effect(
        &f.db,
        Utc::now(),
        std::time::Duration::from_secs(60),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(claimed.id, f.effect.id);
    assert_eq!(claimed.undispatched_claim_id, claimed.claim_id);
    assert!(claimed.undispatched_claim_id.is_some());
    let deleting = delete_request(&f, &f.machine).await;
    f.manager.apply_effect(&claimed).await.unwrap();
    let sealed =
        f.db.collection::<MachineEffectOutbox>(OUTBOX)
            .find_one(doc! {"_id":&claimed.id})
            .await
            .unwrap()
            .unwrap();
    assert!(
        sealed
            .submission
            .as_ref()
            .unwrap()
            .cancelled_before_dispatch
    );
    assert!(sealed.undispatched_claim_id.is_none());
    assert_eq!(sealed.attempts, 1);
    assert_eq!(
        current(&f).await.active_operation_id,
        deleting.active_operation_id
    );
    let _ = f.manager.tick().await;
    assert_eq!(current(&f).await.resource_state, ResourceState::Deleted);
    assert!(
        f.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.method.as_str() == "GET")
    );
    f.db.drop().await.unwrap();
}

// Resume remediation uses actual lifecycle acceptance and native stop fixtures;
// only Kubernetes is mocked. Every fixture owns a fresh transactional database.
async fn pending_resume_after_old_cutoff(f: &Fixture) -> ManagedMachine {
    let bound = Box::pin(bind_runtime(f)).await;
    f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&bound.node_id},
            doc! {"$set":{"resource_state":"stopping"}},
        )
        .await
        .unwrap();
    let stopping = current(f).await;
    mount_bound_resources(f, &stopping, true).await;
    f.manager.observe(&stopping).await.unwrap();
    let paused = current(f).await;
    assert_eq!(paused.resource_state, ResourceState::Paused);
    f.db.collection::<Document>(OUTBOX)
        .update_many(
            doc! {"machine_id":&paused.node_id},
            doc! {"$set":{"state":"applied"}},
        )
        .await
        .unwrap();
    f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
        .update_one(doc! {"_id":&paused.node_id}, doc! {"$set":{
            "native_run_not_after":mongodb::bson::DateTime::from_chrono(Utc::now()-chrono::Duration::seconds(30))}})
        .await.unwrap();
    let resuming = Box::pin(action_request(
        f,
        &current(f).await,
        LifecycleAction::Resume,
    ))
    .await;
    f.server.reset().await;
    resuming
}

async fn resume_effect(f: &Fixture, machine: &ManagedMachine) -> MachineEffectOutbox {
    f.db.collection::<MachineEffectOutbox>(OUTBOX)
        .find_one(doc! {"operation_id":&machine.active_operation_id,"kind":"resume_sandbox"})
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn resume_remediation_old_cutoff_defers_only_until_generation_initialization() {
    let f = fixture("resume_remediation_old_cutoff").await;
    let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
    Box::pin(f.manager.funding_tick()).await.unwrap();
    let deferred = current(&f).await;
    assert_eq!(
        deferred.active_operation_id, resuming.active_operation_id,
        "maintenance must not apply the stopped predecessor deadline to the accepted resume"
    );
    assert_eq!(deferred.runtime_generation, resuming.runtime_generation);
    assert_eq!(deferred.native_run_not_after, resuming.native_run_not_after);
    assert!(!deferred.writer_admitted);
    let effect = resume_effect(&f, &deferred).await;
    // Workspace validation deliberately fails after allocation: it still proves
    // the real worker's generation CAS happens once, before any external resume.
    assert!(f.manager.apply_effect(&effect).await.is_err());
    let next = current(&f).await;
    assert_eq!(next.runtime_generation, resuming.runtime_generation + 1);
    assert_eq!(next.credential_epoch, resuming.credential_epoch + 1);
    assert_eq!(next.pvc_uid, resuming.pvc_uid);
    assert_eq!(next.sandbox_uid, resuming.sandbox_uid);
    assert_eq!(next.profile, resuming.profile);
    assert!(f.manager.apply_effect(&effect).await.is_err());
    assert_eq!(
        current(&f).await.runtime_generation,
        next.runtime_generation
    );
    Box::pin(f.manager.funding_tick()).await.unwrap();
    assert_eq!(
        current(&f).await.active_operation_id,
        next.active_operation_id
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn resume_remediation_safety_pause_seals_fresh_claim_atomically() {
    use crate::services::{
        remote_machine_operation_service as operations, remote_machine_runtime as runtime,
    };
    for phase in ["accepted", "progress", "completed"] {
        let f = fixture("resume_remediation_pause_cancel").await;
        let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
        let claim = operations::claim_effect(&f.db, Utc::now(), std::time::Duration::from_secs(60))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            claim.operation_id,
            resuming.active_operation_id.as_deref().unwrap()
        );
        Box::pin(runtime::safety_pause(
            &f.db,
            None,
            &resuming,
            "expansion_deadline_exceeded",
        ))
        .await
        .unwrap();
        if phase == "progress" {
            Box::pin(f.manager.progress(
                current(&f).await.active_operation_id.as_deref().unwrap(),
                "runtime_evidence_pending",
            ))
            .await
            .unwrap();
        } else if phase == "completed" {
            let stopping = current(&f).await;
            mount_bound_resources(&f, &stopping, true).await;
            f.manager.observe(&stopping).await.unwrap();
            let paused = current(&f).await;
            assert_eq!(paused.resource_state, ResourceState::Paused);
            let successor = operations::get_operation(
                &f.db,
                &paused.owner_id,
                paused.active_operation_id.as_deref().unwrap(),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(
                successor.state,
                crate::models::remote_machine_operation::OperationState::Succeeded
            );
            assert!(successor.error_code.is_none());
            f.server.reset().await;
        }
        f.manager.apply_effect(&claim).await.unwrap();
        let sealed = resume_effect(&f, &resuming).await;
        assert_eq!(
            sealed.state,
            crate::models::remote_machine_outbox::EffectState::Applied
        );
        let proof = sealed
            .submission
            .expect("safety supersession must durably seal non-dispatch");
        assert!(proof.cancelled_before_dispatch && proof.completed_at.is_some());
        assert!(proof.dispatches.is_empty());
        assert!(sealed.claim_id.is_none() && sealed.undispatched_claim_id.is_none());
        assert!(
            Box::pin(operations::creation_responsibilities_terminal(
                &f.db,
                &current(&f).await
            ))
            .await
            .unwrap()
        );
        assert!(f.server.received_requests().await.unwrap().is_empty());
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn resume_remediation_worker_error_after_safety_pause_retains_non_dispatch() {
    let f = fixture("resume_remediation_error_cancel").await;
    let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
    f.db.collection::<Document>(crate::models::remote_machine_operation::COLLECTION_NAME)
        .update_one(doc! {"_id":&resuming.active_operation_id},doc! {"$set":{
            "deadline_at":mongodb::bson::DateTime::from_chrono(Utc::now()-chrono::Duration::seconds(1))}})
        .await.unwrap();
    let _ = Box::pin(f.manager.tick()).await;
    let saved = resume_effect(&f, &resuming).await;
    assert!(
        saved
            .submission
            .as_ref()
            .is_some_and(|s| s.cancelled_before_dispatch && s.completed_at.is_some()),
        "worker error after safety_pause must seal the same fresh claim before acknowledgement"
    );
    assert_eq!(
        saved.state,
        crate::models::remote_machine_outbox::EffectState::Applied
    );
    assert!(
        f.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.method.as_str() == "GET")
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn resume_remediation_acknowledgement_preserves_last_fresh_proof_on_both_exits() {
    use crate::services::remote_machine_operation_service as operations;
    for applied in [true, false] {
        let f = fixture("resume_remediation_ack_guard").await;
        let claim = operations::claim_effect(&f.db, Utc::now(), std::time::Duration::from_secs(60))
            .await
            .unwrap()
            .unwrap();
        assert!(
            !operations::acknowledge_effect(
                &f.db,
                &claim.id,
                claim.claim_id.as_deref().unwrap(),
                applied,
                None,
                Utc::now()
            )
            .await
            .unwrap(),
            "ordinary acknowledgement cannot discard fresh non-dispatch proof ({applied})"
        );
        let saved =
            f.db.collection::<MachineEffectOutbox>(OUTBOX)
                .find_one(doc! {"_id":&claim.id})
                .await
                .unwrap()
                .unwrap();
        assert_eq!(saved.claim_id, claim.claim_id);
        assert_eq!(saved.undispatched_claim_id, claim.claim_id);
        assert!(saved.submission.is_none());
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn resume_remediation_stale_maintenance_cannot_write_a_new_runtime_tuple() {
    use crate::services::remote_machine_runtime as runtime;
    let f = fixture("resume_remediation_stale_maintenance").await;
    let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
    let next = Box::pin(lifecycle::advance_runtime_generation(
        &f.db,
        &resuming.node_id,
        resuming.revision,
        resuming.runtime_generation,
        None,
        None,
    ))
    .await
    .unwrap();
    assert!(
        Box::pin(runtime::safety_pause(
            &f.db,
            None,
            &resuming,
            "runtime_safety_deadline_expired"
        ))
        .await
        .is_err()
    );
    assert!(
        Box::pin(runtime::ensure_native_deadline(&f.db, &resuming, false))
            .await
            .is_err()
    );
    assert_eq!(
        current(&f).await.active_operation_id,
        next.active_operation_id
    );
    // A revision-only change is also a stale decision, even if generation and
    // operation remain the same. Maintenance must not reload the new revision.
    f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
        .update_one(doc! {"_id":&next.node_id}, doc! {"$inc":{"revision":1_i64}})
        .await
        .unwrap();
    assert!(
        Box::pin(runtime::ensure_native_deadline(&f.db, &next, false))
            .await
            .is_err(),
        "deadline maintenance must bind the revision it actually evaluated"
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn resume_remediation_invalid_or_expired_transitions_still_safety_pause() {
    for invalid in [
        "missing",
        "terminal",
        "target",
        "owner",
        "stop",
        "uncertain",
        "expired",
        "fallback_expired",
    ] {
        let f = fixture("resume_remediation_invalid").await;
        let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
        let machines =
            f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME);
        let operations =
            f.db.collection::<Document>(crate::models::remote_machine_operation::COLLECTION_NAME);
        match invalid {
            "missing" => {
                operations
                    .delete_one(doc! {"_id":&resuming.active_operation_id})
                    .await
                    .unwrap();
            }
            "terminal" => {
                operations.update_one(doc! {"_id":&resuming.active_operation_id},doc! {"$set":{"state":"succeeded","terminal_at":mongodb::bson::DateTime::now()}}).await.unwrap();
            }
            "target" => {
                operations
                    .update_one(
                        doc! {"_id":&resuming.active_operation_id},
                        doc! {"$set":{"desired_runtime_generation":resuming.runtime_generation+2}},
                    )
                    .await
                    .unwrap();
            }
            "owner" => {
                f.db.collection::<Document>(crate::models::user::COLLECTION_NAME)
                    .update_one(
                        doc! {"_id":&resuming.owner_id},
                        doc! {"$set":{"is_active":false}},
                    )
                    .await
                    .unwrap();
            }
            "stop" => {
                machines
                    .update_one(
                        doc! {"_id":&resuming.node_id},
                        doc! {"$unset":{"native_observation":""}},
                    )
                    .await
                    .unwrap();
            }
            "uncertain" => {
                machines
                    .update_one(
                        doc! {"_id":&resuming.node_id},
                        doc! {"$set":{"native_uncertainty":"unexpected_pod_replacement"}},
                    )
                    .await
                    .unwrap();
            }
            "expired" => {
                operations.update_one(doc! {"_id":&resuming.active_operation_id},doc! {"$set":{"deadline_at":mongodb::bson::DateTime::from_chrono(Utc::now()-chrono::Duration::seconds(1))}}).await.unwrap();
            }
            "fallback_expired" => {
                operations.update_one(doc! {"_id":&resuming.active_operation_id},doc! {"$set":{"deadline_at":mongodb::bson::Bson::Null,"created_at":mongodb::bson::DateTime::from_chrono(Utc::now()-chrono::Duration::minutes(16))}}).await.unwrap();
            }
            _ => unreachable!(),
        }
        Box::pin(f.manager.funding_tick()).await.unwrap();
        let stopped = current(&f).await;
        assert_eq!(
            stopped.resource_state,
            ResourceState::Stopping,
            "invalid {invalid} cannot defer a real cutoff"
        );
        assert!(!stopped.writer_admitted);
        assert_eq!(stopped.runtime_generation, resuming.runtime_generation);
        assert_eq!(stopped.pvc_uid, resuming.pvc_uid);
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn resume_remediation_arbitrary_operation_mismatch_is_not_cancellation_authority() {
    use crate::services::remote_machine_operation_service as operations;
    let f = fixture("resume_remediation_false_cancel").await;
    let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
    let claim = operations::claim_effect(&f.db, Utc::now(), std::time::Duration::from_secs(60))
        .await
        .unwrap()
        .unwrap();
    f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
        .update_one(doc! {"_id":&resuming.node_id},doc! {"$set":{"resource_state":"stopping","active_operation_id":uuid::Uuid::new_v4().to_string()},"$inc":{"revision":1_i64}}).await.unwrap();
    assert!(
        f.manager.apply_effect(&claim).await.is_err(),
        "false cancellation cannot report successful processing of a fresh claim"
    );
    assert!(
        !operations::acknowledge_effect(
            &f.db,
            &claim.id,
            claim.claim_id.as_deref().unwrap(),
            false,
            Some("pending"),
            Utc::now()
        )
        .await
        .unwrap()
    );
    let saved = resume_effect(&f, &resuming).await;
    assert_eq!(saved.undispatched_claim_id, claim.claim_id);
    assert!(saved.submission.is_none());
    assert!(
        !Box::pin(operations::creation_responsibilities_terminal(
            &f.db,
            &current(&f).await
        ))
        .await
        .unwrap()
    );
    assert!(f.server.received_requests().await.unwrap().is_empty());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn resume_remediation_reclaimed_claim_cannot_journal_or_cancel_as_original_worker() {
    use crate::services::{
        remote_machine_operation_service as operations, remote_machine_runtime as runtime,
    };
    let f = fixture("resume_remediation_reclaimed").await;
    let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
    let old = operations::claim_effect(&f.db, Utc::now(), std::time::Duration::from_secs(60))
        .await
        .unwrap()
        .unwrap();
    let new = operations::claim_effect(
        &f.db,
        Utc::now() + chrono::Duration::seconds(61),
        std::time::Duration::from_secs(60),
    )
    .await
    .unwrap()
    .unwrap();
    assert_ne!(old.claim_id, new.claim_id);
    assert!(new.undispatched_claim_id.is_none());
    assert!(
        Box::pin(operations::begin_submission(&f.db, &resuming, &old))
            .await
            .is_err(),
        "a stale claim must not append a new dispatch journal entry"
    );
    Box::pin(runtime::safety_pause(
        &f.db,
        None,
        &resuming,
        "runtime_funding_unavailable",
    ))
    .await
    .unwrap();
    let stopped = current(&f).await;
    assert!(
        !Box::pin(operations::cancel_undispatched_claim(&f.db, &stopped, &old))
            .await
            .unwrap()
    );
    assert!(
        !Box::pin(operations::cancel_undispatched_claim(&f.db, &stopped, &new))
            .await
            .unwrap()
    );
    assert!(
        !Box::pin(operations::creation_responsibilities_terminal(
            &f.db, &stopped
        ))
        .await
        .unwrap()
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn resume_remediation_cancel_transaction_write_failure_preserves_claim_and_machine_fence() {
    use crate::services::{
        remote_machine_operation_service as operations, remote_machine_runtime as runtime,
    };
    let f = fixture("resume_remediation_cancel_abort").await;
    let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
    let claim = operations::claim_effect(&f.db, Utc::now(), std::time::Duration::from_secs(60))
        .await
        .unwrap()
        .unwrap();
    Box::pin(runtime::safety_pause(
        &f.db,
        None,
        &resuming,
        "runtime_funding_unavailable",
    ))
    .await
    .unwrap();
    let stopped = current(&f).await;
    let before =
        f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
            .find_one(doc! {"_id":&resuming.node_id})
            .await
            .unwrap()
            .unwrap();
    // Fail the outbox write after the machine fence write inside the transaction.
    f.db.run_command(doc! {"collMod":OUTBOX,"validator":{"submission.cancelled_before_dispatch":{"$ne":true}},"validationLevel":"strict"}).await.unwrap();
    assert!(
        Box::pin(operations::cancel_undispatched_claim(
            &f.db, &stopped, &claim
        ))
        .await
        .is_err()
    );
    let saved = resume_effect(&f, &resuming).await;
    assert_eq!(saved.claim_id, claim.claim_id);
    assert_eq!(saved.undispatched_claim_id, claim.claim_id);
    assert!(saved.submission.is_none());
    let after =
        f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
            .find_one(doc! {"_id":&resuming.node_id})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        before.get("submission_evidence_fence"),
        after.get("submission_evidence_fence")
    );
    f.db.run_command(doc! {"collMod":OUTBOX,"validator":{}})
        .await
        .unwrap();
    assert!(
        Box::pin(operations::cancel_undispatched_claim(
            &f.db, &stopped, &claim
        ))
        .await
        .unwrap()
    );
    assert!(
        Box::pin(operations::begin_submission(&f.db, &stopped, &claim))
            .await
            .is_err()
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn resume_remediation_new_dispatch_cannot_hide_legacy_unknown_submission() {
    use crate::services::remote_machine_operation_service as operations;
    let f = fixture("resume_remediation_legacy_journal").await;
    let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
    let effect = resume_effect(&f, &resuming).await;
    f.db.collection::<Document>(OUTBOX)
        .update_one(
            doc! {"_id":&effect.id},
            doc! {"$set":{"state":"applied","attempts":1_i64}},
        )
        .await
        .unwrap();
    let legacy = resume_effect(&f, &resuming).await;
    let dispatch = Box::pin(operations::begin_submission(&f.db, &resuming, &legacy))
        .await
        .unwrap();
    operations::finish_submission(&f.db, &legacy.id, &dispatch, None)
        .await
        .unwrap();
    assert!(
        !Box::pin(operations::creation_responsibilities_terminal(
            &f.db, &resuming
        ))
        .await
        .unwrap(),
        "the latest known non-dispatch cannot erase an older applied/null responsibility"
    );
    let saved = resume_effect(&f, &resuming).await;
    assert_eq!(saved.submission.as_ref().unwrap().dispatches.len(), 2);
    assert!(
        saved.submission.unwrap().dispatches[0]
            .completed_at
            .is_none()
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn resume_remediation_dispatch_and_safety_cancel_share_one_transaction_fence() {
    use crate::services::{
        remote_machine_operation_service as operations, remote_machine_runtime as runtime,
    };
    let f = fixture("resume_remediation_dispatch_race").await;
    let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
    let claim = operations::claim_effect(&f.db, Utc::now(), std::time::Duration::from_secs(60))
        .await
        .unwrap()
        .unwrap();
    let (dispatch, cancelled) = tokio::join!(
        Box::pin(operations::begin_submission(&f.db, &resuming, &claim)),
        Box::pin(async {
            Box::pin(runtime::safety_pause(
                &f.db,
                None,
                &resuming,
                "runtime_funding_unavailable",
            ))
            .await
            .unwrap();
            Box::pin(operations::cancel_undispatched_claim(
                &f.db,
                &current(&f).await,
                &claim,
            ))
            .await
            .unwrap()
        }),
    );
    let saved = resume_effect(&f, &resuming).await;
    let proof = saved.submission.as_ref().unwrap();
    assert_ne!(
        dispatch.is_ok(),
        cancelled,
        "dispatch journal and cancellation are mutually exclusive"
    );
    if cancelled {
        assert!(proof.cancelled_before_dispatch && proof.completed_at.is_some());
        assert!(proof.dispatches.is_empty());
        assert_eq!(
            saved.state,
            crate::models::remote_machine_outbox::EffectState::Applied
        );
    } else {
        assert_eq!(proof.dispatches.len(), 1);
        assert!(proof.dispatches[0].completed_at.is_none());
        assert!(
            !Box::pin(operations::creation_responsibilities_terminal(
                &f.db,
                &current(&f).await
            ))
            .await
            .unwrap()
        );
    }
    assert!(f.server.received_requests().await.unwrap().is_empty());
    f.db.drop().await.unwrap();
}

async fn account_safety_pause(f: &Fixture) -> ManagedMachine {
    f.db.collection::<Document>(crate::models::user::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&f.machine.owner_id},
            doc! {"$set":{"is_active":false}},
        )
        .await
        .unwrap();
    assert_eq!(
        Box::pin(lifecycle::suspend_ineligible_with_billing(&f.db, None))
            .await
            .unwrap(),
        1
    );
    current(f).await
}

#[tokio::test]
async fn resume_remediation_account_safety_tick_seals_resume_before_first_dispatch() {
    use crate::services::remote_machine_operation_service as operations;
    let f = fixture("resume_remediation_account_tick").await;
    let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
    f.db.collection::<Document>(crate::models::user::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&resuming.owner_id},
            doc! {"$set":{"is_active":false}},
        )
        .await
        .unwrap();
    // Exercise the ordinary tick: the account-safety pass must supersede Resume
    // before its first claim. Missing Kubernetes fixtures can leave stop pending.
    let _ = Box::pin(f.manager.tick()).await;
    let stopped = current(&f).await;
    assert_ne!(stopped.active_operation_id, resuming.active_operation_id);
    let prior = operations::get_operation(
        &f.db,
        &resuming.owner_id,
        resuming.active_operation_id.as_deref().unwrap(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(prior.error_code.as_deref(), Some("operation_superseded"));
    let successor = operations::get_operation(
        &f.db,
        &stopped.owner_id,
        stopped.active_operation_id.as_deref().unwrap(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(successor.action, LifecycleAction::Pause);
    assert_eq!(stopped.stop_reason.as_deref(), Some("account_inactive"));
    let sealed = resume_effect(&f, &resuming).await;
    assert_eq!(sealed.attempts, 1);
    assert_eq!(
        sealed.state,
        crate::models::remote_machine_outbox::EffectState::Applied
    );
    let proof = sealed
        .submission
        .as_ref()
        .expect("ordinary account-safety supersession must seal the fresh Resume claim");
    assert!(proof.cancelled_before_dispatch && proof.completed_at.is_some());
    assert_eq!(proof.request_id, sealed.id);
    assert!(proof.dispatches.is_empty());
    assert!(sealed.claim_id.is_none() && sealed.undispatched_claim_id.is_none());
    assert!(sealed.claimed_until.is_none() && sealed.available_at.is_none());
    assert!(
        Box::pin(operations::creation_responsibilities_terminal(
            &f.db, &stopped
        ))
        .await
        .unwrap()
    );
    assert!(!stopped.writer_admitted);
    assert_eq!(stopped.runtime_generation, resuming.runtime_generation);
    assert_eq!(stopped.pvc_uid, resuming.pvc_uid);
    assert_slot_retained(&f).await;
    assert!(
        f.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.method.as_str() == "GET")
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn resume_remediation_account_safety_provenance_survives_progress_and_completion() {
    use crate::services::remote_machine_operation_service as operations;
    use sha2::{Digest, Sha256};
    for phase in ["progress", "completed", "retained_recovery"] {
        let f = fixture("resume_remediation_account_provenance").await;
        let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
        if phase == "retained_recovery" {
            // Existing unconsented deleting-state recovery uses a distinct
            // account-safety identity. Let its real producer create the Pause.
            f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
                .update_one(
                    doc! {"_id":&resuming.node_id},
                    doc! {"$set":{"resource_state":"deleting"}},
                )
                .await
                .unwrap();
        }
        let stopping = Box::pin(account_safety_pause(&f)).await;
        let successor = operations::get_operation(
            &f.db,
            &stopping.owner_id,
            stopping.active_operation_id.as_deref().unwrap(),
        )
        .await
        .unwrap()
        .unwrap();
        // Pin the pre-existing persisted contract independently of the shared
        // production helper, including its different request/stop digests.
        let key = if phase == "retained_recovery" {
            format!(
                "account-safety:retained-recovery:{}:{}",
                resuming.runtime_generation,
                resuming.active_operation_id.as_deref().unwrap()
            )
        } else {
            format!("account-safety:pause:{}", resuming.runtime_generation)
        };
        assert!(
            successor.idempotency_key_hash
                == format!("system:{}", hex::encode(Sha256::digest(key.as_bytes())))
        );
        let request = format!(
            r#"{{"generation":{},"source":"account_safety"}}"#,
            resuming.runtime_generation
        );
        assert!(successor.request_digest == hex::encode(Sha256::digest(request.as_bytes())));
        let stop_effect =
            f.db.collection::<MachineEffectOutbox>(OUTBOX)
                .find_one(doc! {"_id":&successor.effect_id})
                .await
                .unwrap()
                .unwrap();
        let stop = format!(
            r#"{{"machine_id":"{}","safety_generation":{}}}"#,
            resuming.node_id, resuming.runtime_generation
        );
        assert!(stop_effect.effect_digest == hex::encode(Sha256::digest(stop.as_bytes())));
        let claim = operations::claim_effect(&f.db, Utc::now(), std::time::Duration::from_secs(60))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            claim.operation_id,
            resuming.active_operation_id.as_deref().unwrap()
        );
        if phase == "completed" {
            mount_bound_resources(&f, &stopping, true).await;
            f.manager.observe(&stopping).await.unwrap();
            assert_eq!(current(&f).await.resource_state, ResourceState::Paused);
            f.server.reset().await;
        } else {
            f.manager
                .progress(
                    stopping.active_operation_id.as_deref().unwrap(),
                    "runtime_evidence_pending",
                )
                .await
                .unwrap();
        }
        f.manager.apply_effect(&claim).await.unwrap();
        let sealed = resume_effect(&f, &resuming).await;
        assert_eq!(
            sealed.state,
            crate::models::remote_machine_outbox::EffectState::Applied
        );
        let proof = sealed.submission.as_ref().unwrap();
        assert!(proof.cancelled_before_dispatch && proof.completed_at.is_some());
        assert!(proof.dispatches.is_empty());
        assert!(sealed.claim_id.is_none() && sealed.undispatched_claim_id.is_none());
        for applied in [true, false] {
            assert!(
                !operations::acknowledge_effect(
                    &f.db,
                    &claim.id,
                    claim.claim_id.as_deref().unwrap(),
                    applied,
                    Some("pending"),
                    Utc::now()
                )
                .await
                .unwrap()
            );
        }
        assert!(
            Box::pin(operations::creation_responsibilities_terminal(
                &f.db,
                &current(&f).await
            ))
            .await
            .unwrap()
        );
        assert!(f.server.received_requests().await.unwrap().is_empty());
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn resume_remediation_account_safety_rejects_user_pause_and_incomplete_provenance() {
    use crate::services::remote_machine_operation_service as operations;
    for invalid in [
        "user_pause",
        "system_key",
        "request_digest",
        "effect_digest",
        "effect_scope",
    ] {
        let f = fixture("resume_remediation_account_invalid").await;
        let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
        let stopped = if invalid == "user_pause" {
            // Human Pause admission requires Ready. Only this negative fixture
            // adjusts that state; the successor comes from the real user API.
            f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
                .update_one(
                    doc! {"_id":&resuming.node_id},
                    doc! {"$set":{"resource_state":"ready"}},
                )
                .await
                .unwrap();
            Box::pin(action_request(&f, &resuming, LifecycleAction::Pause)).await
        } else {
            Box::pin(account_safety_pause(&f)).await
        };
        let claim = operations::claim_effect(&f.db, Utc::now(), std::time::Duration::from_secs(60))
            .await
            .unwrap()
            .unwrap();
        let (collection, filter, change) = match invalid {
            "user_pause" => (
                crate::models::remote_machine_operation::COLLECTION_NAME,
                doc! {"_id":&stopped.active_operation_id},
                doc! {"$set":{"error_code":"account_inactive"}},
            ),
            "system_key" => (
                crate::models::remote_machine_operation::COLLECTION_NAME,
                doc! {"_id":&stopped.active_operation_id},
                doc! {"$set":{"idempotency_key_hash":"system:unrelated"}},
            ),
            "request_digest" => (
                crate::models::remote_machine_operation::COLLECTION_NAME,
                doc! {"_id":&stopped.active_operation_id},
                doc! {"$set":{"request_digest":"unrelated"}},
            ),
            "effect_digest" => (
                OUTBOX,
                doc! {"operation_id":&stopped.active_operation_id},
                doc! {"$set":{"effect_digest":"unrelated"}},
            ),
            "effect_scope" => (
                OUTBOX,
                doc! {"operation_id":&stopped.active_operation_id},
                doc! {"$set":{"sandbox_name":"another-sandbox"}},
            ),
            _ => unreachable!(),
        };
        f.db.collection::<Document>(collection)
            .update_one(filter, change)
            .await
            .unwrap();
        assert!(
            !Box::pin(operations::cancel_undispatched_claim(
                &f.db, &stopped, &claim
            ))
            .await
            .unwrap(),
            "invalid {invalid} must not authorize cancellation"
        );
        assert!(f.manager.apply_effect(&claim).await.is_err());
        let saved = resume_effect(&f, &resuming).await;
        assert!(saved.submission.is_none());
        assert!(saved.claim_id == claim.claim_id && saved.undispatched_claim_id == claim.claim_id);
        assert!(
            !Box::pin(operations::creation_responsibilities_terminal(
                &f.db,
                &current(&f).await
            ))
            .await
            .unwrap()
        );
        assert!(f.server.received_requests().await.unwrap().is_empty());
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn resume_remediation_account_safety_keeps_machine_and_claim_fences() {
    use crate::services::remote_machine_operation_service as operations;
    for changed in [
        "owner",
        "revision",
        "operation",
        "generation",
        "epoch",
        "writer",
        "admission",
        "uncertainty",
        "lease",
    ] {
        let f = fixture("resume_remediation_account_fence").await;
        let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
        let stopped = Box::pin(account_safety_pause(&f)).await;
        let claim = operations::claim_effect(&f.db, Utc::now(), std::time::Duration::from_secs(60))
            .await
            .unwrap()
            .unwrap();
        let change = match changed {
            "owner" => doc! {"$set":{"owner_id":uuid::Uuid::new_v4().to_string()}},
            "revision" => doc! {"$inc":{"revision":1_i64}},
            "operation" => doc! {"$set":{"active_operation_id":uuid::Uuid::new_v4().to_string()}},
            "generation" => doc! {"$inc":{"runtime_generation":1_i64}},
            "epoch" => doc! {"$inc":{"credential_epoch":1_i64}},
            "writer" => doc! {"$set":{"writer_fence":uuid::Uuid::new_v4().to_string()}},
            "admission" => doc! {"$set":{"writer_admitted":true}},
            "uncertainty" => doc! {"$set":{"native_uncertainty":"unexpected_pod_replacement"}},
            "lease" => {
                doc! {"$set":{"claimed_until":mongodb::bson::DateTime::from_chrono(Utc::now()-chrono::Duration::seconds(1))}}
            }
            _ => unreachable!(),
        };
        let (collection, id) = if changed == "lease" {
            (OUTBOX, &claim.id)
        } else {
            (
                crate::models::remote_machine::COLLECTION_NAME,
                &stopped.node_id,
            )
        };
        f.db.collection::<Document>(collection)
            .update_one(doc! {"_id":id}, change)
            .await
            .unwrap();
        assert!(
            !Box::pin(operations::cancel_undispatched_claim(
                &f.db, &stopped, &claim
            ))
            .await
            .unwrap(),
            "stale {changed} must fence cancellation"
        );
        let saved = resume_effect(&f, &resuming).await;
        assert!(saved.submission.is_none());
        assert!(saved.claim_id == claim.claim_id && saved.undispatched_claim_id == claim.claim_id);
        assert!(f.server.received_requests().await.unwrap().is_empty());
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn resume_remediation_account_safety_cannot_seal_uncertain_history() {
    use crate::services::remote_machine_operation_service as operations;
    for history in [
        "reclaimed",
        "dispatched",
        "legacy_applied",
        "partial_unknown",
    ] {
        let f = fixture("resume_remediation_account_unknown").await;
        let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
        let original =
            operations::claim_effect(&f.db, Utc::now(), std::time::Duration::from_secs(60))
                .await
                .unwrap()
                .unwrap();
        let claim = if history == "reclaimed" {
            operations::claim_effect(
                &f.db,
                Utc::now() + chrono::Duration::seconds(61),
                std::time::Duration::from_secs(60),
            )
            .await
            .unwrap()
            .unwrap()
        } else if history == "legacy_applied" {
            f.db.collection::<Document>(OUTBOX).update_one(doc! {"_id":&original.id}, doc! {"$set":{"state":"applied","claim_id":mongodb::bson::Bson::Null,"undispatched_claim_id":mongodb::bson::Bson::Null,"claimed_until":mongodb::bson::Bson::Null}}).await.unwrap();
            resume_effect(&f, &resuming).await
        } else {
            Box::pin(operations::begin_submission(&f.db, &resuming, &original))
                .await
                .unwrap();
            if history == "partial_unknown" {
                let next = Box::pin(operations::begin_submission(&f.db, &resuming, &original))
                    .await
                    .unwrap();
                operations::finish_submission(&f.db, &original.id, &next, None)
                    .await
                    .unwrap();
            }
            resume_effect(&f, &resuming).await
        };
        let stopped = Box::pin(account_safety_pause(&f)).await;
        assert!(
            !Box::pin(operations::cancel_undispatched_claim(
                &f.db, &stopped, &claim
            ))
            .await
            .unwrap()
        );
        assert!(
            !Box::pin(operations::cancel_undispatched_claim(
                &f.db, &stopped, &original
            ))
            .await
            .unwrap()
        );
        f.manager.apply_effect(&claim).await.unwrap();
        let saved = resume_effect(&f, &resuming).await;
        assert!(
            !saved
                .submission
                .as_ref()
                .is_some_and(|s| s.cancelled_before_dispatch)
        );
        assert!(
            !Box::pin(operations::creation_responsibilities_terminal(
                &f.db, &stopped
            ))
            .await
            .unwrap()
        );
        assert_slot_retained(&f).await;
        assert!(f.server.received_requests().await.unwrap().is_empty());
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn pause_resume_health_old_condition_uses_fresh_lease() {
    let f = fixture("health_old_condition").await;
    let bound = bind_runtime(&f).await;
    mount_bound_resources(&f, &bound, false).await;
    let name = bound.native_node_name.as_deref().unwrap_or("fixture-node");
    let now = Utc::now();
    Mock::given(method("GET")).and(path(format!("/api/v1/nodes/{name}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "metadata":{"name":name,"uid":bound.native_node_uid.as_deref().unwrap_or(&bound.node_id),"resourceVersion":"9"},
            "status":{"conditions":[{"type":"Ready","status":"True","lastHeartbeatTime":(now-chrono::Duration::minutes(20)).to_rfc3339()}]}
        }))).with_priority(1).mount(&f.server).await;
    f.manager.observe(&bound).await.unwrap();
    let saved = current(&f).await;
    assert!(saved.native_uncertainty.is_none());
    assert!(saved.native_observation.unwrap().running);
    f.db.drop().await.unwrap();
}

#[test]
fn pause_resume_health_lease_time_boundaries() {
    use nyxid_machine_updater::sandbox::NodeLeaseObservation;
    let now = chrono::DateTime::parse_from_rfc3339("2026-10-23T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let good = NodeLeaseObservation {
        uid: Some("lease".into()),
        resource_version: Some("1".into()),
        renew_time: Some((now - chrono::Duration::seconds(39)).to_rfc3339()),
        lease_duration_seconds: Some(40),
        ..Default::default()
    };
    assert!(super::node_lease_fresh(&good, now));
    for (renew, duration) in [
        ((now - chrono::Duration::seconds(40)).to_rfc3339(), 40),
        ((now + chrono::Duration::seconds(6)).to_rfc3339(), 40),
        (now.to_rfc3339(), 0),
        (now.to_rfc3339(), -1),
        (now.to_rfc3339(), i64::MAX),
        (now.to_rfc3339(), 9_000_000_000_000),
        ("invalid".into(), 40),
        (chrono::DateTime::<Utc>::MAX_UTC.to_rfc3339(), 40),
    ] {
        let mut lease = good.clone();
        lease.renew_time = Some(renew);
        lease.lease_duration_seconds = Some(duration);
        assert!(!super::node_lease_fresh(&lease, now));
    }
    let mut lease = good.clone();
    lease.uid = None;
    assert!(!super::node_lease_fresh(&lease, now));
    let mut lease = good.clone();
    lease.resource_version = None;
    assert!(!super::node_lease_fresh(&lease, now));
    let mut lease = good;
    lease.deletion_timestamp = Some(now.to_rfc3339());
    assert!(!super::node_lease_fresh(&lease, now));
}

#[tokio::test]
async fn pause_resume_health_pending_preserves_completed_stop() {
    for (case, status) in [
        ("missing", 404),
        ("forbidden", 403),
        ("unavailable", 500),
        ("owner_uid_missing", 200),
        ("holder_missing", 200),
        ("owner_missing", 200),
        ("owner_malformed", 200),
        ("owner_uid_malformed", 200),
        ("owner_name_missing", 200),
        ("holder_malformed", 200),
    ] {
        let f = fixture("health_stopped_pending").await;
        let bound = bind_runtime(&f).await;
        mount_bound_resources(&f, &bound, false).await;
        f.manager.observe(&bound).await.unwrap();
        let bound = current(&f).await;
        f.server.reset().await;
        f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&bound.node_id},
                doc! {"$set":{"resource_state":"stopping"}},
            )
            .await
            .unwrap();
        let stopping = current(&f).await;
        mount_bound_resources(&f, &stopping, true).await;
        f.manager.observe(&stopping).await.unwrap();
        let paused = current(&f).await;
        assert_eq!(paused.resource_state, ResourceState::Paused);
        assert!(crate::services::remote_machine_native::predecessor_stopped(
            &paused
        ));
        let name = paused.native_node_name.as_deref().unwrap_or("fixture-node");
        let mut lease = json!({"kind":"Lease","apiVersion":"coordination.k8s.io/v1",
            "metadata":{"name":name,"namespace":"kube-node-lease","uid":"lease","resourceVersion":"1",
                "ownerReferences":[{"apiVersion":"v1","kind":"Node","name":name,"uid":paused.native_node_uid}]},
            "spec":{"holderIdentity":name,"renewTime":Utc::now().to_rfc3339(),"leaseDurationSeconds":40}});
        incomplete_or_conflicting_lease_identity(&mut lease, case);
        Mock::given(method("GET"))
            .and(path(format!(
                "/apis/coordination.k8s.io/v1/namespaces/kube-node-lease/leases/{}",
                paused.native_node_name.as_deref().unwrap_or("fixture-node")
            )))
            .respond_with(if status == 200 {
                ResponseTemplate::new(200).set_body_json(lease)
            } else {
                ResponseTemplate::new(status)
            })
            .with_priority(1)
            .mount(&f.server)
            .await;
        for _ in 0..2 {
            assert!(f.manager.observe(&paused).await.is_err());
            let saved = current(&f).await;
            assert!(saved.native_uncertainty.is_none());
            assert!(!saved.writer_admitted);
            assert_eq!(saved.native_observation, paused.native_observation);
            assert_eq!(saved.pvc_uid, paused.pvc_uid);
            assert!(crate::services::remote_machine_native::predecessor_stopped(
                &saved
            ));
        }
        f.db.drop().await.unwrap();
    }
}

// Exercise information loss at the real Lease parser/manager boundary.
fn incomplete_or_conflicting_lease_identity(lease: &mut Value, case: &str) {
    match case {
        "owner_missing" => lease["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("ownerReferences"),
        "owner_malformed" => lease["metadata"]
            .as_object_mut()
            .unwrap()
            .insert("ownerReferences".into(), json!({})),
        "owner_uid_missing" => lease["metadata"]["ownerReferences"][0]
            .as_object_mut()
            .unwrap()
            .remove("uid"),
        "owner_uid_malformed" => lease["metadata"]["ownerReferences"][0]
            .as_object_mut()
            .unwrap()
            .insert("uid".into(), json!(7)),
        "owner_name_missing" => lease["metadata"]["ownerReferences"][0]
            .as_object_mut()
            .unwrap()
            .remove("name"),
        "owner_kind" => lease["metadata"]["ownerReferences"][0]
            .as_object_mut()
            .unwrap()
            .insert("kind".into(), json!("Pod")),
        "owner_version" => lease["metadata"]["ownerReferences"][0]
            .as_object_mut()
            .unwrap()
            .insert("apiVersion".into(), json!("other/v1")),
        "owner_name" => lease["metadata"]["ownerReferences"][0]
            .as_object_mut()
            .unwrap()
            .insert("name".into(), json!("replacement")),
        "holder_missing" => lease["spec"]
            .as_object_mut()
            .unwrap()
            .remove("holderIdentity"),
        "holder_malformed" => lease["spec"]
            .as_object_mut()
            .unwrap()
            .insert("holderIdentity".into(), json!(7)),
        "owner_missing_holder_conflict" => {
            lease["metadata"]
                .as_object_mut()
                .unwrap()
                .remove("ownerReferences");
            lease["spec"]["holderIdentity"] = json!("replacement");
            None
        }
        "holder_missing_owner_conflict" => {
            lease["spec"]
                .as_object_mut()
                .unwrap()
                .remove("holderIdentity");
            lease["metadata"]["ownerReferences"][0]["uid"] = json!("replacement");
            None
        }
        "duplicate_owner" => {
            let owner = lease["metadata"]["ownerReferences"][0].clone();
            lease["metadata"]["ownerReferences"]
                .as_array_mut()
                .unwrap()
                .push(owner);
            None
        }
        _ => None,
    };
}

#[tokio::test]
async fn pause_resume_health_negative_leases_never_refresh_running_proof() {
    for case in [
        "owner_uid_missing",
        "holder_missing",
        "owner_missing",
        "owner_malformed",
        "owner_uid_malformed",
        "owner_name_missing",
        "holder_malformed",
        "owner_name",
        "owner_kind",
        "owner_version",
        "duplicate_owner",
        "owner_missing_holder_conflict",
        "holder_missing_owner_conflict",
        "expired",
        "future",
        "duration",
        "overflow",
        "owner",
        "holder",
        "namespace",
        "name",
        "missing",
        "forbidden",
        "malformed",
        "not_ready",
        "unreachable",
        "deleting",
        "node_uid",
    ] {
        let f = fixture("health_negative").await;
        let bound = bind_runtime(&f).await;
        mount_bound_resources(&f, &bound, false).await;
        f.manager.observe(&bound).await.unwrap();
        let bound = current(&f).await;
        let name = bound.native_node_name.as_deref().unwrap_or("fixture-node");
        let uid = bound.native_node_uid.as_deref().unwrap_or(&bound.node_id);
        let now = Utc::now();
        let mut lease = json!({"kind":"Lease","apiVersion":"coordination.k8s.io/v1",
            "metadata":{"name":name,"namespace":"kube-node-lease","uid":"lease","resourceVersion":"1",
                "ownerReferences":[{"apiVersion":"v1","kind":"Node","name":name,"uid":uid}]},
            "spec":{"holderIdentity":name,"renewTime":now.to_rfc3339(),"leaseDurationSeconds":40}});
        match case {
            "expired" => {
                lease["spec"]["renewTime"] =
                    json!((now - chrono::Duration::seconds(40)).to_rfc3339())
            }
            "future" => {
                lease["spec"]["renewTime"] =
                    json!((now + chrono::Duration::seconds(6)).to_rfc3339())
            }
            "duration" => lease["spec"]["leaseDurationSeconds"] = json!(0),
            "overflow" => lease["spec"]["leaseDurationSeconds"] = json!(i64::MAX),
            "owner" => lease["metadata"]["ownerReferences"][0]["uid"] = json!("replacement"),
            "holder" => lease["spec"]["holderIdentity"] = json!("replacement"),
            "namespace" => lease["metadata"]["namespace"] = json!("wrong"),
            "name" => lease["metadata"]["name"] = json!("wrong"),
            _ => (),
        }
        incomplete_or_conflicting_lease_identity(&mut lease, case);
        let response = match case {
            "missing" => ResponseTemplate::new(404),
            "forbidden" => ResponseTemplate::new(403),
            "malformed" => ResponseTemplate::new(200).set_body_string("{"),
            _ => ResponseTemplate::new(200).set_body_json(lease),
        };
        Mock::given(method("GET"))
            .and(path(format!(
                "/apis/coordination.k8s.io/v1/namespaces/kube-node-lease/leases/{name}"
            )))
            .respond_with(response)
            .with_priority(1)
            .mount(&f.server)
            .await;
        if matches!(case, "not_ready" | "unreachable" | "deleting" | "node_uid") {
            let mut node = json!({"metadata":{"name":name,"uid":uid,"resourceVersion":"9"},
                "status":{"conditions":[{"type":"Ready","status":"True"}]}});
            match case {
                "not_ready" => node["status"]["conditions"][0]["status"] = json!("False"),
                "unreachable" => {
                    node["spec"] = json!({"taints":[{"key":"node.kubernetes.io/unreachable"}]})
                }
                "deleting" => node["metadata"]["deletionTimestamp"] = json!(now.to_rfc3339()),
                "node_uid" => node["metadata"]["uid"] = json!("replacement"),
                _ => (),
            }
            Mock::given(method("GET"))
                .and(path(format!("/api/v1/nodes/{name}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(node))
                .with_priority(1)
                .mount(&f.server)
                .await;
        }
        let before = current(&f).await;
        assert!(f.manager.observe(&bound).await.is_err(), "{case}");
        let saved = current(&f).await;
        assert_eq!(
            saved.native_observation, before.native_observation,
            "{case}"
        );
        let conflict = matches!(
            case,
            "owner"
                | "owner_name"
                | "owner_kind"
                | "owner_version"
                | "duplicate_owner"
                | "owner_missing_holder_conflict"
                | "holder_missing_owner_conflict"
                | "holder"
                | "not_ready"
                | "unreachable"
                | "deleting"
                | "node_uid"
        );
        assert_eq!(saved.native_uncertainty.is_some(), conflict, "{case}");
        if conflict {
            assert!(!saved.writer_admitted);
        }
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn pause_resume_health_old_condition_preserves_pause_then_accepts_resume() {
    let f = fixture("health_pause_resume").await;
    let bound = bind_runtime(&f).await;
    mount_bound_resources(&f, &bound, false).await;
    f.manager.observe(&bound).await.unwrap();
    let bound = current(&f).await;
    f.server.reset().await;
    f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&bound.node_id},
            doc! {"$set":{"resource_state":"stopping"}},
        )
        .await
        .unwrap();
    let stopping = current(&f).await;
    mount_bound_resources(&f, &stopping, true).await;
    let name = stopping
        .native_node_name
        .as_deref()
        .unwrap_or("fixture-node");
    Mock::given(method("GET")).and(path(format!("/api/v1/nodes/{name}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "metadata":{"name":name,"uid":stopping.native_node_uid.as_deref().unwrap_or(&stopping.node_id),"resourceVersion":"9"},
            "status":{"conditions":[{"type":"Ready","status":"True","lastHeartbeatTime":"2026-01-01T00:00:00Z"}]}
        }))).with_priority(1).mount(&f.server).await;
    f.manager.observe(&stopping).await.unwrap();
    let paused = current(&f).await;
    assert_eq!(paused.resource_state, ResourceState::Paused);
    for _ in 0..2 {
        f.manager.observe(&current(&f).await).await.unwrap();
    }
    let saved = current(&f).await;
    assert!(saved.native_uncertainty.is_none());
    assert!(crate::services::remote_machine_native::predecessor_stopped(
        &saved
    ));
    assert!(!saved.writer_admitted);
    assert_eq!(saved.pvc_uid, paused.pvc_uid);
    assert_eq!(
        saved.native_observation.as_ref().unwrap().operation_id,
        paused.native_observation.as_ref().unwrap().operation_id
    );
    let resume = Box::pin(action_request(&f, &saved, LifecycleAction::Resume)).await;
    assert_eq!(resume.resource_state, ResourceState::Resuming);
    assert_eq!(resume.runtime_generation, saved.runtime_generation);
    assert_eq!(resume.credential_epoch, saved.credential_epoch);
    assert!(!resume.writer_admitted);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn pause_resume_health_dispatch_retry_requires_current_lease() {
    for case in [
        "owner_uid_missing",
        "holder_missing",
        "owner_missing",
        "owner_malformed",
        "owner_uid_malformed",
        "owner_name_missing",
        "holder_malformed",
        "owner_name",
        "owner_kind",
        "owner_version",
        "duplicate_owner",
        "owner_missing_holder_conflict",
        "holder_missing_owner_conflict",
        "expired",
        "missing",
        "forbidden",
        "unavailable",
        "owner",
        "node_uid",
    ] {
        let f = fixture("health_resume_dispatch").await;
        let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
        let effect = resume_effect(&f, &resuming).await;
        // Initialize through the real worker with valid predecessor/workspace
        // reads. A lost Running response leaves its original responsibility
        // unresolved, independently of the health failure on later retries.
        mount_bound_resources(&f, &resuming, true).await;
        Mock::given(method("PATCH"))
            .and(path(sandbox_path(&resuming)))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&f.server)
            .await;
        assert!(f.manager.apply_effect(&effect).await.is_err());
        let initialized = current(&f).await;
        assert!(initialized.native_uncertainty.is_none());
        assert_eq!(
            f.server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|r| r.method.as_str() == "PATCH")
                .count(),
            1
        );
        let original = resume_effect(&f, &initialized).await.submission.unwrap();
        assert_eq!(original.dispatches.len(), 1);
        assert!(original.dispatches[0].completed_at.is_none());
        assert!(!original.dispatches[0].cancelled_before_dispatch);
        assert_eq!(
            initialized.runtime_generation,
            resuming.runtime_generation + 1
        );
        assert_eq!(initialized.credential_epoch, resuming.credential_epoch + 1);
        f.server.reset().await;
        mount_bound_resources(&f, &initialized, true).await;
        let name = resuming.native_node_name.as_deref().unwrap();
        let uid = resuming
            .native_node_uid
            .as_deref()
            .unwrap_or(&resuming.node_id);
        let now = Utc::now();
        let mut lease = json!({"kind":"Lease","apiVersion":"coordination.k8s.io/v1",
            "metadata":{"name":name,"namespace":"kube-node-lease","uid":"lease","resourceVersion":"1",
                "ownerReferences":[{"apiVersion":"v1","kind":"Node","name":name,
                    "uid":if case == "owner" {"replacement"} else {uid}}]},
            "spec":{"holderIdentity":name,"renewTime":if case == "expired" {
                (now-chrono::Duration::seconds(41)).to_rfc3339()
            } else {now.to_rfc3339()},"leaseDurationSeconds":40}});
        incomplete_or_conflicting_lease_identity(&mut lease, case);
        Mock::given(method("GET"))
            .and(path(format!(
                "/apis/coordination.k8s.io/v1/namespaces/kube-node-lease/leases/{name}"
            )))
            .respond_with(match case {
                "missing" => ResponseTemplate::new(404),
                "forbidden" => ResponseTemplate::new(403),
                "unavailable" => ResponseTemplate::new(503),
                _ => ResponseTemplate::new(200).set_body_json(lease),
            })
            .with_priority(1)
            .mount(&f.server)
            .await;
        if case == "node_uid" {
            Mock::given(method("GET"))
                .and(path(format!("/api/v1/nodes/{name}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "metadata":{"name":name,"uid":"replacement","resourceVersion":"1"},
                    "status":{"conditions":[{"type":"Ready","status":"True"}]}
                })))
                .with_priority(1)
                .mount(&f.server)
                .await;
        }
        // A rejected initial or repeated attempt must never reach Running I/O.
        for _ in 0..2 {
            assert!(f.manager.apply_effect(&effect).await.is_err(), "{case}");
            let saved = current(&f).await;
            assert_eq!(
                saved.runtime_generation, initialized.runtime_generation,
                "{case}"
            );
            assert_eq!(
                saved.credential_epoch, initialized.credential_epoch,
                "{case}"
            );
            assert_eq!(
                saved.native_observation, initialized.native_observation,
                "{case}"
            );
            assert!(!saved.writer_admitted, "{case}");
            assert_eq!(
                saved.native_uncertainty.is_some(),
                matches!(
                    case,
                    "owner"
                        | "owner_name"
                        | "owner_kind"
                        | "owner_version"
                        | "duplicate_owner"
                        | "owner_missing_holder_conflict"
                        | "holder_missing_owner_conflict"
                        | "node_uid"
                ),
                "{case}"
            );
            let journal = resume_effect(&f, &saved).await.submission.unwrap();
            assert_eq!(journal.dispatches.len(), 1, "{case}");
            assert_eq!(journal.dispatches[0].id, original.dispatches[0].id);
            assert!(journal.dispatches[0].completed_at.is_none(), "{case}");
            assert!(
                f.server
                    .received_requests()
                    .await
                    .unwrap()
                    .iter()
                    .all(|r| r.method.as_str() == "GET"),
                "{case}"
            );
        }
        // Observation-driven repair is another Running retry consumer and
        // must pass the same health gate before any external repair request.
        assert!(
            f.manager
                .observe_resource(&current(&f).await)
                .await
                .is_err()
        );
        assert!(
            f.server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .all(|r| r.method.as_str() == "GET"),
            "{case}"
        );
        if !matches!(
            case,
            "owner"
                | "owner_name"
                | "owner_kind"
                | "owner_version"
                | "duplicate_owner"
                | "owner_missing_holder_conflict"
                | "holder_missing_owner_conflict"
                | "node_uid"
        ) {
            f.server.reset().await;
            let saved = current(&f).await;
            mount_bound_resources(&f, &saved, true).await;
            // A 503 after PATCH proves recovery reaches dispatch; it does not
            // manufacture a successful controller observation or writer.
            Mock::given(method("PATCH"))
                .and(path(sandbox_path(&saved)))
                .respond_with(ResponseTemplate::new(503))
                .expect(1)
                .mount(&f.server)
                .await;
            assert!(f.manager.apply_effect(&effect).await.is_err());
            assert_eq!(
                current(&f).await.runtime_generation,
                initialized.runtime_generation
            );
            assert_eq!(
                current(&f).await.credential_epoch,
                initialized.credential_epoch
            );
            assert!(!current(&f).await.writer_admitted);
        }
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn pause_resume_health_initial_dispatch_and_journal_recheck_fail_closed() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    for fail_on_read in [0, 1] {
        let f = fixture("health_initial_dispatch").await;
        let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
        let effect = resume_effect(&f, &resuming).await;
        mount_bound_resources(&f, &resuming, true).await;
        let name = resuming.native_node_name.as_deref().unwrap();
        let uid = resuming
            .native_node_uid
            .as_deref()
            .unwrap_or(&resuming.node_id);
        let lease = json!({"kind":"Lease","apiVersion":"coordination.k8s.io/v1",
            "metadata":{"name":name,"namespace":"kube-node-lease","uid":"lease","resourceVersion":"1",
                "ownerReferences":[{"apiVersion":"v1","kind":"Node","name":name,"uid":uid}]},
            "spec":{"holderIdentity":name,"renewTime":Utc::now().to_rfc3339(),"leaseDurationSeconds":40}});
        let reads = Arc::new(AtomicUsize::new(0));
        let counter = reads.clone();
        Mock::given(method("GET"))
            .and(path(format!(
                "/apis/coordination.k8s.io/v1/namespaces/kube-node-lease/leases/{name}"
            )))
            .respond_with(move |_: &wiremock::Request| {
                if counter.fetch_add(1, Ordering::SeqCst) >= fail_on_read {
                    ResponseTemplate::new(503)
                } else {
                    ResponseTemplate::new(200).set_body_json(lease.clone())
                }
            })
            .with_priority(1)
            .mount(&f.server)
            .await;
        assert!(f.manager.apply_effect(&effect).await.is_err());
        let saved = current(&f).await;
        assert_eq!(saved.runtime_generation, resuming.runtime_generation + 1);
        assert_eq!(saved.credential_epoch, resuming.credential_epoch + 1);
        assert_eq!(saved.native_node_name, resuming.native_node_name);
        assert_eq!(saved.native_node_uid, resuming.native_node_uid);
        assert!(saved.native_uncertainty.is_none());
        assert!(saved.native_observation.is_none());
        assert!(!saved.writer_admitted);
        assert_eq!(reads.load(Ordering::SeqCst), fail_on_read + 1);
        assert!(
            f.server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .all(|r| r.method.as_str() == "GET")
        );
        let saved_effect = resume_effect(&f, &saved).await;
        if fail_on_read == 0 {
            assert!(saved_effect.submission.is_none());
        } else {
            let submission = saved_effect.submission.unwrap();
            assert_eq!(submission.dispatches.len(), 1);
            assert!(submission.dispatches[0].cancelled_before_dispatch);
            assert!(submission.dispatches[0].completed_at.is_some());
        }
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn pause_resume_health_successor_pod_binds_its_own_node() {
    let f = fixture("health_successor_binding").await;
    let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
    let effect = resume_effect(&f, &resuming).await;
    assert!(f.manager.apply_effect(&effect).await.is_err());
    let initialized = current(&f).await;
    assert!(initialized.pod_uid.is_none());
    let mut successor = initialized.clone();
    successor.pod_uid = Some(uuid::Uuid::new_v4().to_string());
    successor.native_pod_name = Some("successor-pod".into());
    successor.native_node_name = Some("successor-node".into());
    successor.native_node_uid = Some("successor-node-uid".into());
    mount_bound_resources(&f, &successor, false).await;
    f.manager.observe_resource(&initialized).await.unwrap();
    let saved = current(&f).await;
    assert_eq!(saved.pod_uid, successor.pod_uid);
    assert_eq!(saved.native_node_name, successor.native_node_name);
    assert_eq!(saved.native_node_uid, successor.native_node_uid);
    assert!(saved.native_uncertainty.is_none());
    assert!(!saved.writer_admitted);
    assert!(saved.native_observation.unwrap().running);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn create_recovery_definitive_refusals_stop_original_and_retain_responsibility() {
    use crate::models::remote_machine_operation::COLLECTION_NAME as OPS;
    for (status, reason, code) in [
        (403, "Forbidden", "create_quota_exceeded"),
        (503, "CapacityUnavailable", "create_capacity_unavailable"),
    ] {
        let f = fixture("create_recovery_refusal").await;
        let name = &f.machine.sandbox_name;
        Mock::given(method("GET"))
            .and(path(sandbox_path(&f.machine)))
            .respond_with(ResponseTemplate::new(404))
            .mount(&f.server)
            .await;
        Mock::given(method("PATCH")).and(path(sandbox_path(&f.machine)))
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({
                "kind":"Status","apiVersion":"v1","status":"Failure","code":status,"reason":reason,
                "details":{"group":"agents.x-k8s.io","kind":"sandboxes","name":name},
                "message":format!("sandboxes.agents.x-k8s.io {name:?} is forbidden: exceeded quota: private-provider-detail")
            }))).mount(&f.server).await;
        assert!(f.manager.apply_effect(&f.effect).await.is_err());
        f.manager
            .progress(&f.effect.operation_id, "runtime_evidence_pending")
            .await
            .unwrap();
        let op =
            f.db.collection::<crate::models::remote_machine_operation::MachineOperation>(OPS)
                .find_one(doc! {"_id":&f.effect.operation_id})
                .await
                .unwrap()
                .unwrap();
        let view = lifecycle::safe_operation_view(&op);
        assert_eq!(view.state.as_str(), "failed");
        assert_eq!(view.error_code.as_deref(), Some(code));
        assert!(view.terminal_at.is_some());
        assert!(
            !serde_json::to_string(&view)
                .unwrap()
                .contains("private-provider-detail")
        );
        let stopped = current(&f).await;
        assert_eq!(stopped.resource_state, ResourceState::Stopping);
        assert!(!stopped.writer_admitted);
        let effect =
            f.db.collection::<MachineEffectOutbox>(OUTBOX)
                .find_one(doc! {"_id":&f.effect.id})
                .await
                .unwrap()
                .unwrap();
        assert!(
            effect
                .submission
                .unwrap()
                .dispatches
                .iter()
                .all(|d| !d.cancelled_before_dispatch)
        );
        assert!(
            f.db.collection::<MachineFreeSlot>(crate::models::machine_free_slot::COLLECTION_NAME)
                .find_one(doc! {"machine_id":&f.machine.node_id})
                .await
                .unwrap()
                .unwrap()
                .released_at
                .is_none()
        );
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn create_recovery_last_check_is_claimed_once_and_stops_without_evidence() {
    use crate::models::remote_machine_operation::{COLLECTION_NAME as OPS, MachineOperation};
    use crate::services::remote_machine_create_recovery as recovery;
    let f = fixture("create_recovery_attempt_limit").await;
    let ops = f.db.collection::<MachineOperation>(OPS);
    let id = &f.effect.operation_id;
    ops.update_one(doc!{"_id":id},doc!{"$set":{"retry_count":9_i64},"$unset":{"create_observation_until":"","next_attempt_at":""}}).await.unwrap();
    let op = ops.find_one(doc! {"_id":id}).await.unwrap().unwrap();
    let now = Utc::now();
    let (a, b) = tokio::join!(
        recovery::admit(&f.db, &op, now),
        recovery::admit(&f.db, &op, now)
    );
    assert_ne!(a.unwrap(), b.unwrap());
    assert!(
        !recovery::admit(&f.db, &op, now + chrono::Duration::minutes(2))
            .await
            .unwrap()
    );
    ops.update_one(
        doc! {"_id":id},
        doc! {"$set":{"create_observation_until":mongodb::bson::DateTime::now()}},
    )
    .await
    .unwrap();
    assert!(f.manager.observe(&f.machine).await.is_err());
    assert!(f.server.received_requests().await.unwrap().is_empty());
    let final_op = ops.find_one(doc! {"_id":id}).await.unwrap().unwrap();
    assert_eq!(
        final_op.error_code.as_deref(),
        Some("create_retry_limit_reached")
    );
    assert_eq!(final_op.state.as_str(), "failed");
    assert_eq!(final_op.retry_count, 10);
    assert!(final_op.terminal_at.is_some());
    f.db.drop().await.unwrap();
}

async fn pause_recovery_stop(f: &Fixture, machine: &ManagedMachine) -> ManagedMachine {
    crate::services::remote_machine_runtime::safety_pause(
        &f.db,
        None,
        machine,
        "expansion_deadline_exceeded",
    )
    .await
    .unwrap();
    current(f).await
}

async fn pause_recovery_pending(f: &Fixture, workspace: bool) -> ManagedMachine {
    let bound = bind_runtime(f).await;
    f.db.collection::<Document>(crate::models::remote_machine::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&bound.node_id},
            doc! {"$set":{"last_heartbeat_at":mongodb::bson::Bson::Null,
            "native_node_name":mongodb::bson::Bson::Null,"native_node_uid":mongodb::bson::Bson::Null,
            "native_node_bound_generation":mongodb::bson::Bson::Null,
            "pvc_uid":if workspace {bound.pvc_uid.clone()} else {None},
            "pvc_name":if workspace {bound.pvc_name.clone()} else {None}}},
        )
        .await
        .unwrap();
    let pending = current(f).await;
    mount_bound_resources(f, &pending, false).await;
    let mut pod = controlled_allocation(&pending, "Pod", pending.sandbox_uid.as_deref().unwrap());
    pod["metadata"]["name"] = json!("pending-pod");
    pod["metadata"]["uid"] = json!(pending.pod_uid);
    pod["spec"] = json!({"nodeName":null,"volumes":[{"name":"workspace","persistentVolumeClaim":{"claimName":"workspace"}}]});
    pod["status"] = json!({"phase":"Pending"});
    Mock::given(method("GET")).and(path("/api/v1/namespaces/nyxid-machine/pods"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"apiVersion":"v1","kind":"PodList","metadata":{"resourceVersion":"17"},"items":[pod]})))
        .with_priority(1).mount(&f.server).await;
    f.manager.observe_resource(&pending).await.unwrap();
    let saved = current(f).await;
    assert!(saved.native_node_name.is_none());
    assert!(!saved.native_observation.as_ref().unwrap().running);
    saved
}

#[tokio::test]
async fn pause_recovery_unscheduled_generation_resumes_with_or_without_initial_workspace() {
    for workspace in [true, false] {
        let f = fixture("pause_unscheduled_resume").await;
        let pending = pause_recovery_pending(&f, workspace).await;
        let stopping = pause_recovery_stop(&f, &pending).await;
        f.server.reset().await;
        mount_bound_resources(&f, &stopping, true).await;
        f.manager.observe(&stopping).await.unwrap();
        let paused = current(&f).await;
        assert_eq!(paused.resource_state, ResourceState::Paused);
        assert_eq!(paused.native_stop_unscheduled_generation, Some(1));
        assert_eq!(
            lifecycle::can_resume_without_retained_workspace(&paused),
            !workspace
        );
        let resuming = action_request(&f, &paused, LifecycleAction::Resume).await;
        let initialized = lifecycle::advance_runtime_generation(
            &f.db,
            &resuming.node_id,
            resuming.revision,
            1,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(initialized.predecessor_node_exempt_generation, Some(2));
        assert_eq!(
            initialized.workspace_unbound_exempt_generation,
            (!workspace).then_some(2)
        );
        f.server.reset().await;
        mount_bound_resources(&f, &initialized, true).await;
        f.manager.require_workspace(&initialized).await.unwrap();
        let initialized =
            crate::services::remote_machine_runtime::mark_submission(&f.db, &initialized)
                .await
                .unwrap();
        let mut successor = initialized.clone();
        successor.pod_uid = Some(uuid::Uuid::new_v4().to_string());
        successor.pvc_uid = Some(
            paused
                .pvc_uid
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        );
        successor.pvc_name = Some("workspace".into());
        successor.native_node_name = Some("new-node".into());
        successor.native_node_uid = Some("new-node-uid".into());
        f.server.reset().await;
        mount_bound_resources(&f, &successor, false).await;
        f.manager.observe(&initialized).await.unwrap();
        let running = current(&f).await;
        assert!(running.writer_admitted);
        assert!(running.native_observation.as_ref().unwrap().running);
        assert_eq!(running.native_node_bound_generation, Some(2));
        assert!(running.native_uncertainty.is_none());
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn pause_recovery_successor_pending_preserves_predecessor_and_binds_new_node() {
    for stop_pending in [false, true] {
        let f = fixture("pause_successor_pending").await;
        let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
        let effect = resume_effect(&f, &resuming).await;
        assert!(f.manager.apply_effect(&effect).await.is_err());
        let initialized = current(&f).await;
        let mut successor = initialized.clone();
        successor.pod_uid = Some(uuid::Uuid::new_v4().to_string());
        successor.native_pod_name = Some("pending-successor".into());
        f.server.reset().await;
        mount_bound_resources(&f, &successor, false).await;
        let mut pod =
            controlled_allocation(&successor, "Pod", successor.sandbox_uid.as_deref().unwrap());
        pod["metadata"]["uid"] = json!(successor.pod_uid);
        pod["metadata"]["name"] = json!("pending-successor");
        pod["spec"] = json!({"nodeName":null,"volumes":[{"name":"workspace","persistentVolumeClaim":{"claimName":successor.pvc_name}}]});
        pod["status"] = json!({"phase":"Pending"});
        Mock::given(method("GET")).and(path("/api/v1/namespaces/nyxid-machine/pods"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"kind":"PodList","apiVersion":"v1","metadata":{"resourceVersion":"17"},"items":[pod]})))
            .with_priority(1).mount(&f.server).await;
        f.manager.observe_resource(&initialized).await.unwrap();
        let pending = current(&f).await;
        assert_eq!(pending.native_node_name, initialized.native_node_name);
        assert_eq!(pending.native_node_uid, initialized.native_node_uid);
        assert_eq!(pending.native_node_bound_generation, Some(1));
        f.server.reset().await;
        if stop_pending {
            let stopping = pause_recovery_stop(&f, &pending).await;
            mount_bound_resources(&f, &stopping, true).await;
            f.manager.observe(&stopping).await.unwrap();
            assert_eq!(current(&f).await.resource_state, ResourceState::Paused);
        } else {
            successor.native_node_name = Some("node-b".into());
            successor.native_node_uid = Some("uid-b".into());
            mount_bound_resources(&f, &successor, false).await;
            f.manager.observe_resource(&pending).await.unwrap();
            let saved = current(&f).await;
            assert!(saved.native_uncertainty.is_none());
            assert_eq!(saved.native_node_name, successor.native_node_name);
            assert_eq!(saved.native_node_uid, successor.native_node_uid);
            assert_eq!(saved.native_node_bound_generation, Some(2));
        }
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn pause_recovery_legacy_and_unbound_workspace_exemptions_fail_closed() {
    let f = fixture("pause_legacy_exemptions").await;
    let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
    let effect = resume_effect(&f, &resuming).await;
    assert!(f.manager.apply_effect(&effect).await.is_err());
    let initialized = current(&f).await;
    mount_bound_resources(&f, &initialized, true).await;
    let mut legacy = initialized.clone();
    legacy.native_node_name = None;
    legacy.native_node_uid = None;
    legacy.predecessor_node_exempt_generation = None;
    assert!(f.manager.require_resume_node_health(&legacy).await.is_err());
    let mut broken = initialized.clone();
    broken.pvc_uid = None;
    broken.workspace_unbound_exempt_generation = None;
    assert!(f.manager.require_workspace(&broken).await.is_err());
    assert_eq!(
        current(&f).await.native_uncertainty.as_deref(),
        Some("workspace_binding_missing")
    );
    f.db.drop().await.unwrap();
    let f = fixture("pause_exempt_owned_workspace").await;
    let resuming = Box::pin(pending_resume_after_old_cutoff(&f)).await;
    let effect = resume_effect(&f, &resuming).await;
    assert!(f.manager.apply_effect(&effect).await.is_err());
    let mut initialized = current(&f).await;
    mount_bound_resources(&f, &initialized, true).await;
    initialized.pvc_uid = None;
    initialized.workspace_unbound_exempt_generation = Some(2);
    assert!(f.manager.require_workspace(&initialized).await.is_err());
    assert!(
        current(&f).await.native_uncertainty.is_none(),
        "owned PVC must be observed, never bypassed"
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn pause_recovery_unknown_submission_never_creates_suspended_sandbox() {
    let f = fixture("pause_unknown_dispatch").await;
    Mock::given(method("GET"))
        .and(path(sandbox_path(&f.machine)))
        .respond_with(ResponseTemplate::new(404))
        .mount(&f.server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(sandbox_path(&f.machine)))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&f.server)
        .await;
    assert!(f.manager.apply_effect(&f.effect).await.is_err());
    let submitted = current(&f).await;
    crate::services::remote_machine_runtime::safety_pause(
        &f.db,
        None,
        &submitted,
        "expansion_deadline_exceeded",
    )
    .await
    .unwrap();
    let stopping = current(&f).await;
    let effect =
        f.db.collection::<MachineEffectOutbox>(OUTBOX)
            .find_one(doc! {"operation_id":&stopping.active_operation_id})
            .await
            .unwrap()
            .unwrap();
    let error = f.manager.apply_effect(&effect).await.unwrap_err();
    assert_eq!(
        super::pause_error_code(&error),
        "pause_creation_result_unknown"
    );
    assert_eq!(current(&f).await.resource_state, ResourceState::Stopping);
    assert!(f.manager.observe(&stopping).await.is_err());
    assert_eq!(
        f.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.method.as_str() == "PATCH")
            .count(),
        1
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn pause_recovery_free_generation_one_never_dispatched_finishes_locally() {
    let f = fixture("pause_free_before_dispatch").await;
    let initialized = lifecycle::advance_runtime_generation(
        &f.db,
        &f.machine.node_id,
        f.machine.revision,
        0,
        None,
        None,
    )
    .await
    .unwrap();
    crate::services::remote_machine_runtime::safety_pause(
        &f.db,
        None,
        &initialized,
        "expansion_deadline_exceeded",
    )
    .await
    .unwrap();
    let stopping = current(&f).await;
    f.manager.observe(&stopping).await.unwrap();
    let paused = current(&f).await;
    assert_eq!(paused.resource_state, ResourceState::Paused);
    assert!(crate::services::remote_machine_runtime::has_verified_zero_runtime_stop(&paused));
    assert!(f.server.received_requests().await.unwrap().is_empty());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn pause_recovery_due_reservation_is_shared_and_generic_progress_preserves_blocker() {
    use crate::models::remote_machine_operation::{COLLECTION_NAME as OPS, MachineOperation};
    let f = fixture("pause_shared_backoff").await;
    let bound = bind_runtime(&f).await;
    let stopping = pause_recovery_stop(&f, &bound).await;
    let op = stopping.active_operation_id.as_deref().unwrap();
    let (one, two) = tokio::join!(
        f.manager.reserve_pause_attempt(&stopping),
        f.manager.reserve_pause_attempt(&stopping)
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    assert_ne!(
        one.is_some(),
        two.is_some(),
        "only one replica can reserve the due attempt"
    );
    let reservation = one.or(two).unwrap();
    assert!(
        f.manager
            .reserve_pause_attempt(&stopping)
            .await
            .unwrap()
            .is_none()
    );
    f.manager
        .progress(op, "pause_kubernetes_access_denied")
        .await
        .unwrap();
    f.manager
        .finish_pause_attempt(&stopping, reservation, true)
        .await
        .unwrap();
    let before =
        f.db.collection::<MachineOperation>(OPS)
            .find_one(doc! {"_id":op})
            .await
            .unwrap()
            .unwrap();
    for generic in ["runtime_evidence_pending", "sandbox_effect_pending"] {
        f.manager.progress(op, generic).await.unwrap();
    }
    let saved =
        f.db.collection::<MachineOperation>(OPS)
            .find_one(doc! {"_id":op})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        saved.error_code.as_deref(),
        Some("pause_kubernetes_access_denied")
    );
    assert_eq!(saved.retry_count, 1);
    assert_eq!(saved.next_attempt_at, before.next_attempt_at);
    assert!(
        lifecycle::safe_operation_view(&saved)
            .error_message
            .unwrap()
            .contains("permissions")
    );
    for (retries, seconds) in [
        (0, 10),
        (4, 10),
        (5, 20),
        (6, 40),
        (7, 80),
        (8, 160),
        (9, 300),
        (200, 300),
    ] {
        assert_eq!(super::pause_backoff_seconds(retries), seconds);
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn pause_recovery_scheduled_stop_reports_node_lease_and_inventory_blockers() {
    for (resource, status, code) in [
        ("node", 404, "pause_node_health_pending"),
        ("node-name", 200, "pause_native_uncertainty"),
        ("node", 403, "pause_kubernetes_access_denied"),
        ("lease", 404, "pause_node_health_pending"),
        ("lease", 403, "pause_kubernetes_access_denied"),
        ("lease-expired", 200, "pause_node_health_pending"),
        ("pv", 403, "pause_kubernetes_access_denied"),
        ("pod", 200, "pause_pod_still_present"),
        ("suspension", 200, "pause_suspension_unconfirmed"),
    ] {
        let f = fixture("pause_scheduled_blockers").await;
        let bound = bind_runtime(&f).await;
        mount_bound_resources(&f, &bound, false).await;
        f.manager.observe(&bound).await.unwrap();
        let stopping = pause_recovery_stop(&f, &current(&f).await).await;
        f.server.reset().await;
        mount_bound_resources(&f, &stopping, resource != "pod" && resource != "suspension").await;
        let node = stopping.native_node_name.as_deref().unwrap();
        let endpoint = match resource {
            "node" | "node-name" => Some(format!("/api/v1/nodes/{node}")),
            "lease" | "lease-expired" => Some(format!(
                "/apis/coordination.k8s.io/v1/namespaces/kube-node-lease/leases/{node}"
            )),
            "pv" => Some(format!(
                "/api/v1/persistentvolumes/{}",
                stopping.native_pv_name.as_deref().unwrap()
            )),
            _ => None,
        };
        if let Some(endpoint) = endpoint {
            let response = if resource == "node-name" {
                ResponseTemplate::new(200).set_body_json(json!({"kind":"Node","apiVersion":"v1", "metadata":{"name":"foreign-node","uid":stopping.native_node_uid,"resourceVersion":"1"},"status":{"conditions":[{"type":"Ready","status":"True"}]}}))
            } else if resource == "lease-expired" {
                ResponseTemplate::new(200).set_body_json(json!({"kind":"Lease","apiVersion":"coordination.k8s.io/v1",
                "metadata":{"name":node,"namespace":"kube-node-lease","uid":"lease","resourceVersion":"1","ownerReferences":[{"apiVersion":"v1","kind":"Node","name":node,"uid":stopping.native_node_uid}]},
                "spec":{"holderIdentity":node,"renewTime":(Utc::now()-chrono::Duration::minutes(1)).to_rfc3339(),"leaseDurationSeconds":40}}))
            } else {
                ResponseTemplate::new(status).set_body_string("private-upstream")
            };
            Mock::given(method("GET"))
                .and(path(endpoint))
                .respond_with(response)
                .with_priority(1)
                .mount(&f.server)
                .await;
        }
        if matches!(resource, "pod" | "suspension") {
            let mut object = sandbox(&stopping, stopping.sandbox_uid.as_deref().unwrap());
            object["spec"]["operatingMode"] = json!("Suspended");
            object["spec"]
                .as_object_mut()
                .unwrap()
                .remove("shutdownTime");
            object["status"]["conditions"][1]["reason"] = json!("PodTerminating");
            Mock::given(method("GET"))
                .and(path(sandbox_path(&stopping)))
                .respond_with(ResponseTemplate::new(200).set_body_json(object))
                .with_priority(1)
                .mount(&f.server)
                .await;
        }
        if resource == "suspension" {
            Mock::given(method("GET")).and(path("/api/v1/namespaces/nyxid-machine/pods"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"kind":"PodList","apiVersion":"v1","metadata":{"resourceVersion":"18"},"items":[]}))).with_priority(1).mount(&f.server).await;
            Mock::given(method("GET"))
                .and(path(format!(
                    "/api/v1/namespaces/nyxid-machine/pods/{}",
                    stopping.native_pod_name.as_deref().unwrap()
                )))
                .respond_with(ResponseTemplate::new(404))
                .with_priority(1)
                .mount(&f.server)
                .await;
        }
        let error = f.manager.observe(&stopping).await.unwrap_err();
        assert_eq!(super::pause_error_code(&error), code, "{resource}");
        let saved = current(&f).await;
        assert_eq!(saved.resource_state, ResourceState::Stopping);
        if resource == "node-name" {
            assert_eq!(
                saved.native_uncertainty.as_deref(),
                Some("predecessor_node_identity_conflict")
            );
            f.server.reset().await;
            mount_bound_resources(&f, &saved, true).await;
            assert!(f.manager.observe(&saved).await.is_err());
            assert_eq!(
                current(&f).await.native_uncertainty,
                saved.native_uncertainty,
                "healthy retries never clear investigation"
            );
        } else {
            assert!(saved.native_uncertainty.is_none(), "{resource}");
        }
        assert!(!crate::services::remote_machine_native::predecessor_stopped(&saved));
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn pause_recovery_pre_sandbox_resume_recovers_lost_creation_response() {
    use crate::services::{
        remote_machine_operation_service as operations, remote_machine_runtime as runtime,
    };
    let f = fixture("pause_resume_lost_creation").await;
    let initialized = lifecycle::advance_runtime_generation(
        &f.db,
        &f.machine.node_id,
        f.machine.revision,
        0,
        None,
        None,
    )
    .await
    .unwrap();
    runtime::safety_pause(&f.db, None, &initialized, "expansion_deadline_exceeded")
        .await
        .unwrap();
    let stopping = current(&f).await;
    assert!(
        runtime::finalize_never_submitted(&f.db, None, &stopping)
            .await
            .unwrap()
    );
    let paused = current(&f).await;
    let resuming = action_request(&f, &paused, LifecycleAction::Resume).await;
    let initialized = lifecycle::advance_runtime_generation(
        &f.db,
        &resuming.node_id,
        resuming.revision,
        resuming.runtime_generation,
        None,
        None,
    )
    .await
    .unwrap();
    let effect = resume_effect(&f, &initialized).await;
    let marked = runtime::mark_submission(&f.db, &initialized).await.unwrap();
    operations::begin_submission(&f.db, &marked, &effect)
        .await
        .unwrap();
    let mut response = marked.clone();
    response.sandbox_uid = Some(uuid::Uuid::new_v4().to_string());
    mount_bound_resources(&f, &response, false).await;
    f.manager.observe_resource(&marked).await.unwrap();
    let recovered = current(&f).await;
    assert_eq!(recovered.sandbox_uid, response.sandbox_uid);
    assert!(recovered.native_uncertainty.is_none());
    assert_eq!(recovered.runtime_generation, 2);
    f.db.drop().await.unwrap();
}
