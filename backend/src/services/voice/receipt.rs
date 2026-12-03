//! Deterministic call-end snapshot on the ordinary, transactionally sequenced timeline.
use crate::{
    errors::AppResult,
    models::{
        assistant_conversation::{AssistantConversation, COLLECTION_NAME as THREADS},
        assistant_message::{AssistantMessage, COLLECTION_NAME as MESSAGES},
        assistant_voice::{REQUESTS, RequestState, VoiceRequest},
        assistant_voice_session::{COLLECTION_NAME as CALLS, VoiceSession},
    },
};
use chrono::Utc;
use futures::TryStreamExt;
use mongodb::{
    ClientSession, Database,
    bson::{self, Document, doc},
    options::ReturnDocument,
};
use std::collections::HashMap;

/// Called in the same transaction that releases the live slot. Recovery cannot
/// overwrite this snapshot or allocate a second timeline sequence.
pub async fn append(db: &Database, tx: &mut ClientSession, call: &VoiceSession) -> AppResult<()> {
    let Some(thread) = db
        .collection::<AssistantConversation>(THREADS)
        .find_one_and_update(
            doc! {"_id":&call.conversation_id,"user_id":&call.user_id},
            doc! {"$inc":{"message_count":1},"$set":{"updated_at":bson::DateTime::now()}},
        )
        .return_document(ReturnDocument::After)
        .session(&mut *tx)
        .await?
    else {
        return Ok(());
    };
    let mut request_cursor = db
        .collection::<VoiceRequest>(REQUESTS)
        .find(doc! {"session_id":&call.id,"user_id":&call.user_id})
        .sort(doc! {"message_seq":1})
        .session(&mut *tx)
        .await?;
    let requests: Vec<VoiceRequest> = request_cursor.stream(&mut *tx).try_collect().await?;
    let source_ids: Vec<_> = requests.iter().map(|r| r.message_id.clone()).collect();
    let mut source_cursor = db
        .collection::<AssistantMessage>(MESSAGES)
        .find(doc! {"_id":{"$in":&source_ids},"user_id":&call.user_id})
        .session(&mut *tx)
        .await?;
    let sources: Vec<AssistantMessage> = source_cursor.stream(&mut *tx).try_collect().await?;
    let source_map: HashMap<_, _> = sources.into_iter().map(|m| (m.id.clone(), m)).collect();
    let request_ids: Vec<_> = requests.iter().map(|r| r.id.clone()).collect();
    let mut card_cursor = db
        .collection::<Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME)
        .find(doc! {"voice_request_id":{"$in":&request_ids},"status":{"$in":["allowed","denied","used"]}})
        .session(&mut *tx)
        .await?;
    let cards: Vec<Document> = card_cursor.stream(&mut *tx).try_collect().await?;
    let seconds = (call.closed_at.unwrap_or_else(Utc::now) - call.created_at)
        .num_seconds()
        .clamp(0, 1800);
    let mut text = render(seconds, &requests, &source_map, &cards);
    text.push_str("\n\n");
    text.push_str(&receipt_notice(
        call.end_reason.as_deref(),
        call.startup_failed,
        call.last_user_at != call.created_at,
        requests.iter().any(super::progress::pending),
    ));
    let id = uuid::Uuid::new_v4().to_string();
    db.collection::<AssistantMessage>(MESSAGES)
        .insert_one(AssistantMessage {
            supplemental_result_claims: Vec::new(),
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
            report_to: None,
            continuation_of: None,
            retry_of: None,
            retry_claimed_by: None,
            activity_count: None,
            specialist_id: None,
            steering: None,
            author: None,
            id: id.clone(),
            conversation_id: call.conversation_id.clone(),
            user_id: call.user_id.clone(),
            seq: thread.message_count,
            turn_id: call.id.clone(),
            role: "assistant".into(),
            text,
            status: "completed".into(),
            error_code: None,
            upstream_error_code: None,
            turn_metadata: None,
            error_detail: None,
            created_at: call.closed_at.unwrap_or_else(Utc::now),
            activities: vec![],
            activity_total: 0,
            attachments: vec![],
            origin: None,
            via: Some("voice".into()),
            voice: None,
            execution_pending: true,
        })
        .session(&mut *tx)
        .await?;
    db.collection::<Document>(CALLS)
        .update_one(
            doc! {"_id":&call.id},
            doc! {"$set":{"receipt_message_id":id}},
        )
        .session(&mut *tx)
        .await?;
    Ok(())
}

fn receipt_notice(
    end_reason: Option<&str>,
    startup_failed: bool,
    speech_transcribed: bool,
    continuing: bool,
) -> String {
    let reason = if startup_failed {
        Some("start_failed")
    } else {
        end_reason
    };
    let mut notice = super::progress::close_notice(reason, continuing);
    if !speech_transcribed && matches!(reason, Some("user_ended" | "idle")) {
        notice.push_str(" No speech was transcribed during this call.");
    }
    notice
}

