//! Feedback route tests (Issue 9) and reply-context logging tests (addendum
//! A1). Shared fixtures initialize every assistant message/group field in one
//! place, so new model fields are added here once.
use axum::http::StatusCode;
use chrono::{Duration, Utc};
use mongodb::bson::{self, Document, doc};
use serde_json::{Value, json};
use uuid::Uuid;

use super::curation_tests::{Fixture, fixture, request};
use crate::{
    crypto::jwt,
    models::{
        assistant_group::{
            AssistantGroup, COLLECTION_NAME as GROUPS, GroupMessage,
            MESSAGES_COLLECTION_NAME as GROUP_MESSAGES,
        },
        assistant_message::{AssistantMessage, COLLECTION_NAME as ASSISTANT_MESSAGES},
        assistant_message_feedback::{AssistantMessageFeedback, COLLECTION_NAME as FEEDBACK},
        user::{COLLECTION_NAME as USERS, User, UserType},
    },
    test_utils,
};

mod fixtures {
    use crate::models::{
        assistant_conversation::TurnActivity,
        assistant_group::{AssistantGroup, GroupMessage},
        assistant_message::AssistantMessage,
    };
    use chrono::Utc;

    /// A completed assistant reply; override fields with struct update syntax.
    pub fn message(id: String, conversation_id: String, user_id: String) -> AssistantMessage {
        AssistantMessage {
            supplemental_result_claims: Vec::new(),
            skill_actions: Vec::new(),
            automation_work: None,
            execution_task: None,
            delegated_images: Default::default(),
            media_event_ids: Vec::new(),
            media_queue_notice_id: None,
            media_pending: None,
            media_bound: None,
            platform_delivery_recovery_queued: false,
            platform_reply: None,
            platform_origin: None,
            author: None,
            activity_total: 0,
            report_to: None,
            continuation_of: None,
            retry_of: None,
            retry_claimed_by: None,
            activity_count: None,
            turn_metadata: None,
            error_detail: None,
            specialist_id: None,
            upstream_error_code: None,
            steering: None,
            voice: None,
            execution_pending: false,
            id,
            conversation_id,
            user_id,
            seq: 1,
            turn_id: "feedback-turn".into(),
            role: "assistant".into(),
            text: "reply".into(),
            status: "completed".into(),
            error_code: None,
            created_at: Utc::now(),
            activities: vec![],
            attachments: vec![],
            origin: None,
            via: None,
        }
    }

    pub fn activity(label: &str, status: &str) -> TurnActivity {
        TurnActivity {
            memory_recovery: None,
            decision: None,
            retry_identity: None,
            business_identity: None,
            failure: None,
            machine: None,
            id: uuid::Uuid::new_v4().to_string(),
            label: label.into(),
            digest: None,
            status: status.into(),
            started_at: Utc::now(),
            ended_at: Some(Utc::now()),
        }
    }

    pub fn group_message(id: &str, group_id: &str, user_id: &str) -> GroupMessage {
        GroupMessage {
            owner_task_source: false,
            task_proposal: None,
            collaboration: None,
            recipient_agent_ids: Vec::new(),
            mentioned_participant_ids: vec![],
            activities: vec![],
            org_group: false,
            author_user_id: None,
            author_display_name: None,
            request_id: None,
            attachments: vec![],
            id: id.into(),
            group_id: group_id.into(),
            user_id: user_id.into(),
            seq: 1,
            role: "agent".into(),
            agent_id: Some("feedback-agent".into()),
            agent_name: None,
            text: "reply".into(),
            created_at: Utc::now(),
        }
    }

