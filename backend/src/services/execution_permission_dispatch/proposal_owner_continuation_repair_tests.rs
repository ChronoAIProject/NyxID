//! Regressions for ordinary evidence, optional readiness and retained worker/cohort fences.
use super::*;
use futures::TryStreamExt;

async fn read_request(f: &Fixture, id: &str) -> ApprovalRequest {
    f.state
        .db
        .collection::<ApprovalRequest>("approval_requests")
        .find_one(doc! {"_id": id})
        .await
        .unwrap()
        .unwrap()
}

async fn optional_readiness_error(f: &Fixture) {
    let result = f
        .state
        .db
        .collection::<Document>("security_rollouts")
        .update_one(
            doc! {"capability": proposals::continuation::READINESS},
            doc! {"$set": {"active_since": "unreadable activation"}},
        )
        .await
        .unwrap();
    assert_eq!(result.matched_count, 1);
    assert!(
        crate::services::security_readiness_service::serving_report(
            &f.state.db,
            proposals::continuation::READINESS,
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn owner_permission_repair_unmarked_evidence_has_no_dispatch_limit() {
    for marker in [
        None,
        Some(bson::Bson::Null),
        Some(bson::Bson::Int32(2)),
        Some(bson::Bson::Int32(99)),
    ] {
        let (f, row) = assistant("repair_unmarked_evidence").await;
        if marker.is_none() {
            // A missing release must stay bounded as retained history grows,
            // including the v5 envelope stored in the v4 arm.
            let mut history = Vec::new();
            for version in proposals::v3::AssistantVersion::ALL {
                for n in 0..512 {
                    let storage = if version == proposals::v3::AssistantVersion::V5 {
                        4
                    } else {
                        version.number()
                    };
                    history.push(doc! {
                        "_id":format!("historic-{}-{n}",version.number()),
                        "execution_proposal": {
                            "version": version.number() as i32,
                            format!("v{storage}"): {
                                "conversation_id":"historical-conversation",
                                "owner_continuation": {
                                    "released_turn_id":format!("release-{}-{n}",version.number()),
                                },
                            },
                        },
                    });
                }
            }
            f.state
                .db
                .collection::<Document>("approval_requests")
                .insert_many(history)
                .await
                .unwrap();
            let explain = |filter| doc! {"explain":{"find":"approval_requests","filter":filter},"verbosity":"executionStats"};
            let lookup = proposals::effects::release_lookup(&row.id, "missing-release");
            let before = f
                .state
                .db
                .run_command(explain(lookup.clone()))
                .await
                .unwrap();
            fn examined(plan: &Document) -> i64 {
                match plan
                    .get_document("executionStats")
                    .unwrap()
                    .get("totalDocsExamined")
                    .unwrap()
                {
                    bson::Bson::Int32(n) => i64::from(*n),
                    bson::Bson::Int64(n) => *n,
                    _ => panic!("numeric executionStats document count"),
                }
            }
            assert!(
                examined(&before) >= 2048,
                "unindexed control must scan retained history"
            );
            proposals::effects::ensure_indexes(&f.state.db)
                .await
                .unwrap();
            let after = f.state.db.run_command(explain(lookup)).await.unwrap();
            assert!(
                examined(&after) <= 4,
                "indexed misses must not scan retained history"
            );
            for version in proposals::v3::AssistantVersion::ALL {
                let lookup = proposals::effects::release_lookup(
                    "historical-conversation",
                    &format!("release-{}-0", version.number()),
                );
                let plan = f
                    .state
                    .db
                    .run_command(explain(lookup.clone()))
                    .await
                    .unwrap();
                assert!(
                    examined(&plan) <= 4,
                    "indexed hits must remain bounded for every retained version"
                );
                let saved = f
                    .state
                    .db
                    .collection::<Document>("approval_requests")
                    .find_one(lookup)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    saved.get_str("_id").unwrap(),
                    format!("historic-{}-0", version.number())
                );
            }
        }
        let auth = f.auth().await;
        let chat = auth.assistant_chat.as_deref().unwrap();
        let root = &row
            .active_turn
            .as_ref()
            .unwrap()
            .execution_task
            .as_ref()
            .unwrap()
            .task
            .root_id;
        let entries: Vec<_> = (0..128)
            .map(|n| doc! {"operation": format!("earlier-{n}")})
            .collect();
        let mut set = doc! {"execution_dispatches": &entries};
        let update = if let Some(marker) = marker.as_ref() {
            set.insert("execution_dispatch_evidence_version", marker.clone());
            doc! {"$set": set}
        } else {
            doc! {"$set": set, "$unset": {"execution_dispatch_evidence_version": ""}}
        };
        f.state
            .db
            .collection::<Document>("assistant_messages")
            .update_one(doc! {"_id":root}, update)
            .await
            .unwrap();
        let mut session = f.state.db.client().start_session().await.unwrap();
        session.start_transaction().await.unwrap();
        for n in 0..130 {
            let result = proposals::effects::record(
                &f.state.db,
                &mut session,
                chat,
                &f.connection,
                "effect",
                &format!("new-{n}"),
                "grant",
            )
            .await;
            if marker.as_ref().is_none_or(|m| *m == bson::Bson::Null) {
                result.unwrap();
            } else {
                assert!(
                    result.is_err(),
                    "marked/unknown versions retain their refusal"
                );
                break;
            }
        }
        session.commit_transaction().await.unwrap();
        let saved = f
            .state
            .db
            .collection::<Document>("assistant_messages")
            .find_one(doc! {"_id":root})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.get_array("execution_dispatches").unwrap().len(), 128);
        assert_eq!(
            saved.get("execution_dispatch_evidence_version"),
            marker.as_ref()
        );
        assert!(f.server.received_requests().await.unwrap().is_empty());
        f.cleanup().await;
    }
}

#[tokio::test]
async fn owner_permission_repair_optional_readiness_error_keeps_admission_and_execution() {
    // The real admission transaction remains usable and leaves the new root unmarked.
    let (f, row) = assistant("repair_readiness_admission").await;
    finish(&f, &row, "Ready").await;
    optional_readiness_error(&f).await;
    let request = engine::TurnRequest {
        conversation_id: Some(row.id.clone()),
        text: "Ordinary next request".into(),
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: vec![],
        agent_id: None,
        model: None,
        access_mode: None,
    };
    let mut start: engine::TurnStart = (&request).into();
    start.execution_enrollment = true;
    let fresh = engine::begin_turn(&f.state.db, &f.owner, start, &f.state.encryption_keys)
        .await
        .unwrap();
    let root = &fresh
        .active_turn
        .as_ref()
        .unwrap()
        .execution_task
        .as_ref()
        .unwrap()
        .task
        .root_id;
    let saved = f
        .state
        .db
        .collection::<Document>("assistant_messages")
        .find_one(doc! {"_id":root})
        .await
        .unwrap()
        .unwrap();
    assert!(!saved.contains_key("execution_dispatch_evidence_version"));
    f.cleanup().await;

    // Both bind_batch and the pre-send optional lookup see an actual read error.
    let (f, row) = assistant("repair_readiness_execution").await;
    assert_eq!(
        sheet_call(&f, "PUT", "Acceptance!A1:B1", Some(&values()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let request = proposal(&f).await;
    proposals::decide(
        &f.state,
        &f.owner,
        &request.id,
        &decision(&request, "operation"),
    )
    .await
    .unwrap();
    finish(&f, &row, "Waiting").await;
    let resumed = event_turn(&f, &row).await;
    optional_readiness_error(&f).await;
    let credential = load_credential(&f, &resumed).await;
    let egress = crate::handlers::assistant_nyxagent::http_egress(
        f.state.clone(),
        test_utils::test_auth_user(&f.owner),
    );
    assert!(matches!(
        proposals::resume_turn(&f.state, egress.as_ref(), &resumed, &credential)
            .await
            .unwrap(),
        Some(proposals::ResumeOutcome::Receipt(_))
    ));
    let saved = read_request(&f, &request.id).await;
    assert_eq!(proposals::proposal(&saved).unwrap().state, "completed");
    let intent = proposals::proposal(&saved)
        .unwrap()
        .owner_continuation
        .as_ref()
        .unwrap();
    assert_eq!(intent.version, 0);
    assert!(intent.blocked);
    assert!(intent.handoff.is_none() && intent.released_turn_id.is_none());
    assert_eq!(intent.batch.as_ref().unwrap(), &vec![request.id.clone()]);
    assert_eq!(
        intent.admission_handoff.as_ref().unwrap().request_ids,
        vec![request.id.clone()]
    );
    assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
    f.cleanup().await;
}

#[tokio::test]
async fn owner_permission_repair_lost_worker_cannot_mutate_presend_recovery_or_withhold() {
    for transition in ["claim", "reclaim", "recover", "cancel", "withhold"] {
        for loss in ["stop", "turn", "claim", "key", "lease", "fallback_lease"] {
            let (f, row) = assistant("repair_worker_fence").await;
            assert_eq!(
                sheet_call(&f, "PUT", "Acceptance!A1:B1", Some(&values()))
                    .await
                    .0,
                StatusCode::FORBIDDEN
            );
            let request = proposal(&f).await;
            proposals::decide(
                &f.state,
                &f.owner,
                &request.id,
                &decision(&request, "operation"),
            )
            .await
            .unwrap();
            finish(&f, &row, "Waiting").await;
            let mut resumed = event_turn(&f, &row).await;
            let credential = load_credential(&f, &resumed).await;
            let egress = crate::handlers::assistant_nyxagent::http_egress(
                f.state.clone(),
                test_utils::test_auth_user(&f.owner),
            );
            let version = proposals::v3::AssistantVersion::of(&request).unwrap();
            if transition == "withhold" {
                assert!(matches!(
                    proposals::resume_turn(&f.state, egress.as_ref(), &resumed, &credential)
                        .await
                        .unwrap(),
                    Some(proposals::ResumeOutcome::Continue(_))
                ));
                resumed.active_turn.as_mut().unwrap().events.push(
                    crate::services::assistant_team_service::event(
                        "notice",
                        "ordinary".into(),
                        None,
                    ),
                );
            } else {
                f.state
                    .db
                    .collection::<Document>("security_replicas")
                    .update_many(
                        doc! {},
                        doc! {"$pull":{"capabilities":proposals::continuation::READINESS}},
                    )
                    .await
                    .unwrap();
            }
            if transition == "reclaim" {
                let saved = read_request(&f, &request.id).await;
                let p = proposals::proposal(&saved).unwrap();
                f.state.db.collection::<Document>("approval_requests").update_one(doc! {"_id":&request.id}, version.update(doc! {"$set": {
                    "execution_proposal.v1.state":"preparing", "execution_proposal.v1.claim_id":"older-claim",
                    "execution_proposal.v1.claimed_at":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::minutes(3)),
                }})).await.unwrap();
                f.state
                    .db
                    .collection::<Document>("approval_grants")
                    .update_one(
                        doc! {"_id":&p.grant_id},
                        doc! {"$set":{"execution_use":{
                            "version":VERSION as i32,"state":"claimed","operation_id":&p.effect_id,
                            "claim_id":"older-claim","claimed_at":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::minutes(3)),
                            "prepared_digest":&p.prepared_digest,"dispatched_at":bson::Bson::Null,
                        }}},
                    )
                    .await
                    .unwrap();
            }
            if transition == "recover" {
                f.state.db.collection::<Document>("approval_requests").update_one(doc! {"_id":&request.id}, version.update(doc! {"$set": {
                    "execution_proposal.v1.state":"dispatched", "execution_proposal.v1.claim_id":"older-claim",
                    "execution_proposal.v1.claimed_at":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::minutes(3)),
                }})).await.unwrap();
            }
            if transition == "cancel" {
                let root = &resumed
                    .active_turn
                    .as_ref()
                    .unwrap()
                    .execution_task
                    .as_ref()
                    .unwrap()
                    .task
                    .root_id;
                f.state
                    .db
                    .collection::<Document>("assistant_messages")
                    .update_one(
                        doc! {"_id":root},
                        doc! {"$set":{"execution_task.cancelled":true}},
                    )
                    .await
                    .unwrap();
            }
            let expired = bson::DateTime::from_chrono(Utc::now() - chrono::Duration::hours(2));
            let change = match loss {
                "stop" => doc! {"active_turn.stop_requested":true},
                "turn" => doc! {"active_turn.turn_id":"successor-turn"},
                "claim" => {
                    doc! {"active_turn.execution_attempt":{"epoch":99,"claim_id":"successor-claim"}}
                }
                "key" => doc! {"credential_api_key_id":"successor-key"},
                "lease" => doc! {"active_turn.lease_expires_at":expired},
                _ => {
                    doc! {"active_turn.lease_expires_at":bson::Bson::Null,"active_turn.started_at":expired}
                }
            };
            f.state
                .db
                .collection::<Document>("assistant_conversations")
                .update_one(doc! {"_id":&row.id}, doc! {"$set":change})
                .await
                .unwrap();
            let before = f
                .state
                .db
                .collection::<Document>("approval_requests")
                .find_one(doc! {"_id":&request.id})
                .await
                .unwrap()
                .unwrap();
            let grants: Vec<Document> = f
                .state
                .db
                .collection("approval_grants")
                .find(doc! {})
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
            assert!(
                proposals::resume_turn(&f.state, egress.as_ref(), &resumed, &credential)
                    .await
                    .is_err(),
                "{transition}/{loss}"
            );
            let after = f
                .state
                .db
                .collection::<Document>("approval_requests")
                .find_one(doc! {"_id":&request.id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                after, before,
                "{transition}/{loss}: proposal mutation must roll back"
            );
            let after_grants: Vec<Document> = f
                .state
                .db
                .collection("approval_grants")
                .find(doc! {})
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
            assert_eq!(
                after_grants, grants,
                "{transition}/{loss}: grant mutation must roll back"
            );
            assert_eq!(
                f.server.received_requests().await.unwrap().len(),
                usize::from(transition == "withhold")
            );
            f.cleanup().await;
        }
    }
}

#[tokio::test]
async fn owner_permission_repair_released_or_delivered_replay_does_not_block_fresh_cohort() {
    for (prior, old_first) in [
        ("released", true),
        ("released", false),
        ("delivered", true),
        ("delivered", false),
    ] {
        let (f, row) = assistant("repair_fresh_cohort").await;
        for range in ["Acceptance!A1:B1", "Other!A1:B1"] {
            assert_eq!(
                sheet_call(&f, "PUT", range, Some(&values())).await.0,
                StatusCode::FORBIDDEN
            );
        }
        let requests: Vec<ApprovalRequest> = f
            .state
            .db
            .collection("approval_requests")
            .find(doc! {"status":"pending"})
            .sort(doc! {"_id":1})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(requests.len(), 2);
        let (first, fresh) = (&requests[0], &requests[1]);
        proposals::decide(&f.state, &f.owner, &first.id, &decision(first, "operation"))
            .await
            .unwrap();
        finish(&f, &row, "Waiting").await;
        let resumed = event_turn(&f, &row).await;
        let credential = load_credential(&f, &resumed).await;
        let egress = crate::handlers::assistant_nyxagent::http_egress(
            f.state.clone(),
            test_utils::test_auth_user(&f.owner),
        );
        let Some(proposals::ResumeOutcome::Continue(first_continuation)) =
            proposals::resume_turn(&f.state, egress.as_ref(), &resumed, &credential)
                .await
                .unwrap()
        else {
            panic!("first fresh cohort must continue")
        };
        assert!(
            first_continuation
                .release(&f.state, &resumed, &credential)
                .await
                .unwrap()
        );
        if prior == "delivered" {
            let version = proposals::v3::AssistantVersion::of(first).unwrap();
            f.state.db.collection::<Document>("approval_requests").update_one(doc! {"_id":&first.id}, version.update(doc! {"$set": {
                "execution_proposal.v1.delivered_turn_id":&resumed.active_turn.as_ref().unwrap().turn_id,
                "execution_proposal.v1.owner_continuation.released_turn_id":bson::Bson::Null,
            }})).await.unwrap();
        }
        let before = read_request(&f, &first.id).await;
        let replay = resumed.active_turn.as_ref().unwrap().events.clone();
        finish(&f, &resumed, "The first reviewed write completed").await;
        if old_first {
            engine::push_events(&f.state.db, &f.owner, &row.id, replay.clone())
                .await
                .unwrap()
                .unwrap();
        }
        proposals::decide(&f.state, &f.owner, &fresh.id, &decision(fresh, "operation"))
            .await
            .unwrap();
        if !old_first {
            engine::push_events(&f.state.db, &f.owner, &row.id, replay)
                .await
                .unwrap()
                .unwrap();
        }
        let resumed = event_turn(&f, &row).await;
        let expected = if old_first {
            [&first.id, &fresh.id]
        } else {
            [&fresh.id, &first.id]
        };
        assert_eq!(
            resumed
                .active_turn
                .as_ref()
                .unwrap()
                .events
                .iter()
                .map(|event| event.id.clone())
                .collect::<Vec<_>>(),
            expected
                .iter()
                .map(|id| format!("execution-decision:{id}"))
                .collect::<Vec<_>>()
        );
        let credential = load_credential(&f, &resumed).await;
        let Some(proposals::ResumeOutcome::Continue(continuation)) =
            proposals::resume_turn(&f.state, egress.as_ref(), &resumed, &credential)
                .await
                .unwrap()
        else {
            panic!("{prior} replay must not withhold fresh work")
        };
        let saved = read_request(&f, &fresh.id).await;
        let p = proposals::proposal(&saved).unwrap();
        assert_eq!(
            p.owner_continuation
                .as_ref()
                .unwrap()
                .batch
                .as_ref()
                .unwrap()
                .as_slice(),
            std::slice::from_ref(&fresh.id)
        );
        assert!(!p.owner_continuation.as_ref().unwrap().blocked);
        assert!(
            continuation
                .release(&f.state, &resumed, &credential)
                .await
                .unwrap()
        );
        assert_eq!(f.server.received_requests().await.unwrap().len(), 2);
        let after = read_request(&f, &first.id).await;
        assert_eq!(
            bson::to_bson(&proposals::proposal(&after).unwrap().owner_continuation).unwrap(),
            bson::to_bson(&proposals::proposal(&before).unwrap().owner_continuation).unwrap()
        );
        assert!(matches!(
            proposals::resume_turn(&f.state, egress.as_ref(), &resumed, &credential)
                .await
                .unwrap(),
            Some(proposals::ResumeOutcome::Receipt(_))
        ));
        assert_eq!(f.server.received_requests().await.unwrap().len(), 2);
        f.cleanup().await;
    }
}

#[tokio::test]
async fn owner_permission_repair_owner_reconciliation_failure_survives_eligibility_narrowing() {
    for cohort in ["single", "mixed", "unready", "source_unavailable"] {
        let (f, row) = assistant("repair_owner_reconciliation").await;
        assert_eq!(
            sheet_call(&f, "PUT", "Acceptance!A1:B1", Some(&values()))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        if cohort == "mixed" {
            assert_eq!(
                sheet_call(&f, "PUT", "Other!A1:B1", Some(&values()))
                    .await
                    .0,
                StatusCode::FORBIDDEN
            );
        }
        let requests: Vec<ApprovalRequest> = f
            .state
            .db
            .collection("approval_requests")
            .find(doc! {"status":"pending"})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        for request in &requests {
            proposals::decide(
                &f.state,
                &f.owner,
                &request.id,
                &decision(request, "operation"),
            )
            .await
            .unwrap();
        }
        finish(&f, &row, "Waiting").await;
        let resumed = event_turn(&f, &row).await;
        let credential = load_credential(&f, &resumed).await;
        if cohort == "unready" {
            f.state
                .db
                .collection::<Document>("security_replicas")
                .update_many(
                    doc! {},
                    doc! {"$pull":{"capabilities":proposals::continuation::READINESS}},
                )
                .await
                .unwrap();
        }
        if cohort == "source_unavailable" {
            let root = &resumed
                .active_turn
                .as_ref()
                .unwrap()
                .execution_task
                .as_ref()
                .unwrap()
                .task
                .root_id;
            f.state
                .db
                .collection::<Document>("assistant_messages")
                .update_one(doc! {"_id":root}, doc! {"$set":{"author":"guest"}})
                .await
                .unwrap();
        }
        let fault = proposals::owner_lookup_test::Fault::arm(&f.state.db, None);
        let egress = crate::handlers::assistant_nyxagent::http_egress(
            f.state.clone(),
            test_utils::test_auth_user(&f.owner),
        );
        assert!(matches!(
            proposals::resume_turn(&f.state, egress.as_ref(), &resumed, &credential).await,
            Err(AppError::Internal(_))
        ));
        assert_eq!(
            fault.lookups(),
            1,
            "{cohort}: owner reconciliation remains required"
        );
        assert_eq!(fault.receipts(), 0);
        assert_eq!(
            f.server.received_requests().await.unwrap().len(),
            requests.len()
        );
        for request in &requests {
            assert_eq!(
                proposals::proposal(&read_request(&f, &request.id).await)
                    .unwrap()
                    .state,
                "completed"
            );
        }
        drop(fault);
        let outcome = proposals::resume_turn(&f.state, egress.as_ref(), &resumed, &credential)
            .await
            .unwrap();
        assert!(outcome.is_some());
        assert_eq!(
            f.server.received_requests().await.unwrap().len(),
            requests.len()
        );
        f.cleanup().await;
    }
}