fn render(
    seconds: i64,
    requests: &[VoiceRequest],
    sources: &HashMap<String, AssistantMessage>,
    cards: &[Document],
) -> String {
    let mut text = format!("**Call receipt** · {}:{:02}", seconds / 60, seconds % 60);
    // Direct service calls use ordinary live turns rather than VoiceRequests.
    // An empty task list does not establish that the call performed no actions.
    if requests.is_empty() {
        return text;
    }
    text.push_str("\n\nTasks:\n");
    for request in requests {
        let title = sources
            .get(&request.message_id)
            .map(|m| m.text.replace(['\n', '\r'], " "))
            .unwrap_or_else(|| "Voice request".into());
        let title: String = title.chars().take(96).collect();
        let status = match &request.state {
            RequestState::Completed => "Done",
            RequestState::Claimed => "Running",
            RequestState::Queued => "Queued",
            RequestState::Cancelled
                if crate::services::assistant_voice::request_outcome(request) == Some("failed") =>
            {
                "Failed"
            }
            RequestState::Cancelled => "Cancelled",
            RequestState::AwaitingConfirmation => "Needs your OK",
        };
        let link = request
            .result_message_id
            .as_deref()
            .map(|id| format!(" · [result](#message-{id})"))
            .unwrap_or_default();
        text.push_str(&format!("\n- **{title}** — {status}{link}"));
        for card in cards
            .iter()
            .filter(|card| card.get_str("voice_request_id").ok() == Some(request.id.as_str()))
        {
            let decision = match card.get_str("status").unwrap_or("unknown") {
                "allowed" | "used" => "approved",
                "denied" => "denied",
                _ => "decided",
            };
            text.push_str(&format!("\n  - Confirmation: {decision}"));
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(state: RequestState, id: &str, message_id: &str) -> VoiceRequest {
        VoiceRequest {
            eligibility_revision: 0,
            execution_enrolled: false,
            model_task: None,
            progress: None,
            timing: Default::default(),
            started_at: None,
            terminal_error_code: None,
            async_operation_pending: false,
            id: id.into(),
            user_id: "owner".into(),
            conversation_id: "thread".into(),
            task_conversation_id: Some("hidden".into()),
            session_id: "call".into(),
            source_id: id.into(),
            message_id: message_id.into(),
            message_seq: 1,
            turn_id: id.into(),
            state,
            pending_acknowledgement_ids: Vec::new(),
            acknowledgement_id: None,
            credential_api_key_id: None,
            parent_turn_id: None,
            root_request_id: None,
            result_message_id: Some("result-1".into()),
            recovery_replays: 0,
            created_at: Utc::now(),
            expires_at: Utc::now(),
        }
    }

    #[test]
    fn voice_receipt_distinguishes_no_transcription_and_start_failure() {
        assert_eq!(
            receipt_notice(Some("user_ended"), false, true, false),
            "The audio call ended."
        );
        assert_eq!(
            receipt_notice(Some("user_ended"), false, false, false),
            "The audio call ended. No speech was transcribed during this call."
        );
        assert_eq!(
            receipt_notice(Some("idle"), false, false, false),
            "The quiet call ended. No speech was transcribed during this call."
        );
        assert_eq!(
            receipt_notice(Some("start_failed"), false, false, false),
            "The voice call could not start."
        );
        for reason in ["close_unconfirmed", "recovered"] {
            assert_eq!(
                receipt_notice(Some(reason), true, false, false),
                "The voice call could not start."
            );
        }
        assert_eq!(
            receipt_notice(Some("client_lost"), false, false, false),
            "The voice connection ended."
        );
    }

    #[test]
    fn voice_2142_receipt_distinguishes_failure_from_stop() {
        let mut failed = request(RequestState::Cancelled, "failed", "m1");
        failed.terminal_error_code = Some("model_authority_changed".into());
        let stopped = request(RequestState::Cancelled, "stopped", "m2");
        let text = render(20, &[failed, stopped], &HashMap::new(), &[]);
        assert!(text.contains("— Failed"));
        assert!(text.contains("— Cancelled"));
    }

    #[test]
    fn receipt_hides_empty_work_and_lists_human_statuses_and_results() {
        let empty = render(12, &[], &HashMap::new(), &[]);
        assert_eq!(empty, "**Call receipt** · 0:12");
        assert!(!empty.contains("Cost:"));
        let done = request(RequestState::Completed, "r1", "m1");
        let queued = request(RequestState::Queued, "r2", "m2");
        let sources = HashMap::from([(
            "m1".into(),
            AssistantMessage {
                supplemental_result_claims: Vec::new(),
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
                report_to: None,
                continuation_of: None,
                retry_of: None,
                retry_claimed_by: None,
                activity_count: None,
                specialist_id: None,
                steering: None,
                author: None,
                voice: None,
                execution_pending: true,
                id: "m1".into(),
                conversation_id: "thread".into(),
                user_id: "owner".into(),
                seq: 1,
                turn_id: "r1".into(),
                role: "user".into(),
                text: "Check my calendar".into(),
                status: "completed".into(),
                error_code: None,
                upstream_error_code: None,
                turn_metadata: None,
                error_detail: None,
                created_at: Utc::now(),
                activities: Vec::new(),
                activity_total: 0,
                attachments: Vec::new(),
                origin: None,
                via: Some("voice".into()),
            },
        )]);
        let text = render(72, &[done, queued], &sources, &[]);
        assert!(text.contains("Tasks:\n"));
        assert!(text.contains("Check my calendar"));
        assert!(text.contains("Done"));
        assert!(text.contains("Queued"));
        assert!(text.contains("#message-result-1"));
        assert!(text.contains("**Call receipt** · 1:12"));
        assert!(!text.contains("Cost:"));
        assert!(!text.contains("Credits:"));
    }
}