    pub fn group(id: &str, owner: &str) -> AssistantGroup {
        AssistantGroup {
            pending_eligibility_revisions: Default::default(),
            pending_org_use_revisions: Default::default(),
            collaboration: None,
            last_recipient_ids: Vec::new(),
            last_recipient_ids_by_actor: Default::default(),
            id: id.into(),
            user_id: owner.into(),
            participant_user_ids: vec![owner.into()],
            created_by_user_id: None,
            name: "Feedback".into(),
            member_agent_ids: vec!["feedback-agent".into()],
            lead_agent_id: "feedback-agent".into(),
            created_by: "user".into(),
            message_count: 1,
            pending_agent_ids: vec![],
            hops_remaining: 0,
            followers: vec![],
            pending_checked_at: None,
            last_message_at: Some(Utc::now()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }
}

#[tokio::test]
async fn feedback_concurrent_first_puts_share_one_row() {
    // The unique index and barrier make concurrent first writes deterministic; repeat attempts are covered by the shared fixture index.
    let f = fixture("feedback-r3", false).await;
    let conversation_id = "nyxa-00000000000000000000000000000001";
    let message_id = "reply-feedback-r3";
    insert_feedback_message(
        &f,
        AssistantMessage {
            supplemental_result_claims: Vec::new(),
            skill_actions: Vec::new(),
            automation_work: None,
            execution_task: None,
            media_event_ids: Vec::new(),
            media_queue_notice_id: None,
            media_pending: None,
            media_bound: None,
            platform_delivery_recovery_queued: false,
            continuation_of: None,
            retry_of: None,
            retry_claimed_by: None,
            activity_count: None,
            turn_id: "turn-r3".into(),
            ..fixtures::message(message_id.into(), conversation_id.into(), f.owner.clone())
        },
    )
    .await
    .unwrap();
    let path = format!(
        "/api/v1/assistant/nyxagent/conversations/{conversation_id}/messages/{message_id}/feedback"
    );
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(8));
    let make = |vote: &'static str| {
        let state = f.state.clone();
        let token = f.human_token.clone();
        let path = path.clone();
        let barrier = barrier.clone();
        async move {
            barrier.wait().await;
            request(&state, "PUT", &path, &token, Some(json!({"vote": vote}))).await
        }
    };
    let mut tasks = Vec::new();
    for _ in 0..8 {
        tasks.push(tokio::spawn(make("up")));
    }
    for task in tasks {
        assert!(task.await.unwrap().0.is_success());
    }
    let count = f
        .state
        .db
        .collection::<bson::Document>(crate::models::assistant_message_feedback::COLLECTION_NAME)
        .count_documents(doc! {"user_id": &f.owner, "message_id": message_id})
        .await
        .unwrap();
    assert_eq!(count, 1);
    // One atomic upsert per (person, reply): exactly one write saw no
    // previous row, so exactly one `submitted` event is audited.
    let audits = feedback_audits(&f, message_id, 1).await;
    assert_eq!(audits.len(), 1, "{audits:?}");
    assert_eq!(audits[0]["event_data"]["change"], "submitted");
    let direct_message = "reply-feedback-r3-direct";
    insert_feedback_message(
        &f,
        AssistantMessage {
            supplemental_result_claims: Vec::new(),
            skill_actions: Vec::new(),
            automation_work: None,
            execution_task: None,
            media_event_ids: Vec::new(),
            media_queue_notice_id: None,
            media_pending: None,
            media_bound: None,
            platform_delivery_recovery_queued: false,
            continuation_of: None,
            retry_of: None,
            retry_claimed_by: None,
            activity_count: None,
            seq: 2,
            turn_id: "turn-direct".into(),
            ..fixtures::message(
                direct_message.into(),
                conversation_id.into(),
                f.owner.clone(),
            )
        },
    )
    .await
    .unwrap();
    f.state.db.collection::<bson::Document>(crate::models::assistant_message_feedback::COLLECTION_NAME).insert_one(doc! {"_id":"existing-direct","user_id":&f.owner,"message_id":direct_message,"conversation_id":conversation_id,"vote":"up","created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}).await.unwrap();
    let direct_path = format!(
        "/api/v1/assistant/nyxagent/conversations/{conversation_id}/messages/{direct_message}/feedback"
    );
    assert!(
        request(
            &f.state,
            "PUT",
            &direct_path,
            &f.human_token,
            Some(json!({"vote":"down"}))
        )
        .await
        .0
        .is_success()
    );
}

#[tokio::test]
async fn feedback_admin_counts_group_exact_per_day_through_service_and_route() {
    let f = fixture("feedback-r2", false).await;
    let day_a = chrono::DateTime::parse_from_rfc3339("2026-01-10T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let day_b = chrono::DateTime::parse_from_rfc3339("2026-01-11T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let mut rows = Vec::new();
    for (i, (vote, created)) in [("up", day_a), ("up", day_a), ("down", day_a), ("up", day_b)]
        .into_iter()
        .enumerate()
    {
        rows.push(AssistantMessageFeedback {
            id: format!("r2-{i}"),
            user_id: f.owner.clone(),
            conversation_id: None,
            group_id: None,
            message_id: format!("r2-message-{i}"),
            turn_id: None,
            vote: vote.into(),
            comment: None,
            context: None,
            created_at: created,
            updated_at: created,
        });
    }
    for i in 0..120 {
        rows.push(AssistantMessageFeedback {
            id: format!("r2-fill-{i}"),
            user_id: f.owner.clone(),
            conversation_id: None,
            group_id: None,
            message_id: format!("r2-fill-message-{i}"),
            turn_id: None,
            vote: "up".into(),
            comment: None,
            context: None,
            created_at: day_b,
            updated_at: day_b,
        });
    }
    f.state
        .db
        .collection::<AssistantMessageFeedback>(FEEDBACK)
        .insert_many(rows)
        .await
        .unwrap();
    let counts = crate::services::assistant_feedback_service::admin_counts(&f.state.db, doc! {})
        .await
        .unwrap();
    let a = counts.iter().find(|v| v.day == "2026-01-10").unwrap();
    let b = counts.iter().find(|v| v.day == "2026-01-11").unwrap();
    assert_eq!((a.up, a.down), (2, 1));
    assert_eq!((b.up, b.down), (121, 0));
    let (status, body) = request(
        &f.state,
        "GET",
        "/api/v1/admin/assistant/feedback",
        &f.human_token,
        None,
    )
    .await;
    assert!(status.is_success(), "{status} {body}");
    let route_a = body["counts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["day"] == "2026-01-10")
        .unwrap();
    assert_eq!(
        (route_a["up"].as_i64(), route_a["down"].as_i64()),
        (Some(2), Some(1))
    );
}

#[tokio::test]
async fn feedback_admin_cursor_tie_break_and_invalid_cursor() {
    let f = fixture("feedback-b2-cursor", false).await;
    let created = Utc::now();
    let rows = (0..101)
        .map(|i| AssistantMessageFeedback {
            id: format!("b2-{i:03}"),
            user_id: f.owner.clone(),
            conversation_id: None,
            group_id: None,
            message_id: format!("b2-message-{i}"),
            turn_id: None,
            vote: "up".into(),
            comment: None,
            context: None,
            created_at: created,
            updated_at: created,
        })
        .collect::<Vec<_>>();
    f.state
        .db
        .collection::<AssistantMessageFeedback>(FEEDBACK)
        .insert_many(rows)
        .await
        .unwrap();
    let (status, body) = request(
        &f.state,
        "GET",
        "/api/v1/admin/assistant/feedback",
        &f.human_token,
        None,
    )
    .await;
    assert!(status.is_success(), "{status} {body}");
    assert_eq!(body["recent"].as_array().unwrap().len(), 100);
    let cursor = body["next_cursor"].as_str().unwrap();
    let (encoded_time, encoded_id) = cursor.split_once('|').unwrap();
    assert!(encoded_time.ends_with('Z'));
    assert!(!encoded_id.is_empty());
    let (status, next) = request(
        &f.state,
        "GET",
        &format!("/api/v1/admin/assistant/feedback?cursor={cursor}"),
        &f.human_token,
        None,
    )
    .await;
    assert!(status.is_success(), "{status} {next}");
    assert_eq!(next["recent"].as_array().unwrap().len(), 1);
    let (status, _) = request(
        &f.state,
        "GET",
        "/api/v1/admin/assistant/feedback?cursor=bad",
        &f.human_token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn feedback_put_change_withdraw_and_ineligible_reply() {
    let f = fixture("feedback-b5-behavior", false).await;
    let conversation_id = "nyxa-00000000000000000000000000000002";
    let message_id = "b5-reply";
    insert_feedback_message(
        &f,
        AssistantMessage {
            supplemental_result_claims: Vec::new(),
            skill_actions: Vec::new(),
            automation_work: None,
            execution_task: None,
            media_event_ids: Vec::new(),
            media_queue_notice_id: None,
            media_pending: None,
            media_bound: None,
            platform_delivery_recovery_queued: false,
            continuation_of: None,
            retry_of: None,
            retry_claimed_by: None,
            activity_count: None,
            turn_id: "b5-turn".into(),
            ..fixtures::message(message_id.into(), conversation_id.into(), f.owner.clone())
        },
    )
    .await
    .unwrap();
    let path = format!(
        "/api/v1/assistant/nyxagent/conversations/{conversation_id}/messages/{message_id}/feedback"
    );
    assert!(
        request(
            &f.state,
            "PUT",
            &path,
            &f.human_token,
            Some(json!({"vote":"up","comment":"kept"}))
        )
        .await
        .0
        .is_success()
    );
    assert!(
        request(
            &f.state,
            "PUT",
            &path,
            &f.human_token,
            Some(json!({"vote":"down"}))
        )
        .await
        .0
        .is_success()
    );
    let row = f
        .state
        .db
        .collection::<AssistantMessageFeedback>(FEEDBACK)
        .find_one(doc! {"message_id": message_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.vote, "down");
    assert_eq!(row.comment.as_deref(), Some("kept"));
    let (status, body) = request(&f.state, "DELETE", &path, &f.human_token, None).await;
    assert!(status.is_success(), "{status} {body}");
    assert_eq!(
        f.state
            .db
            .collection::<AssistantMessageFeedback>(FEEDBACK)
            .count_documents(doc! {"message_id": message_id})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn feedback_vote_change_preserves_comment_without_comment_field() {
    let f = fixture("feedback-s2-comment", false).await;
    let message_id = "s2-reply";
    insert_feedback_message(
        &f,
        AssistantMessage {
            supplemental_result_claims: Vec::new(),
            skill_actions: Vec::new(),
            automation_work: None,
            execution_task: None,
            media_event_ids: Vec::new(),
            media_queue_notice_id: None,
            media_pending: None,
            media_bound: None,
            platform_delivery_recovery_queued: false,
            continuation_of: None,
            retry_of: None,
            retry_claimed_by: None,
            activity_count: None,
            turn_id: "s2-turn".into(),
            ..fixtures::message(
                message_id.into(),
                "nyxa-00000000000000000000000000000003".into(),
                f.owner.clone(),
            )
        },
    )
    .await
    .unwrap();
    let path = format!(
        "/api/v1/assistant/nyxagent/conversations/nyxa-00000000000000000000000000000003/messages/{message_id}/feedback"
    );
    request(
        &f.state,
        "PUT",
        &path,
        &f.human_token,
        Some(json!({"vote":"up","comment":"keep"})),
    )
    .await;
    request(
        &f.state,
        "PUT",
        &path,
        &f.human_token,
        Some(json!({"vote":"down"})),
    )
    .await;
    let row = f
        .state
        .db
        .collection::<AssistantMessageFeedback>(FEEDBACK)
        .find_one(doc! {"message_id": message_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.comment.as_deref(), Some("keep"));
}

#[tokio::test]
async fn feedback_withdraw_is_idempotent_after_first_delete() {
    let f = fixture("feedback-s3-withdraw", false).await;
    let message_id = "s3-reply";
    insert_feedback_message(
        &f,
        AssistantMessage {
            supplemental_result_claims: Vec::new(),
            skill_actions: Vec::new(),
            automation_work: None,
            execution_task: None,
            media_event_ids: Vec::new(),
            media_queue_notice_id: None,
            media_pending: None,
            media_bound: None,
            platform_delivery_recovery_queued: false,
            continuation_of: None,
            retry_of: None,
            retry_claimed_by: None,
            activity_count: None,
            turn_id: "s3-turn".into(),
            ..fixtures::message(
                message_id.into(),
                "nyxa-00000000000000000000000000000004".into(),
                f.owner.clone(),
            )
        },
    )
    .await
    .unwrap();
    let path = format!(
        "/api/v1/assistant/nyxagent/conversations/nyxa-00000000000000000000000000000004/messages/{message_id}/feedback"
    );
    request(
        &f.state,
        "PUT",
        &path,
        &f.human_token,
        Some(json!({"vote":"up"})),
    )
    .await;
    let (status, body) = request(&f.state, "DELETE", &path, &f.human_token, None).await;
    assert!(status.is_success(), "{status} {body}");
    assert!(
        request(&f.state, "DELETE", &path, &f.human_token, None)
            .await
            .0
            .is_success()
    );
    let mut audits = 0;
    for _ in 0..20 {
        audits = f
            .state
            .db
            .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
            .count_documents(doc! {"event_type": "assistant_feedback_withdrawn"})
            .await
            .unwrap();
        if audits == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(audits, 1);
}

#[tokio::test]
async fn feedback_put_rejects_unknown_conversation_as_not_found() {
    let f = fixture("feedback-s1-acl", false).await;
    let (status, _) = request(
        &f.state,
        "PUT",
        "/api/v1/assistant/nyxagent/conversations/not-owned/messages/missing/feedback",
        &f.human_token,
        Some(json!({"vote":"up"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn feedback_route_limits_one_user_burst() {
    let f = fixture("feedback-s4-limit", false).await;
    use crate::models::coordination::{RATE_WINDOW_COLLECTION_NAME, RateWindowRecord};

    let path = "/api/v1/assistant/nyxagent/conversations/missing/messages/m/feedback";
    assert_eq!(
        request(
            &f.state,
            "PUT",
            path,
            &f.human_token,
            Some(json!({"vote":"up"}))
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let windows = f
        .state
        .db
        .collection::<RateWindowRecord>(RATE_WINDOW_COLLECTION_NAME);
    let window = windows
        .find_one(doc! {"namespace": "assistant_feedback"})
        .await
        .unwrap()
        .expect("the route must use the shared feedback limiter");

    // MongoDB aligns these windows to minute boundaries. Prepare the last
    // allowed request, then verify both sides of the exact 30-request limit.
    // Only a persisted window rollover permits restarting this assertion.
    for _ in 0..3 {
        let prepared = windows
            .find_one_and_update(doc! {"_id": &window.id}, doc! {"$set": {"count": 29_i64}})
            .return_document(mongodb::options::ReturnDocument::After)
            .await
            .unwrap()
            .unwrap();
        for (expected_status, expected_count) in [
            (StatusCode::NOT_FOUND, 30),
            (StatusCode::TOO_MANY_REQUESTS, 30),
        ] {
            let status = request(
                &f.state,
                "PUT",
                path,
                &f.human_token,
                Some(json!({"vote":"up"})),
            )
            .await
            .0;
            let observed = windows
                .find_one(doc! {"_id": &window.id})
                .await
                .unwrap()
                .unwrap();
            if observed.window_start != prepared.window_start {
                assert!(observed.window_start > prepared.window_start);
                assert_eq!(status, StatusCode::NOT_FOUND);
                assert_eq!(observed.count, 1);
                break;
            }
            assert_eq!(status, expected_status);
            assert_eq!(observed.count, expected_count);
            if status == StatusCode::TOO_MANY_REQUESTS {
                return;
            }
        }
    }
    panic!("feedback limit could not be checked within one persisted rate window");
}

#[tokio::test]
async fn feedback_routes_reject_when_engine_flag_is_disabled() {
    let f = fixture("feedback-s5-engine-off", false).await;
    let message_id = "engine-gated-reply";
    let conversation_id = "nyxa-00000000000000000000000000000005";
    insert_feedback_message(
        &f,
        AssistantMessage {
            supplemental_result_claims: Vec::new(),
            skill_actions: Vec::new(),
            automation_work: None,
            execution_task: None,
            media_event_ids: Vec::new(),
            media_queue_notice_id: None,
            media_pending: None,
            media_bound: None,
            platform_delivery_recovery_queued: false,
            continuation_of: None,
            retry_of: None,
            retry_claimed_by: None,
            activity_count: None,
            turn_id: "turn".into(),
            ..fixtures::message(message_id.into(), conversation_id.into(), f.owner.clone())
        },
    )
    .await
    .unwrap();
    let path = format!(
        "/api/v1/assistant/nyxagent/conversations/{conversation_id}/messages/{message_id}/feedback"
    );
    let override_doc = crate::models::feature_flag_override::FeatureFlagOverride {
        definition_id: None,
        id: "s5-off".into(),
        org_user_id: None,
        flag_key: crate::services::feature_flag_service::NYXAGENT_ENGINE_FLAG_KEY.into(),
        target_kind: crate::models::feature_flag_override::FlagTargetKind::User,
        target_key: Some(f.owner.clone()),
        enabled: false,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        updated_by: f.owner.clone(),
    };
    f.state
        .db
        .collection::<crate::models::feature_flag_override::FeatureFlagOverride>(
            crate::models::feature_flag_override::COLLECTION_NAME,
        )
        .insert_one(override_doc)
        .await
        .unwrap();
    let (status, body) = request(
        &f.state,
        "PUT",
        &path,
        &f.human_token,
        Some(json!({"vote":"up"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"].as_str(), Some("not_found"));
    assert_eq!(
        body["message"].as_str(),
        Some("Not found: Assistant route not found.")
    );
    f.state
        .db
        .collection::<crate::models::feature_flag_override::FeatureFlagOverride>(
            crate::models::feature_flag_override::COLLECTION_NAME,
        )
        .delete_many(doc! {"_id":"s5-off"})
        .await
        .unwrap();
    let (status, _) = request(
        &f.state,
        "PUT",
        &path,
        &f.human_token,
        Some(json!({"vote":"up"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn feedback_rejects_user_failed_and_stopped_replies() {
    let f = fixture("feedback-ineligible", false).await;
    for (id, role, status) in [
        ("user", "user", "completed"),
        ("failed", "assistant", "failed"),
        ("stopped", "assistant", "failed"),
    ] {
        insert_feedback_message(
            &f,
            AssistantMessage {
                supplemental_result_claims: Vec::new(),
                skill_actions: Vec::new(),
                automation_work: None,
                execution_task: None,
                media_event_ids: Vec::new(),
                media_queue_notice_id: None,
                media_pending: None,
                media_bound: None,
                platform_delivery_recovery_queued: false,
                continuation_of: None,
                retry_of: None,
                retry_claimed_by: None,
                activity_count: None,
                turn_id: id.into(),
                role: role.into(),
                status: status.into(),
                error_code: (status == "failed").then_some(if id == "stopped" {
                    "cancelled".into()
                } else {
                    "failed".into()
                }),
                ..fixtures::message(
                    id.into(),
                    format!(
                        "nyxa-{:032x}",
                        if id == "user" {
                            101
                        } else if id == "failed" {
                            102
                        } else {
                            103
                        }
                    ),
                    f.owner.clone(),
                )
            },
        )
        .await
        .unwrap();
        let path = format!(
            "/api/v1/assistant/nyxagent/conversations/nyxa-{:032x}/messages/{id}/feedback",
            if id == "user" {
                101
            } else if id == "failed" {
                102
            } else {
                103
            }
        );
        assert_eq!(
            request(
                &f.state,
                "PUT",
                &path,
                &f.human_token,
                Some(json!({"vote":"up"}))
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
}

#[tokio::test]
async fn feedback_group_acl_rejects_non_participant_as_not_found() {
    let f = fixture("feedback-group-acl", false).await;
    let group_id = "nyxg-11111111111111111111111111111111";
    let message_id = "feedback-group-reply";
    let now = Utc::now();
    f.state
        .db
        .collection::<AssistantGroup>(GROUPS)
        .insert_one(AssistantGroup {
            pending_eligibility_revisions: Default::default(),
            pending_org_use_revisions: Default::default(),
            collaboration: None,
            last_recipient_ids: Vec::new(),
            last_recipient_ids_by_actor: std::collections::HashMap::new(),
            id: group_id.into(),
            user_id: f.owner.clone(),
            participant_user_ids: vec![f.owner.clone()],
            created_by_user_id: None,
            name: "Feedback".into(),
            member_agent_ids: vec!["agent".into()],
            lead_agent_id: "agent".into(),
            created_by: "user".into(),
            message_count: 1,
            pending_agent_ids: vec![],
            hops_remaining: 0,
            followers: vec![],
            pending_checked_at: None,
            last_message_at: Some(now),
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    f.state
        .db
        .collection::<GroupMessage>(GROUP_MESSAGES)
        .insert_one(GroupMessage {
            owner_task_source: false,
            task_proposal: None,
            collaboration: None,
            recipient_agent_ids: Vec::new(),
            mentioned_participant_ids: vec![],
            activities: vec![],
            org_group: false,
            author_user_id: None,
            author_display_name: None,
            request_id: None,
            attachments: vec![],
            id: message_id.into(),
            group_id: group_id.into(),
            user_id: f.owner.clone(),
            seq: 1,
            role: "agent".into(),
            agent_id: Some("agent".into()),
            agent_name: None,
            text: "reply".into(),
            created_at: now,
        })
        .await
        .unwrap();
    let path =
        format!("/api/v1/assistant/nyxagent/groups/{group_id}/messages/{message_id}/feedback");
    let (status, _) = request(
        &f.state,
        "PUT",
        &path,
        &f.human_token,
        Some(json!({"vote":"up"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        request(&f.state, "DELETE", &path, &f.human_token, None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let other_id = Uuid::new_v4().to_string();
    f.state
        .db
        .collection::<User>(USERS)
        .insert_one(test_utils::test_user(&other_id, UserType::Person))
        .await
        .unwrap();
    let token = jwt::generate_access_token(
        &f.state.jwt_keys,
        &f.state.config,
        &Uuid::parse_str(&other_id).unwrap(),
        "openid profile",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let (status, body) = request(&f.state, "PUT", &path, &token, Some(json!({"vote":"up"}))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["message"].as_str(), Some("Not found: Group not found"));
    let (status, body) = request(&f.state, "DELETE", &path, &token, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["message"].as_str(), Some("Not found: Group not found"));
    let org_id = Uuid::new_v4().to_string();
    f.state
        .db
        .collection::<User>(USERS)
        .insert_one(test_utils::test_user(&org_id, UserType::Org))
        .await
        .unwrap();
    let org_group_id = "nyxg-22222222222222222222222222222222";
    let org_message_id = "feedback-org-reply";
    f.state
        .db
        .collection::<AssistantGroup>(GROUPS)
        .insert_one(AssistantGroup {
            pending_eligibility_revisions: Default::default(),
            pending_org_use_revisions: Default::default(),
            collaboration: None,
            last_recipient_ids: Vec::new(),
            last_recipient_ids_by_actor: std::collections::HashMap::new(),
            id: org_group_id.into(),
            user_id: org_id.clone(),
            participant_user_ids: vec![f.owner.clone()],
            created_by_user_id: Some(f.owner.clone()),
            name: "Org feedback".into(),
            member_agent_ids: vec!["agent".into()],
            lead_agent_id: "agent".into(),
            created_by: "user".into(),
            message_count: 1,
            pending_agent_ids: vec![],
            hops_remaining: 0,
            followers: vec![],
            pending_checked_at: None,
            last_message_at: Some(now),
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    f.state
        .db
        .collection::<GroupMessage>(GROUP_MESSAGES)
        .insert_one(GroupMessage {
            owner_task_source: false,
            task_proposal: None,
            collaboration: None,
            recipient_agent_ids: Vec::new(),
            mentioned_participant_ids: vec![],
            activities: vec![],
            org_group: true,
            author_user_id: None,
            author_display_name: None,
            request_id: None,
            attachments: vec![],
            id: org_message_id.into(),
            group_id: org_group_id.into(),
            user_id: org_id,
            seq: 1,
            role: "agent".into(),
            agent_id: Some("agent".into()),
            agent_name: None,
            text: "org reply".into(),
            created_at: now,
        })
        .await
        .unwrap();
    let org_path = format!(
        "/api/v1/assistant/nyxagent/groups/{org_group_id}/messages/{org_message_id}/feedback"
    );
    let (status, body) = request(
        &f.state,
        "PUT",
        &org_path,
        &token,
        Some(json!({"vote":"up"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["message"].as_str(), Some("Not found: Group not found"));
    let (status, body) = request(&f.state, "DELETE", &org_path, &token, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["message"].as_str(), Some("Not found: Group not found"));
}

#[tokio::test]
async fn feedback_admin_route_rejects_non_admin() {
    let f = fixture("feedback-admin-acl", false).await;
    f.state
        .db
        .collection::<User>(USERS)
        .update_one(
            doc! {"_id": &f.owner},
            doc! {"$set": {"is_admin": false, "role_ids": bson::Bson::Array(vec![])}},
        )
        .await
        .unwrap();
    assert_eq!(
        request(
            &f.state,
            "GET",
            "/api/v1/admin/assistant/feedback",
            &f.human_token,
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn feedback_existing_conversation_rejects_other_user_put_and_delete() {
    let f = fixture("feedback-other-user", false).await;
    let conversation_id = "nyxa-00000000000000000000000000000006";
    let message_id = "owned-reply";
    insert_feedback_message(
        &f,
        AssistantMessage {
            supplemental_result_claims: Vec::new(),
            skill_actions: Vec::new(),
            automation_work: None,
            execution_task: None,
            media_event_ids: Vec::new(),
            media_queue_notice_id: None,
            media_pending: None,
            media_bound: None,
            platform_delivery_recovery_queued: false,
            continuation_of: None,
            retry_of: None,
            retry_claimed_by: None,
            activity_count: None,
            turn_id: "turn".into(),
            ..fixtures::message(message_id.into(), conversation_id.into(), f.owner.clone())
        },
    )
    .await
    .unwrap();
    let other_id = Uuid::new_v4().to_string();
    let other = test_utils::test_user(&other_id, UserType::Person);
    f.state
        .db
        .collection::<User>(USERS)
        .insert_one(other)
        .await
        .unwrap();
    let token = jwt::generate_access_token(
        &f.state.jwt_keys,
        &f.state.config,
        &Uuid::parse_str(&other_id).unwrap(),
        "openid profile",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let path = format!(
        "/api/v1/assistant/nyxagent/conversations/{conversation_id}/messages/{message_id}/feedback"
    );
    assert_eq!(
        request(&f.state, "PUT", &path, &token, Some(json!({"vote":"up"})))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&f.state, "DELETE", &path, &token, None).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn feedback_conversation_delete_purges_existing_rows() {
    let f = fixture("feedback-conversation-purge", false).await;
    let id = "nyxa-00000000000000000000000000000007";
    f.state
        .db
        .collection::<Document>("assistant_conversations")
        .insert_one(doc! {
            "_id": id, "user_id": &f.owner, "title":"Purge", "model":"test",
            "credential_api_key_id":"unused", "message_count":0,
            "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now()
        })
        .await
        .unwrap();
    f.state.db.collection::<Document>(FEEDBACK).insert_one(doc! {
        "_id":"conversation-feedback", "user_id": &f.owner, "conversation_id":id,
        "message_id":"reply", "vote":"up", "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now()
    }).await.unwrap();
    assert_eq!(
        f.state
            .db
            .collection::<Document>(FEEDBACK)
            .count_documents(doc! {"conversation_id":id})
            .await
            .unwrap(),
        1
    );
    crate::services::assistant_nyxagent::delete(&f.state.db, &f.owner, id)
        .await
        .unwrap();
    assert_eq!(
        f.state
            .db
            .collection::<Document>(FEEDBACK)
            .count_documents(doc! {"conversation_id":id})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn feedback_rejects_message_from_another_owned_conversation() {
    let f = fixture("feedback-cross-conversation", false).await;
    insert_feedback_message(
        &f,
        AssistantMessage {
            supplemental_result_claims: Vec::new(),
            skill_actions: Vec::new(),
            automation_work: None,
            execution_task: None,
            media_event_ids: Vec::new(),
            media_queue_notice_id: None,
            media_pending: None,
            media_bound: None,
            platform_delivery_recovery_queued: false,
            continuation_of: None,
            retry_of: None,
            retry_claimed_by: None,
            activity_count: None,
            turn_id: "turn".into(),
            ..fixtures::message(
                "scoped-reply".into(),
                "nyxa-00000000000000000000000000000008".into(),
                f.owner.clone(),
            )
        },
    )
    .await
    .unwrap();
    let actual = "/api/v1/assistant/nyxagent/conversations/nyxa-00000000000000000000000000000008/messages/scoped-reply/feedback";
    assert_eq!(
        request(
            &f.state,
            "PUT",
            actual,
            &f.human_token,
            Some(json!({"vote":"up"}))
        )
        .await
        .0,
        StatusCode::OK
    );
    // A second conversation the same owner owns: the message id is valid,
    // but it belongs to the first conversation, so it is not found here.
    let other = "nyxa-00000000000000000000000000000006";
    insert_feedback_message(
        &f,
        fixtures::message("other-reply".into(), other.into(), f.owner.clone()),
    )
    .await
    .unwrap();
    // Positive control: the second conversation is owned and votable.
    assert_eq!(
        request(
            &f.state,
            "PUT",
            &format!(
                "/api/v1/assistant/nyxagent/conversations/{other}/messages/other-reply/feedback"
            ),
            &f.human_token,
            Some(json!({"vote":"down"}))
        )
        .await
        .0,
        StatusCode::OK,
    );
    let wrong =
        format!("/api/v1/assistant/nyxagent/conversations/{other}/messages/scoped-reply/feedback");
    for method in ["PUT", "DELETE"] {
        let input = (method == "PUT").then(|| json!({"vote":"up"}));
        let (status, body) = request(&f.state, method, &wrong, &f.human_token, input).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {body}");
        assert_eq!(body["error"].as_str(), Some("not_found"));
        assert_eq!(
            body["message"].as_str(),
            Some("Not found: message not found")
        );
    }
    let stored = f
        .state
        .db
        .collection::<AssistantMessageFeedback>(FEEDBACK)
        .find_one(doc! {"message_id": "scoped-reply"})
        .await
        .unwrap()
        .expect("the vote made through the owning conversation survives");
    assert_eq!(
        stored.conversation_id.as_deref(),
        Some("nyxa-00000000000000000000000000000008")
    );
    assert_eq!(
        request(&f.state, "DELETE", actual, &f.human_token, None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn feedback_revoked_org_member_cannot_vote_on_org_agent_thread() {
    let f = fixture("feedback-r4-org-revoke", false).await;
    let org = Uuid::new_v4().to_string();
    let member = Uuid::new_v4().to_string();
    f.state
        .db
        .collection::<User>(USERS)
        .insert_one(test_utils::test_user(&org, UserType::Org))
        .await
        .unwrap();
    f.state
        .db
        .collection::<User>(USERS)
        .insert_one(test_utils::test_user(&member, UserType::Person))
        .await
        .unwrap();
    f.state
        .db
        .collection::<Document>(crate::models::org_membership::COLLECTION_NAME)
        .insert_one(
            bson::to_document(&test_utils::test_membership(
                &org,
                &member,
                crate::models::org_membership::OrgRole::Member,
                None,
            ))
            .unwrap(),
        )
        .await
        .unwrap();
    let now = bson::DateTime::now();
    f.state.db.collection::<Document>("assistant_conversations").insert_one(doc! {"_id":"nyxa-0000000000000000000000000000000a","user_id":&member,"title":"Org","model":"test","credential_api_key_id":"unused","message_count":1,"agent_owner_id":&org,"created_at":now,"updated_at":now}).await.unwrap();
    insert_feedback_message(
        &f,
        AssistantMessage {
            supplemental_result_claims: Vec::new(),
            skill_actions: Vec::new(),
            automation_work: None,
            execution_task: None,
            media_event_ids: Vec::new(),
            media_queue_notice_id: None,
            media_pending: None,
            media_bound: None,
            platform_delivery_recovery_queued: false,
            continuation_of: None,
            retry_of: None,
            retry_claimed_by: None,
            activity_count: None,
            turn_id: "t".into(),
            ..fixtures::message(
                "org-reply".into(),
                "nyxa-0000000000000000000000000000000a".into(),
                member.clone(),
            )
        },
    )
    .await
    .unwrap();
    let token = jwt::generate_access_token(
        &f.state.jwt_keys,
        &f.state.config,
        &Uuid::parse_str(&member).unwrap(),
        "openid profile",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let path = "/api/v1/assistant/nyxagent/conversations/nyxa-0000000000000000000000000000000a/messages/org-reply/feedback";
    assert_eq!(
        request(&f.state, "PUT", path, &token, Some(json!({"vote":"up"})))
            .await
            .0,
        StatusCode::OK
    );
    f.state
        .db
        .collection::<Document>(crate::models::org_membership::COLLECTION_NAME)
        .delete_many(doc! {"org_user_id":&org,"member_user_id":&member})
        .await
        .unwrap();
    let (status, body) = request(&f.state, "PUT", path, &token, Some(json!({"vote":"down"}))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body["message"].as_str(),
        Some("Forbidden: Organization agent access was revoked or is no longer permitted")
    );
    let (status, body) = request(&f.state, "DELETE", path, &token, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body["message"].as_str(),
        Some("Forbidden: Organization agent access was revoked or is no longer permitted")
    );
}

async fn insert_feedback_message(
    f: &Fixture,
    message: AssistantMessage,
) -> mongodb::error::Result<mongodb::results::InsertOneResult> {
    f.state.db.collection::<Document>("assistant_conversations").update_one(
        doc! {"_id": &message.conversation_id},
        doc! {"$setOnInsert": {"user_id": &message.user_id, "title":"Feedback fixture", "model":"test", "credential_api_key_id":"unused", "message_count":1, "created_at":bson::DateTime::now(), "updated_at":bson::DateTime::now()}}
    ).upsert(true).await?;
    f.state
        .db
        .collection::<AssistantMessage>(ASSISTANT_MESSAGES)
        .insert_one(message)
        .await
}

#[cfg(test)]
mod a1_tests {
    use crate::models::assistant_message_feedback::AssistantMessageFeedback;
    #[test]
    fn legacy_feedback_row_without_context_deserializes() {
        let row: AssistantMessageFeedback = bson::from_document(bson::doc! {
            "_id":"legacy", "user_id":"u", "message_id":"m", "vote":"up",
            "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now()
        })
        .unwrap();
        assert!(row.context.is_none());
    }

    #[test]
    fn partial_context_deserializes_with_defaults_and_bson_dates() {
        let at = chrono::Utc::now();
        let row: AssistantMessageFeedback = bson::from_document(bson::doc! {
            "_id":"partial", "user_id":"u", "message_id":"m", "vote":"down",
            "context": {"model":"m", "reply_created_at": bson::DateTime::from_chrono(at)},
            "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now()
        })
        .unwrap();
        let context = row.context.unwrap();
        assert_eq!(context.model.as_deref(), Some("m"));
        assert_eq!(context.tool_calls, 0);
        assert!(context.tool_labels.is_empty());
        assert_eq!(
            context.reply_created_at.unwrap().timestamp_millis(),
            at.timestamp_millis()
        );
        // Stored as a BSON date, not a string.
        let encoded = bson::to_document(&context).unwrap();
        assert!(matches!(
            encoded.get("reply_created_at"),
            Some(bson::Bson::DateTime(_))
        ));
    }
}

/// Captures `nyxid::assistant_feedback` lines written on this test's thread.
#[derive(Clone, Default)]
struct LogCapture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for LogCapture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl LogCapture {
    fn install(&self) -> tracing::subscriber::DefaultGuard {
        let writer = self.clone();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::set_default(subscriber)
    }
    /// Feedback lines written since the last call.
    fn take(&self) -> Vec<String> {
        let bytes = std::mem::take(&mut *self.0.lock().unwrap());
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .filter(|line| line.contains(crate::services::assistant_feedback_service::LOG_TARGET))
            .map(str::to_owned)
            .collect()
    }
}

/// Waits for the fire-and-forget audit writes, then returns the rows for one
/// message in insertion order.
async fn feedback_audits(f: &Fixture, message_id: &str, expected: usize) -> Vec<Value> {
    let mut rows = Vec::new();
    for _ in 0..40 {
        let docs: Vec<Document> = futures::TryStreamExt::try_collect(
            f.state
                .db
                .collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
                .find(doc! {
                    "event_type": {"$in": ["assistant_feedback_submitted", "assistant_feedback_withdrawn"]},
                    "event_data.message_id": message_id,
                })
                .sort(doc! {"created_at": 1, "_id": 1})
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        rows = docs
            .into_iter()
            .map(|row| serde_json::to_value(row).unwrap())
            .collect();
        if rows.len() >= expected {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    // Give a stray extra write a chance to land before callers assert counts.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    rows
}

async fn insert_thread(f: &Fixture, conversation_id: &str, agent_id: &str, model: &str) {
    let now = bson::DateTime::now();
    f.state
        .db
        .collection::<Document>("assistant_conversations")
        .insert_one(doc! {
            "_id": conversation_id, "user_id": &f.owner, "title": "Context",
            "model": model, "credential_api_key_id": "unused", "message_count": 2,
            "agent_id": agent_id, "role": "orchestrator",
            "created_at": now, "updated_at": now,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn feedback_vote_persists_reply_context_and_logs_metadata_only() {
    let f = fixture("feedback-a1-context", false).await;
    let conversation_id = "nyxa-000000000000000000000000000000c1";
    // A NyxBot thread carries its NyxBot agent id: kind comes from the
    // agent, and an owner's per-agent override is the effective mode.
    let nyxbot = crate::services::assistant_team_service::ensure_nyxbot(&f.state.db, &f.owner)
        .await
        .unwrap();
    f.state
        .db
        .collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &nyxbot.id},
            doc! {"$set": {"access_mode_override": "autopilot"}},
        )
        .await
        .unwrap();
    insert_thread(&f, conversation_id, &nyxbot.id, "model-ctx").await;
    let asked = Utc::now() - Duration::seconds(10);
    let answered = asked + Duration::milliseconds(1500);
    for message in [
        AssistantMessage {
            supplemental_result_claims: Vec::new(),
            skill_actions: Vec::new(),
            automation_work: None,
            execution_task: None,
            media_event_ids: Vec::new(),
            media_queue_notice_id: None,
            media_pending: None,
            media_bound: None,
            platform_delivery_recovery_queued: false,
            continuation_of: None,
            retry_of: None,
            retry_claimed_by: None,
            activity_count: None,
            role: "user".into(),
            turn_id: "turn-ctx".into(),
            text: "PROMPT-SENTINEL".into(),
            created_at: asked,
            ..fixtures::message("ctx-user".into(), conversation_id.into(), f.owner.clone())
        },
        AssistantMessage {
            supplemental_result_claims: Vec::new(),
            skill_actions: Vec::new(),
            automation_work: None,
            execution_task: None,
            media_event_ids: Vec::new(),
            media_queue_notice_id: None,
            media_pending: None,
            media_bound: None,
            platform_delivery_recovery_queued: false,
            continuation_of: None,
            retry_of: None,
            retry_claimed_by: None,
            activity_count: None,
            seq: 2,
            turn_id: "turn-ctx".into(),
            text: "REPLY-SENTINEL".into(),
            created_at: answered,
            activities: vec![
                fixtures::activity("github__list_issues", "completed"),
                fixtures::activity("github__list_issues", "completed"),
                fixtures::activity("mail__send", "error"),
            ],
            ..fixtures::message("ctx-reply".into(), conversation_id.into(), f.owner.clone())
        },
    ] {
        f.state
            .db
            .collection::<AssistantMessage>(ASSISTANT_MESSAGES)
            .insert_one(message)
            .await
            .unwrap();
    }
    let logs = LogCapture::default();
    let _guard = logs.install();
    let path = format!(
        "/api/v1/assistant/nyxagent/conversations/{conversation_id}/messages/ctx-reply/feedback"
    );
    let (status, body) = request(
        &f.state,
        "PUT",
        &path,
        &f.human_token,
        Some(json!({"vote": "down", "comment": "COMMENT-SENTINEL"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let row = f
        .state
        .db
        .collection::<AssistantMessageFeedback>(FEEDBACK)
        .find_one(doc! {"message_id": "ctx-reply"})
        .await
        .unwrap()
        .unwrap();
    let context = row.context.expect("reply context is persisted");
    assert_eq!(context.surface.as_deref(), Some("conversation"));
    assert_eq!(context.agent_id.as_deref(), Some(nyxbot.id.as_str()));
    assert_eq!(context.agent_kind.as_deref(), Some("nyxbot"));
    assert_eq!(context.model.as_deref(), Some("model-ctx"));
    assert_eq!(context.access_mode.as_deref(), Some("autopilot"));
    assert_eq!(context.reply_status.as_deref(), Some("completed"));
    assert_eq!(context.turn_id.as_deref(), Some("turn-ctx"));
    assert_eq!(context.latency_ms, Some(1500));
    assert_eq!(context.tool_calls, 3);
    assert_eq!(context.tool_errors, 1);
    assert_eq!(context.tool_labels, ["github__list_issues", "mail__send"]);
    assert_eq!(context.reply_chars, "REPLY-SENTINEL".len() as u32);
    assert_eq!(
        context.reply_created_at.map(|at| at.timestamp_millis()),
        Some(answered.timestamp_millis())
    );
    let lines = logs.take();
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = &lines[0];
    for expected in [
        "event=\"submitted\"",
        "ctx-reply",
        &row.id,
        conversation_id,
        "vote=down",
        "model=\"model-ctx\"",
        "agent_kind=\"nyxbot\"",
        "latency_ms=1500",
        "tool_errors=1",
        "tool_labels=github__list_issues,mail__send",
        "has_comment=true",
        "comment_chars=16",
    ] {
        assert!(
            line.contains(expected),
            "feedback log line is missing {expected}"
        );
    }
    for sentinel in ["COMMENT-SENTINEL", "REPLY-SENTINEL", "PROMPT-SENTINEL"] {
        assert!(
            !line.contains(sentinel),
            "{sentinel} leaked into the feedback log line"
        );
    }
    let audits = feedback_audits(&f, "ctx-reply", 1).await;
    assert_eq!(audits.len(), 1);
    let details = &audits[0]["event_data"];
    assert_eq!(details["change"], "submitted");
    assert_eq!(details["previous_vote"], Value::Null);
    assert_eq!(details["agent_kind"], "nyxbot");
    assert_eq!(details["agent_id"], nyxbot.id.as_str());
    assert_eq!(details["model"], "model-ctx");
    assert_eq!(details["tool_errors"], 1);
    assert_eq!(details["has_comment"], true);
    assert!(!audits[0].to_string().contains("COMMENT-SENTINEL"));
}

#[tokio::test]
async fn feedback_changes_are_classified_and_idempotent_repeats_are_silent() {
    let f = fixture("feedback-a1-classify", false).await;
    let conversation_id = "nyxa-000000000000000000000000000000c2";
    insert_feedback_message(
        &f,
        fixtures::message("cls-reply".into(), conversation_id.into(), f.owner.clone()),
    )
    .await
    .unwrap();
    let logs = LogCapture::default();
    let _guard = logs.install();
    let path = format!(
        "/api/v1/assistant/nyxagent/conversations/{conversation_id}/messages/cls-reply/feedback"
    );
    let put = |body: Value| {
        let state = f.state.clone();
        let token = f.human_token.clone();
        let path = path.clone();
        async move {
            let (status, body) = request(&state, "PUT", &path, &token, Some(body)).await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
    };
    put(json!({"vote": "up"})).await;
    let first = logs.take();
    assert_eq!(first.len(), 1);
    assert!(first[0].contains("event=\"submitted\""), "{first:?}");
    put(json!({"vote": "down"})).await;
    let changed = logs.take();
    assert_eq!(changed.len(), 1);
    assert!(changed[0].contains("event=\"changed\""), "{changed:?}");
    assert!(changed[0].contains("previous_vote=\"up\""), "{changed:?}");
    put(json!({"vote": "down", "comment": "too slow"})).await;
    let commented = logs.take();
    assert_eq!(commented.len(), 1);
    assert!(commented[0].contains("event=\"comment_updated\""));
    // Same vote, no comment field: idempotent, so no log line and no audit.
    put(json!({"vote": "down"})).await;
    // Same vote, same comment: also idempotent.
    put(json!({"vote": "down", "comment": "  too slow "})).await;
    assert!(logs.take().is_empty(), "idempotent repeats log nothing");
    let audits = feedback_audits(&f, "cls-reply", 3).await;
    let mut changes: Vec<_> = audits
        .iter()
        .map(|a| {
            (
                a["event_data"]["change"].as_str().unwrap().to_owned(),
                a["event_data"]["previous_vote"].clone(),
            )
        })
        .collect();
    // Audit writes are fire-and-forget; compare without relying on order.
    changes.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        changes,
        [
            ("changed".to_owned(), json!("up")),
            ("comment_updated".to_owned(), json!("down")),
            ("submitted".to_owned(), Value::Null),
        ]
    );
    // An explicit empty comment clears the stored one; whitespace counts as empty.
    put(json!({"vote": "down", "comment": "   "})).await;
    let cleared = logs.take();
    assert_eq!(cleared.len(), 1);
    assert!(cleared[0].contains("has_comment=false"), "{cleared:?}");
    // Withdraw logs the stored context and audits the previous vote.
    let (status, _) = request(&f.state, "DELETE", &path, &f.human_token, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let withdrawn = logs.take();
    assert_eq!(withdrawn.len(), 1);
    for expected in [
        "event=\"withdrawn\"",
        "vote=down",
        "previous_vote=\"down\"",
        "has_comment=false",
        "has_context=true",
        "surface=\"conversation\"",
        "model=\"test\"",
        conversation_id,
    ] {
        assert!(
            withdrawn[0].contains(expected),
            "missing {expected}: {withdrawn:?}"
        );
    }
    let audits = feedback_audits(&f, "cls-reply", 5).await;
    assert_eq!(
        audits.len(),
        5,
        "the cleared comment and the withdrawal add one row each"
    );
    let last = audits
        .iter()
        .find(|a| a["event_type"] == "assistant_feedback_withdrawn")
        .expect("withdrawal audit");
    assert_eq!(last["event_data"]["previous_vote"], "down");
    assert_eq!(last["event_data"]["change"], "withdrawn");
    assert_eq!(last["event_data"]["model"], "test");
}

#[tokio::test]
async fn feedback_group_vote_persists_group_context() {
    let f = fixture("feedback-a1-group", false).await;
    let group_id = "nyxg-000000000000000000000000000000c3";
    f.state
        .db
        .collection::<AssistantGroup>(GROUPS)
        .insert_one(fixtures::group(group_id, &f.owner))
        .await
        .unwrap();
    f.state
        .db
        .collection::<GroupMessage>(GROUP_MESSAGES)
        .insert_one(GroupMessage {
            owner_task_source: false,
            task_proposal: None,
            collaboration: None,
            seq: 4,
            text: "group reply".into(),
            activities: vec![
                fixtures::activity("calendar__list", "completed"),
                fixtures::activity("calendar__list", "error"),
            ],
            ..fixtures::group_message("group-reply", group_id, &f.owner)
        })
        .await
        .unwrap();
    let path =
        format!("/api/v1/assistant/nyxagent/groups/{group_id}/messages/group-reply/feedback");
    let (status, body) = request(
        &f.state,
        "PUT",
        &path,
        &f.human_token,
        Some(json!({"vote": "down", "comment": "wrong calendar"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let row = f
        .state
        .db
        .collection::<AssistantMessageFeedback>(FEEDBACK)
        .find_one(doc! {"message_id": "group-reply"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.group_id.as_deref(), Some(group_id));
    assert_eq!(row.comment.as_deref(), Some("wrong calendar"));
    let context = row.context.expect("group context is persisted");
    assert_eq!(context.surface.as_deref(), Some("group"));
    assert_eq!(context.agent_id.as_deref(), Some("feedback-agent"));
    assert_eq!(context.reply_seq, Some(4));
    assert_eq!(context.tool_calls, 2);
    assert_eq!(context.tool_errors, 1);
    assert_eq!(context.tool_labels, ["calendar__list"]);
    assert_eq!(context.reply_chars, "group reply".len() as u32);
    assert!(!context.org_group);
    // Conversation-only fields stay absent.
    assert!(context.model.is_none() && context.agent_kind.is_none());
    assert!(context.latency_ms.is_none() && context.turn_id.is_none());
}

#[tokio::test]
async fn feedback_admin_lists_legacy_rows_and_filters_context_metadata() {
    let f = fixture("feedback-a1-admin-filter", false).await;
    let now = Utc::now();
    let rows = [
        (
            "a1-match",
            doc! {"model":"model-a","agent_kind":"specialist","error_code":"failed","tool_labels":["x__y"],"latency_ms": 42_i64},
        ),
        (
            "a1-other-model",
            doc! {"model":"model-b","agent_kind":"specialist","error_code":"failed"},
        ),
        (
            "a1-no-error",
            doc! {"model":"model-a","agent_kind":"specialist"},
        ),
        (
            "a1-nyxbot",
            doc! {"model":"model-a","agent_kind":"nyxbot","error_code":"failed"},
        ),
    ];
    for (offset, (id, context)) in rows.into_iter().enumerate() {
        let at = bson::DateTime::from_chrono(now - Duration::seconds(offset as i64));
        f.state
            .db
            .collection::<Document>(FEEDBACK)
            .insert_one(doc! {
                "_id": id, "user_id": &f.owner, "message_id": id, "vote": "down",
                "context": context, "created_at": at, "updated_at": at,
            })
            .await
            .unwrap();
    }
    let legacy_at = bson::DateTime::from_chrono(now - Duration::seconds(10));
    f.state
        .db
        .collection::<Document>(FEEDBACK)
        .insert_one(doc! {
            "_id": "a1-legacy", "user_id": &f.owner, "message_id": "a1-legacy", "vote": "up",
            "comment": "old", "created_at": legacy_at, "updated_at": legacy_at,
        })
        .await
        .unwrap();
    let ids = |body: &Value| -> Vec<String> {
        body["recent"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["message_id"].as_str().unwrap().to_owned())
            .collect()
    };
    let (status, all) = request(
        &f.state,
        "GET",
        "/api/v1/admin/assistant/feedback",
        &f.human_token,
        None,
    )
    .await;
    assert!(status.is_success(), "{status} {all}");
    assert_eq!(
        ids(&all),
        [
            "a1-match",
            "a1-other-model",
            "a1-no-error",
            "a1-nyxbot",
            "a1-legacy"
        ]
    );
    let legacy = &all["recent"][4];
    assert_eq!(legacy["context"], Value::Null);
    assert_eq!(legacy["comment"], "old");
    let matched = &all["recent"][0]["context"];
    assert_eq!(matched["model"], "model-a");
    assert_eq!(matched["tool_labels"], json!(["x__y"]));
    assert_eq!(matched["latency_ms"], 42);
    assert_eq!(matched["tool_calls"], 0, "absent counters default");
    for (query, expected) in [
        (
            "model=model-a",
            vec!["a1-match", "a1-no-error", "a1-nyxbot"],
        ),
        ("agent_kind=nyxbot", vec!["a1-nyxbot"]),
        (
            "has_error=true",
            vec!["a1-match", "a1-other-model", "a1-nyxbot"],
        ),
        (
            "model=model-a&agent_kind=specialist&has_error=true",
            vec!["a1-match"],
        ),
    ] {
        let (status, body) = request(
            &f.state,
            "GET",
            &format!("/api/v1/admin/assistant/feedback?{query}"),
            &f.human_token,
            None,
        )
        .await;
        assert!(status.is_success(), "{query}: {status} {body}");
        assert_eq!(ids(&body), expected, "{query}");
    }
}

#[tokio::test]
async fn history_hydration_survives_a_malformed_context() {
    let f = fixture("feedback-a1-history", false).await;
    let ids = ["hydrate-a".to_owned(), "hydrate-b".to_owned()];
    let now = bson::DateTime::now();
    f.state
        .db
        .collection::<Document>(FEEDBACK)
        .insert_one(doc! {
            "_id": "malformed", "user_id": &f.owner, "message_id": "hydrate-a", "vote": "up",
            "context": {"tool_calls": "not-a-number"}, "created_at": now, "updated_at": now,
        })
        .await
        .unwrap();
    let states = crate::services::assistant_feedback_service::states_for_messages(
        &f.state.db,
        &f.owner,
        &ids,
    )
    .await
    .unwrap();
    assert_eq!(states.len(), 1);
    assert_eq!(states[0].message_id, "hydrate-a");
    assert_eq!(states[0].vote, "up");
    // The full model would refuse this row; hydration must not.
    assert!(
        f.state
            .db
            .collection::<AssistantMessageFeedback>(FEEDBACK)
            .find_one(doc! {"_id": "malformed"})
            .await
            .is_err()
    );
}

#[tokio::test]
async fn assistant_analytics_counts_real_activity_deduplicates_voice_and_separates_stops() {
    let f = fixture("assistant-analytics", false).await;
    let now = Utc::now();
    let from = now - Duration::days(1);
    let at = bson::DateTime::from_chrono(now - Duration::minutes(1));
    let messages = f.state.db.collection::<Document>(ASSISTANT_MESSAGES);
    for (index, (id, conv, role, turn, status, error, time)) in [
        (
            "input",
            "conversation-a",
            "user",
            "turn-a",
            "completed",
            None,
            at,
        ),
        (
            "steering",
            "conversation-a",
            "user",
            "turn-a",
            "completed",
            None,
            at,
        ),
        (
            "second-input",
            "conversation-b",
            "user",
            "turn-b",
            "completed",
            None,
            at,
        ),
        (
            "reply",
            "conversation-a",
            "assistant",
            "turn-a",
            "completed",
            None,
            at,
        ),
        (
            "voice-copy",
            "conversation-b",
            "assistant",
            "turn-a",
            "completed",
            None,
            at,
        ),
        (
            "failure",
            "conversation-b",
            "assistant",
            "turn-b",
            "failed",
            Some("idle_timeout"),
            at,
        ),
        (
            "stopped",
            "automated",
            "assistant",
            "turn-c",
            "failed",
            Some("cancelled"),
            at,
        ),
        // A successful async voice submission can later publish a cancelled result.
        // The hidden acknowledgement must not turn a stopped task into a completion.
        (
            "stopped-voice-ack",
            "hidden-voice-task",
            "assistant",
            "turn-c",
            "completed",
            None,
            at,
        ),
        (
            "old",
            "old-conversation",
            "user",
            "old-turn",
            "completed",
            None,
            bson::DateTime::from_chrono(from - Duration::milliseconds(1)),
        ),
        (
            "upper-bound",
            "future-conversation",
            "user",
            "future-turn",
            "completed",
            None,
            bson::DateTime::from_chrono(now),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        messages.insert_one(doc! {
            "_id": id, "conversation_id": conv, "user_id": &f.owner, "seq": index as i64,
            "turn_id": turn, "role": role, "status": status, "error_code": error,
            "created_at": time, "text": "private transcript must never be returned",
            "activities": if id == "reply" || id == "voice-copy" { vec![doc! {"status": "error"}] } else { vec![] },
        }).await.unwrap();
    }
    let conversations = f
        .state
        .db
        .collection::<Document>(crate::models::assistant_conversation::COLLECTION_NAME);
    for (id, heartbeat_age, lease_offset, stop) in [
        ("fresh", 1, 60, false),
        ("stale", 76, 60, false),
        ("expired", 1, -1, false),
        ("stopping", 1, 60, true),
        ("heartbeat-boundary", 75, 60, false),
        ("future-heartbeat", -10, 60, false),
    ] {
        conversations.insert_one(doc! {"_id": id, "user_id": &f.owner, "active_turn": {
            "started_at": bson::DateTime::from_chrono(now - Duration::seconds(30)),
            "heartbeat_at": bson::DateTime::from_chrono(now - Duration::seconds(heartbeat_age)),
            "lease_expires_at": bson::DateTime::from_chrono(now + Duration::seconds(lease_offset)),
            "stop_requested": stop,
        }}).await.unwrap();
    }
    conversations.insert_one(doc! {"_id": "implicit-lease", "user_id": &f.owner, "active_turn": {"started_at": at, "heartbeat_at": bson::DateTime::from_chrono(now)}}).await.unwrap();
    conversations.insert_one(doc! {"_id": "expired-implicit-lease", "user_id": &f.owner, "active_turn": {"started_at": bson::DateTime::from_chrono(now - Duration::hours(1)), "heartbeat_at": bson::DateTime::from_chrono(now)}}).await.unwrap();
    conversations.insert_one(doc! {"_id": "legacy-no-heartbeat", "user_id": &f.owner, "active_turn": {"started_at": at}}).await.unwrap();
    let summary = crate::services::admin_assistant_analytics::summary(&f.state.db, from, now, now)
        .await
        .unwrap();
    assert_eq!(
        (summary.sessions, summary.accounts, summary.running_now),
        (2, 1, 3)
    );
    assert_eq!(
        (
            summary.outcomes.completed,
            summary.outcomes.failed,
            summary.outcomes.stopped
        ),
        (1, 1, 1)
    );
    assert_eq!(
        (
            summary.outcomes.with_tools,
            summary.outcomes.with_tool_errors
        ),
        (1, 1)
    );
    assert_eq!(
        summary
            .daily_sessions
            .iter()
            .map(|day| day.sessions)
            .sum::<i64>(),
        2
    );
    assert_eq!(
        summary.daily_turns.iter().map(|day| day.turns).sum::<i64>(),
        3
    );
    let empty = crate::services::admin_assistant_analytics::summary(
        &f.state.db,
        now + Duration::days(2),
        now + Duration::days(3),
        now,
    )
    .await
    .unwrap();
    assert_eq!((empty.sessions, empty.outcomes.completed), (0, 0));
    assert!(empty.daily_sessions.is_empty() && empty.daily_turns.is_empty());
    let path = format!(
        "/api/v1/admin/assistant/analytics?from={}&to={}",
        from.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    );
    let (status, body) = request(&f.state, "GET", &path, &f.human_token, None).await;
    assert!(status.is_success(), "{status} {body}");
    assert_eq!(body["active_sessions"], 2);
    assert!(!body.to_string().contains("private transcript"));
    assert!(body.get("user_id").is_none());
    for (query, expected) in [
        (
            "from=2026-01-01T00:00:00Z&to=2026-02-02T00:00:00Z",
            StatusCode::BAD_REQUEST,
        ),
        (
            "from=2026-01-02T00:00:00Z&to=2026-01-01T00:00:00Z",
            StatusCode::BAD_REQUEST,
        ),
    ] {
        assert_eq!(
            request(
                &f.state,
                "GET",
                &format!("/api/v1/admin/assistant/analytics?{query}"),
                &f.human_token,
                None
            )
            .await
            .0,
            expected
        );
    }
    // Operators and usage-only readers can inspect metadata, feedback and model usage.
    let roles = crate::services::role_service::get_platform_role_ids(&f.state.db)
        .await
        .unwrap();
    f.state
        .db
        .collection::<Document>(USERS)
        .update_one(
            doc! {"_id": &f.owner},
            doc! {"$set": {"is_admin": false, "role_ids": [&roles.operator]}},
        )
        .await
        .unwrap();
    assert!(
        request(&f.state, "GET", &path, &f.human_token, None)
            .await
            .0
            .is_success()
    );
    let usage_viewer = f
        .state
        .db
        .collection::<Document>(crate::models::role::COLLECTION_NAME)
        .find_one(doc! {"slug": "usage_viewer"})
        .await
        .unwrap()
        .unwrap();
    f.state
        .db
        .collection::<Document>(USERS)
        .update_one(
            doc! {"_id": &f.owner},
            doc! {"$set": {"role_ids": [usage_viewer.get_str("_id").unwrap()]}},
        )
        .await
        .unwrap();
    let window = format!(
        "from={}&to={}",
        from.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    );
    for path in [
        path,
        format!("/api/v1/admin/assistant/feedback?{window}"),
        format!("/api/v1/admin/assistant/model-usage?{window}"),
    ] {
        let (status, body) = request(&f.state, "GET", &path, &f.human_token, None).await;
        assert!(status.is_success(), "{path}: {status} {body}");
    }
    // Removing the role removes access again.
    f.state
        .db
        .collection::<Document>(USERS)
        .update_one(doc! {"_id": &f.owner}, doc! {"$set": {"role_ids": []}})
        .await
        .unwrap();
    for path in ["analytics", "feedback", "model-usage"] {
        let path = format!("/api/v1/admin/assistant/{path}?{window}");
        assert_eq!(
            request(&f.state, "GET", &path, &f.human_token, None)
                .await
                .0,
            StatusCode::FORBIDDEN,
            "{path}"
        );
    }
}

#[tokio::test]
async fn feedback_thread_preview_pages_anchor_and_redact_personal_and_group_context() {
    use crate::services::assistant_feedback_thread::preview;
    let f = fixture("feedback-thread-preview", false).await;
    let now = bson::DateTime::now();
    let mut first_cursor: Option<String> = None;
    for group in [false, true] {
        let parent = Uuid::new_v4().to_string();
        let feedback_id = Uuid::new_v4().to_string();
        let (parents, collection, scope) = if group {
            ("assistant_groups", GROUP_MESSAGES, "group_id")
        } else {
            (
                "assistant_conversations",
                ASSISTANT_MESSAGES,
                "conversation_id",
            )
        };
        f.state
            .db
            .collection::<Document>(parents)
            .insert_one(doc! {"_id": &parent})
            .await
            .unwrap();
        let ids = (0..14)
            .map(|_| Uuid::new_v4().to_string())
            .collect::<Vec<_>>();
        for (i, id) in ids.iter().enumerate() {
            f.state
                .db
                .collection::<Document>(collection)
                .insert_one(doc! {
                    "_id": id, scope: &parent, "seq": ((i+1)*10) as i64, "user_id": &f.owner,
                    "role": if i % 2 == 0 {"user"} else if group {"agent"} else {"assistant"},
                    "text": match i {
                        9 => format!("password: {}", "x".repeat(3_000)),
                        10 => "sk-a ".repeat(200),
                        _ => format!("message {} api_key=sk-secretcredential123456789", i+1),
                    },
                    "created_at": now, "activities": [{"arguments": "DO_NOT_EXPOSE_TOOL_BODY"}],
                    "attachments": [{"url": "DO_NOT_EXPOSE_ATTACHMENT_SECRET"}],
                })
                .await
                .unwrap();
        }
        f.state
            .db
            .collection::<Document>(FEEDBACK)
            .insert_one(doc! {
                "_id": &feedback_id, "user_id": &f.owner, "message_id": &ids[11],
                "conversation_id": if group {bson::Bson::Null} else {parent.clone().into()},
                "group_id": if group {parent.clone().into()} else {bson::Bson::Null},
                "vote": "down", "created_at": now, "updated_at": now,
            })
            .await
            .unwrap();
        for (offset, role) in ["system", "tool", "notice"].into_iter().enumerate() {
            f.state
                .db
                .collection::<Document>(collection)
                .insert_one(doc! {
                    "_id": Uuid::new_v4().to_string(), scope: &parent, "seq": 111_i64 + offset as i64,
                    "role": role, "text": "PRIVATE_SYSTEM_TOOL", "created_at": now,
                })
                .await
                .unwrap();
        }
        if !group {
            f.state
                .db
                .collection::<Document>(collection)
                .insert_one(doc! {
                    "_id": Uuid::new_v4().to_string(), scope: &parent, "seq": 114_i64,
                    "role": "user", "origin": "event", "text": "PRIVATE_WAKEUP", "created_at": now,
                })
                .await
                .unwrap();
        }
        let one = preview(&f.state.db, &feedback_id, None).await.unwrap();
        assert_eq!(one.messages.len(), 6);
        assert_eq!(one.messages.last().unwrap().id, ids[11]);
        assert!(one.messages.last().unwrap().rated);
        assert!(one.messages.iter().all(|m| !m.text.contains("sk-secret")));
        assert!(
            !one.messages
                .iter()
                .find(|m| m.id == ids[9])
                .unwrap()
                .truncated
        );
        assert!(
            one.messages
                .iter()
                .find(|m| m.id == ids[10])
                .unwrap()
                .truncated
        );
        let encoded = serde_json::to_string(&one.messages).unwrap();
        assert!(!encoded.contains("DO_NOT_EXPOSE"));
        let two = preview(&f.state.db, &feedback_id, one.next_cursor.as_deref())
            .await
            .unwrap();
        assert_eq!(two.messages.len(), 6);
        assert_eq!(two.messages[0].id, ids[0]);
        assert!(two.next_cursor.is_none());
        assert!(
            !two.messages
                .iter()
                .any(|m| one.messages.iter().any(|n| n.id == m.id))
        );
        if let Some(cursor) = &first_cursor {
            assert!(
                preview(&f.state.db, &feedback_id, Some(cursor))
                    .await
                    .is_err()
            );
        }
        // Even a matching envelope cannot move into another conversation.
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let foreign_id = Uuid::new_v4().to_string();
        f.state.db.collection::<Document>(collection).insert_one(doc! {
            "_id": &foreign_id, scope: "foreign-parent", "seq": 1_i64, "role": "user", "text": "PRIVATE", "created_at": now,
        }).await.unwrap();
        let forged = URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&[&feedback_id, &ids[11], &foreign_id]).unwrap());
        assert!(matches!(
            preview(&f.state.db, &feedback_id, Some(&forged)).await,
            Err(crate::errors::AppError::BadRequest(_))
        ));
        first_cursor = one.next_cursor;
        let path = format!("/api/v1/admin/assistant/feedback/{feedback_id}/thread");
        let (status, body) = request(&f.state, "GET", &path, &f.human_token, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["messages"].as_array().unwrap().len(), 6);
        // Another rater on the same group reply retains an independent row identity.
        let second_rating = Uuid::new_v4().to_string();
        f.state
            .db
            .collection::<Document>(FEEDBACK)
            .insert_one(doc! {
                "_id": &second_rating, "message_id": &ids[11],
                "conversation_id": if group {bson::Bson::Null} else {parent.clone().into()},
                "group_id": if group {parent.clone().into()} else {bson::Bson::Null},
            })
            .await
            .unwrap();
        assert_eq!(
            preview(&f.state.db, &second_rating, None)
                .await
                .unwrap()
                .messages
                .last()
                .unwrap()
                .id,
            ids[11]
        );
        f.state
            .db
            .collection::<Document>(FEEDBACK)
            .delete_one(doc! {"_id": &second_rating})
            .await
            .unwrap();
        assert!(matches!(
            preview(&f.state.db, &second_rating, None).await,
            Err(crate::errors::AppError::NotFound(_))
        ));
        f.state
            .db
            .collection::<Document>(collection)
            .delete_one(doc! {"_id": &ids[11]})
            .await
            .unwrap();
        assert!(
            preview(&f.state.db, &feedback_id, None)
                .await
                .unwrap()
                .unavailable
        );
    }
    // Metadata-only usage permission never confers transcript permission.
    let roles = crate::services::role_service::get_platform_role_ids(&f.state.db)
        .await
        .unwrap();
    f.state
        .db
        .collection::<Document>(USERS)
        .update_one(
            doc! {"_id": &f.owner},
            doc! {"$set": {"is_admin": false, "role_ids": [&roles.operator]}},
        )
        .await
        .unwrap();
    assert_eq!(
        request(
            &f.state,
            "GET",
            "/api/v1/admin/assistant/feedback/missing/thread",
            &f.human_token,
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let viewer = f
        .state
        .db
        .collection::<Document>(crate::models::role::COLLECTION_NAME)
        .find_one(doc! {"slug": "usage_viewer"})
        .await
        .unwrap()
        .unwrap();
    f.state
        .db
        .collection::<Document>(USERS)
        .update_one(
            doc! {"_id": &f.owner},
            doc! {"$set": {"role_ids": [viewer.get_str("_id").unwrap()]}},
        )
        .await
        .unwrap();
    let (status, body) = request(
        &f.state,
        "GET",
        "/api/v1/admin/assistant/feedback",
        &f.human_token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["can_preview_threads"], false);
    assert_eq!(
        request(
            &f.state,
            "GET",
            "/api/v1/admin/usage/free-grants?period=7d",
            &f.human_token,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &f.state,
            "GET",
            "/api/v1/admin/assistant/feedback/missing/thread",
            &f.human_token,
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    f.state
        .db
        .collection::<Document>(USERS)
        .update_one(doc! {"_id": &f.owner}, doc! {"$set": {"role_ids": []}})
        .await
        .unwrap();
    assert_eq!(
        request(
            &f.state,
            "GET",
            "/api/v1/admin/usage/free-grants?period=7d",
            &f.human_token,
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn real_work_internal_owner_list_allows_operator_writes_but_usage_viewer_reads_only() {
    let f = fixture("real-work-roles", false).await;
    let path = "/api/v1/admin/assistant/analytics/internal-owners";
    assert_eq!(
        request(
            &f.state,
            "GET",
            "/api/v1/admin/assistant/analytics?threshold=0",
            &f.human_token,
            None
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let (status, report) = request(
        &f.state,
        "GET",
        "/api/v1/admin/assistant/analytics?threshold=5",
        &f.human_token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["real_work"]["threshold"], 5);

    let roles = crate::services::role_service::get_platform_role_ids(&f.state.db)
        .await
        .unwrap();
    for role in [&roles.admin, &roles.operator] {
        f.state
            .db
            .collection::<Document>(USERS)
            .update_one(
                doc! {"_id":&f.owner},
                doc! {"$set":{"is_admin":false,"role_ids":[role]}},
            )
            .await
            .unwrap();
        let (status, body) = request(
            &f.state,
            "PUT",
            path,
            &f.human_token,
            Some(json!({"owner_ids":[&f.owner]})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["owner_ids"], json!([&f.owner]));
    }
    let viewer = f
        .state
        .db
        .collection::<Document>(crate::models::role::COLLECTION_NAME)
        .find_one(doc! {"slug":"usage_viewer"})
        .await
        .unwrap()
        .unwrap();
    f.state
        .db
        .collection::<Document>(USERS)
        .update_one(
            doc! {"_id":&f.owner},
            doc! {"$set":{"role_ids":[viewer.get_str("_id").unwrap()]}},
        )
        .await
        .unwrap();
    assert_eq!(
        request(&f.state, "GET", path, &f.human_token, None).await.0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &f.state,
            "PUT",
            path,
            &f.human_token,
            Some(json!({"owner_ids":[]}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    f.state
        .db
        .collection::<Document>(USERS)
        .update_one(doc! {"_id":&f.owner}, doc! {"$set":{"role_ids":[]}})
        .await
        .unwrap();
    assert_eq!(
        request(&f.state, "GET", path, &f.human_token, None).await.0,
        StatusCode::FORBIDDEN
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn real_work_failure_preserves_existing_analytics_and_recovers() {
    let f = fixture("real-work-degraded", false).await;
    let at = bson::DateTime::from_chrono(Utc::now() - Duration::minutes(1));
    f.state.db.collection::<Document>(ASSISTANT_MESSAGES).insert_many([
        doc! {"_id":"input","conversation_id":"thread","seq":1,"user_id":&f.owner,"turn_id":"turn","role":"user","created_at":at},
        doc! {"_id":"reply","conversation_id":"thread","seq":2,"user_id":&f.owner,"turn_id":"turn","role":"assistant","status":"completed","created_at":at},
    ]).await.unwrap();
    let path = "/api/v1/admin/assistant/analytics";
    let (status, baseline) = request(&f.state, "GET", path, &f.human_token, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(baseline["active_sessions"], 1);
    assert_eq!(baseline["outcomes"]["completed"], 1);
    assert!(baseline["real_work"].is_object());
    assert_eq!(baseline["real_work_unavailable"], false);
    // A corrupt optional-report setting fails the real aggregation only. Never
    // expose the underlying database error or stored material in the response.
    let settings = f
        .state
        .db
        .collection::<Document>("assistant_analytics_settings");
    settings
        .insert_one(doc! {"_id":"internal_owners","owner_ids":"PRIVATE_SENTINEL"})
        .await
        .unwrap();
    let (status, degraded) = request(&f.state, "GET", path, &f.human_token, None).await;
    assert_eq!(status, StatusCode::OK, "{degraded}");
    assert_eq!(degraded["real_work"], Value::Null);
    assert_eq!(degraded["real_work_unavailable"], true);
    for field in [
        "active_sessions",
        "active_accounts",
        "running_now",
        "outcomes",
        "daily_sessions",
        "daily_turns",
    ] {
        assert_eq!(degraded[field], baseline[field], "{field}");
    }
    assert!(!degraded.to_string().contains("PRIVATE_SENTINEL"));
    settings
        .delete_one(doc! {"_id":"internal_owners"})
        .await
        .unwrap();
    let (status, restored) = request(&f.state, "GET", path, &f.human_token, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(restored["real_work"].is_object());
    assert_eq!(restored["real_work_unavailable"], false);
    f.state.db.drop().await.unwrap();
}
