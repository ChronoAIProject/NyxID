//! Authoritative sideband fragments. Browser captions never enter this buffer.
use crate::errors::{AppError, AppResult};
use serde_json::Value;
pub const MAX_FRAGMENTS: usize = 256;
pub const MAX_TEXT_BYTES: usize = 4096;

use std::collections::{BTreeMap, HashSet, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speaker {
    User,
    Assistant,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Segment {
    #[serde(default)]
    pub fragments: Vec<crate::models::assistant_message::VoiceFragment>,
    pub id: String,
    pub speaker: Speaker,
    pub text: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub sealed: bool,
    pub complete: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupted: bool,
}
impl std::fmt::Debug for Segment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Segment { [REDACTED] }")
    }
}

struct Fragment {
    end_ms: i64,
    text: String,
}
struct Pending {
    id: String,
    fragments: BTreeMap<(i64, String), Fragment>,
    last_received_ms: i64,
}
#[derive(Default)]
pub struct Transcripts {
    normalized_pending: BTreeMap<String, Segment>,
    input: Option<Pending>,
    output: Option<Pending>,
    seen: HashSet<String>,
    order: VecDeque<String>,
    sealed_input: i64,
    sealed_output: i64,
}

impl Transcripts {
    pub fn has_unsealed_user_input(&self) -> bool {
        self.input.is_some()
            || self
                .normalized_pending
                .values()
                .any(|s| s.speaker == Speaker::User)
    }

    pub fn ingest(&mut self, event: &Value, now_ms: i64) -> AppResult<Vec<Segment>> {
        if event["type"] == "nyx.transcript" {
            let segment: Segment = serde_json::from_value(event["segment"].clone())
                .map_err(|_| AppError::VoiceProviderUnavailable)?;
            if segment.text.len() > MAX_TEXT_BYTES
                || (segment.interrupted
                    && (segment.speaker != Speaker::Assistant
                        || !segment.sealed
                        || segment.complete))
                || segment.fragments.len() > MAX_FRAGMENTS
                || segment
                    .fragments
                    .iter()
                    .any(|f| f.start_ms < 0 || f.end_ms < f.start_ms || f.end_ms > 1_830_000)
                || segment
                    .fragments
                    .iter()
                    .map(|f| f.text.len())
                    .sum::<usize>()
                    > MAX_TEXT_BYTES
            {
                return Err(AppError::VoiceProviderUnavailable);
            }
            if segment.sealed {
                self.normalized_pending.remove(&segment.id);
            } else {
                self.normalized_pending
                    .insert(segment.id.clone(), segment.clone());
                if self.normalized_pending.len() > 8 {
                    return Err(AppError::VoiceProviderUnavailable);
                }
            }
            return Ok(vec![segment]);
        }
        let speaker = match event["type"].as_str() {
            Some("session.input_transcript.delta") => Speaker::User,
            Some("session.output_transcript.delta") => Speaker::Assistant,
            _ => return Ok(Vec::new()),
        };
        let invalid = || AppError::VoiceProviderUnavailable;
        let id = event["event_id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .ok_or_else(invalid)?;
        if self.seen.contains(id) {
            return Ok(Vec::new());
        }
        let start = event["start_ms"].as_i64().ok_or_else(invalid)?;
        let end = event["end_ms"].as_i64().ok_or_else(invalid)?;
        let text = event["delta"]
            .as_str()
            .filter(|s| s.len() <= 4096)
            .ok_or_else(invalid)?;
        if start < 0 || end < start || end > 1_830_000 {
            return Err(invalid());
        }
        self.seen.insert(id.into());
        self.order.push_back(id.into());
        if self.order.len() > 4096
            && let Some(old) = self.order.pop_front()
        {
            self.seen.remove(&old);
        }
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let (pending, sealed) = if speaker == Speaker::User {
            (&mut self.input, &mut self.sealed_input)
        } else {
            (&mut self.output, &mut self.sealed_output)
        };
        // Never rewrite a sealed/possibly executed utterance with a late fragment.
        if start < *sealed {
            return Ok(Vec::new());
        }
        let mut results = Vec::new();
        if let Some(p) = pending.as_ref() {
            let first = p.fragments.first_key_value().map_or(start, |(k, _)| k.0);
            let bytes: usize = p.fragments.values().map(|f| f.text.len()).sum();
            if end - first > 15_000 || bytes + text.len() > 4096 {
                let segment = assemble(p, speaker, true, false);
                *sealed = segment.end_ms;
                results.push(segment);
                *pending = None;
            }
        }
        let p = pending.get_or_insert_with(|| Pending {
            id: uuid::Uuid::new_v4().to_string(),
            fragments: BTreeMap::new(),
            last_received_ms: now_ms,
        });
        if p.fragments.len() >= MAX_FRAGMENTS {
            return Err(invalid());
        }
        p.last_received_ms = now_ms;
        p.fragments.insert(
            (start, id.into()),
            Fragment {
                end_ms: end,
                text: text.into(),
            },
        );
        results.push(assemble(p, speaker, false, true));
        Ok(results)
    }

    pub fn seal_ready(&mut self, now_ms: i64, disconnected: bool) -> Vec<Segment> {
        let mut out = Vec::new();
        if disconnected {
            out.extend(
                std::mem::take(&mut self.normalized_pending)
                    .into_values()
                    .map(|mut s| {
                        s.sealed = true;
                        s.complete = false;
                        s
                    }),
            );
        }
        for (pending, sealed, speaker) in [
            (&mut self.input, &mut self.sealed_input, Speaker::User),
            (
                &mut self.output,
                &mut self.sealed_output,
                Speaker::Assistant,
            ),
        ] {
            if pending
                .as_ref()
                .is_some_and(|p| disconnected || now_ms - p.last_received_ms >= 1000)
            {
                let p = pending.take().expect("checked pending");
                let segment = assemble(&p, speaker, true, !disconnected);
                *sealed = segment.end_ms;
                out.push(segment);
            }
        }
        out
    }
}

fn assemble(p: &Pending, speaker: Speaker, sealed: bool, complete: bool) -> Segment {
    Segment {
        interrupted: false,
        fragments: p
            .fragments
            .iter()
            .map(
                |((start, _), fragment)| crate::models::assistant_message::VoiceFragment {
                    text: fragment.text.clone(),
                    start_ms: *start,
                    end_ms: fragment.end_ms,
                },
            )
            .collect(),
        id: p.id.clone(),
        speaker,
        text: p.fragments.values().map(|f| f.text.as_str()).collect(),
        start_ms: p.fragments.first_key_value().map_or(0, |(k, _)| k.0),
        end_ms: p.fragments.values().map(|f| f.end_ms).max().unwrap_or(0),
        sealed,
        complete,
    }
}

/// Most recent captions in the order in which the conversation allocated them.
pub async fn snapshot_captions(
    db: &mongodb::Database,
    call: &crate::models::assistant_voice_session::VoiceSession,
) -> AppResult<Vec<crate::models::assistant_message::AssistantMessage>> {
    use crate::models::assistant_message::COLLECTION_NAME;
    use futures::TryStreamExt;
    use mongodb::bson::doc;

    let mut captions: Vec<_> = db
        .collection(COLLECTION_NAME)
        .find(
            doc! {"user_id": &call.user_id, "conversation_id": &call.conversation_id,
            "voice.session_id": &call.id},
        )
        .sort(doc! {"seq": -1})
        .limit(16)
        .await?
        .try_collect()
        .await?;
    captions.reverse();
    Ok(captions)
}

/// Checkpoint a segment into the existing sequence allocator, under the session
/// lease. Transcript-only rows never become agent instructions by themselves.
pub async fn persist(
    db: &mongodb::Database,
    call: &crate::models::assistant_voice_session::VoiceSession,
    segment: &Segment,
) -> AppResult<()> {
    use crate::models::{
        assistant_conversation::{AssistantConversation, COLLECTION_NAME as THREADS},
        assistant_message::{AssistantMessage, COLLECTION_NAME as MESSAGES, VoiceTranscript},
        assistant_voice_session::COLLECTION_NAME as CALLS,
    };
    use mongodb::bson::{self, doc};
    let db = db.clone();
    let call = call.clone();
    let segment = segment.clone();
    let mut tx = db.client().start_session().await?;
    tx.start_transaction().and_run2(async move |tx| {
        let result:AppResult<()>=Box::pin(async {
            if db.collection::<bson::Document>(CALLS).update_one(super::session::fence(&call),doc!{"$set":{"transcript_fence":uuid::Uuid::new_v4().to_string()}})
                .session(&mut *tx).await?.matched_count!=1 {return Err(AppError::Conflict("Voice lease lost".into()));}
            let messages=db.collection::<AssistantMessage>(MESSAGES);
            let metadata=VoiceTranscript{interrupted:segment.interrupted,fragments:segment.fragments.clone(),session_id:call.id.clone(),segment_id:segment.id.clone(),start_ms:segment.start_ms,
                end_ms:segment.end_ms,sealed:segment.sealed,complete:segment.complete,delivery:if segment.speaker==Speaker::User {"received"}else{"generated"}.into(),
                request_id:None,backend_message_id:None};
            if let Some(row)=messages.find_one(doc!{"_id":&segment.id,"user_id":&call.user_id,"conversation_id":&call.conversation_id})
                .session(&mut *tx).await? {
                if row.voice.as_ref().is_some_and(|v|!v.sealed && v.request_id.is_none()) {
                    messages.update_one(doc!{"_id":&row.id},doc!{"$set":{"text":&segment.text,"voice":bson::to_bson(&metadata)
                        .map_err(|_|AppError::Internal("Voice transcript serialization failed".into()))?}}).session(&mut *tx).await?;
                }
                return Ok(());
            }
            let thread=db.collection::<AssistantConversation>(THREADS).find_one_and_update(
                doc!{"_id":&call.conversation_id,"user_id":&call.user_id},doc!{"$inc":{"message_count":1},"$set":{"updated_at":bson::DateTime::now()}})
                .return_document(mongodb::options::ReturnDocument::After).session(&mut *tx).await?
                .ok_or_else(||AppError::NotFound("Voice conversation unavailable".into()))?;
            messages.insert_one(AssistantMessage{
                supplemental_result_claims: Vec::new(),
                skill_actions: Vec::new(),
            automation_work: None,
                execution_task: None,delegated_images:Default::default(),
                media_event_ids: Vec::new(),
                media_queue_notice_id: None,
        media_pending: None,
                media_bound: None,turn_metadata:None,platform_delivery_recovery_queued:false,platform_reply:None,platform_origin:None,retry_claimed_by:None,activity_count:None,continuation_of:None,specialist_id:None,steering:None,author:Some(crate::models::assistant_message::MessageAuthor::Owner),id:segment.id.clone(),voice:Some(metadata),execution_pending:true,
                conversation_id:call.conversation_id.clone(),user_id:call.user_id.clone(),seq:thread.message_count,
                turn_id:uuid::Uuid::new_v4().to_string(),role:if segment.speaker==Speaker::User {"user"}else{"assistant"}.into(),
                text:segment.text.clone(),status:"completed".into(),error_code:None,upstream_error_code:None,error_detail:None,created_at:chrono::Utc::now(),activities:Vec::new(),
                activity_total:0,attachments:Vec::new(),origin:None,via:Some("voice".into()),retry_of:None,report_to:None}).session(&mut *tx).await?;
            Ok(())
        }).await;
        super::super::api_key_mutation_service::transaction_result(result)
    }).await.map_err(super::super::api_key_mutation_service::map_transaction_error)
}

pub async fn delegate(
    db: &mongodb::Database,
    call: &crate::models::assistant_voice_session::VoiceSession,
    source_id: &str,
    segment: &Segment,
) -> AppResult<crate::models::assistant_voice::VoiceRequest> {
    if !segment.sealed
        || !segment.complete
        || segment.speaker != Speaker::User
        || source_id.is_empty()
        || source_id.len() > 256
    {
        return Err(AppError::ValidationError(
            "Voice delegation needs a complete user segment".into(),
        ));
    }
    admit_task(db, call, source_id, &segment.id, &segment.text, None).await
}

/// Admit model-authored intent directly. Captions and provider offsets never
/// select or construct this task; the session supplies every authority field.
pub(super) async fn delegate_task(
    db: &mongodb::Database,
    call: &crate::models::assistant_voice_session::VoiceSession,
    source_id: &str,
    text: &str,
    source: crate::models::assistant_voice::VoiceTaskSource,
) -> AppResult<crate::models::assistant_voice::VoiceRequest> {
    if text.trim().is_empty()
        || text.len() > 16_384
        || source_id.is_empty()
        || source_id.len() > 256
    {
        return Err(AppError::ValidationError(
            "Invalid model-authored voice task".into(),
        ));
    }
    admit_task(
        db,
        call,
        source_id,
        &uuid::Uuid::new_v4().to_string(),
        text,
        Some(source),
    )
    .await
}

async fn admit_task(
    db: &mongodb::Database,
    call: &crate::models::assistant_voice_session::VoiceSession,
    source_id: &str,
    message_id: &str,
    text: &str,
    model_task: Option<crate::models::assistant_voice::VoiceTaskSource>,
) -> AppResult<crate::models::assistant_voice::VoiceRequest> {
    use crate::models::assistant_voice::{RequestState, VoiceRequest};
    use mongodb::bson::doc;
    Box::pin(super::client_key::revalidate(db, call)).await?;
    super::super::assistant_voice::require_enabled(db, &call.user_id).await?;
    super::super::assistant_voice::thread(db, &call.user_id, &call.conversation_id).await?;
    // A session hint is not a marked task. Resolve before first queue admission;
    // continuation requests retain their durable enrollment and drain normally.
    let execution_enrolled = call.execution_enrolled
        && call.client_key.is_none()
        && crate::services::execution_permission_enrollment::live_enabled(db, &call.user_id, None)
            .await?;
    let request = VoiceRequest {
        eligibility_revision: call.eligibility_revision,
        execution_enrolled,
        model_task,
        progress: None,
        timing: Default::default(),
        started_at: None,
        terminal_error_code: None,
        async_operation_pending: false,
        id: uuid::Uuid::new_v4().to_string(),
        user_id: call.user_id.clone(),
        conversation_id: call.conversation_id.clone(),
        task_conversation_id: None,
        session_id: call.id.clone(),
        source_id: source_id.into(),
        message_id: message_id.into(),
        message_seq: 0,
        turn_id: uuid::Uuid::new_v4().to_string(),
        state: RequestState::Queued,
        pending_acknowledgement_ids: Vec::new(),
        acknowledgement_id: None,
        credential_api_key_id: None,
        parent_turn_id: None,
        root_request_id: None,
        result_message_id: None,
        recovery_replays: 0,
        created_at: chrono::Utc::now(),
        expires_at: chrono::Utc::now() + chrono::Duration::minutes(30),
    };
    let db = db.clone();
    let call = call.clone();
    let text = text.to_owned();
    let mut tx = db.client().start_session().await?;
    tx.start_transaction()
        .and_run2(async move |tx| {
            let result = Box::pin(async {
                Box::pin(super::client_key::fence_call(&db, &call, tx)).await?;
                let mut admission_fence = super::session::fence(&call);
                admission_fence.extend(doc! {"live_slot":true,"end_requested":false,
                "deadline":{"$gt":mongodb::bson::DateTime::now()}});
                if db
                    .collection::<mongodb::bson::Document>(
                        crate::models::assistant_voice_session::COLLECTION_NAME,
                    )
                    .update_one(
                        admission_fence,
                        doc! {"$set":{"admission_fence":uuid::Uuid::new_v4().to_string()}},
                    )
                    .session(&mut *tx)
                    .await?
                    .matched_count
                    != 1
                {
                    return Err(AppError::Conflict("Voice lease lost".into()));
                }
                super::super::assistant_voice::enqueue_in_session(&db, request.clone(), &text, tx)
                    .await
            })
            .await;
            super::super::api_key_mutation_service::transaction_result(result)
        })
        .await
        .map_err(super::super::api_key_mutation_service::map_transaction_error)
}

#[cfg(test)]
mod interruption_tests {
    use super::*;
    use mongodb::bson::{Document, doc};
    use serde_json::json;

    #[tokio::test]
    async fn explicit_interruption_persists_and_legacy_segments_keep_their_shape() {
        let (state, _, call) = super::super::tests::setup("voice_interruption_metadata").await;
        let mut transcripts = Transcripts::default();
        let mut event = json!({"type":"nyx.transcript","segment":{
            "id":uuid::Uuid::new_v4().to_string(),"speaker":"assistant","text":"spoken words",
            "start_ms":0,"end_ms":1000,"sealed":true,"complete":false,"interrupted":true
        }});
        let segment = transcripts.ingest(&event, 1000).unwrap().remove(0);
        persist(&state.db, &call, &segment).await.unwrap();
        let rows = state
            .db
            .collection::<Document>(crate::models::assistant_message::COLLECTION_NAME);
        let row = rows
            .find_one(doc! {"_id":&segment.id})
            .await
            .unwrap()
            .unwrap();
        assert!(
            row.get_document("voice")
                .unwrap()
                .get_bool("interrupted")
                .unwrap()
        );

        event["segment"]
            .as_object_mut()
            .unwrap()
            .remove("interrupted");
        event["segment"]["id"] = uuid::Uuid::new_v4().to_string().into();
        let legacy = transcripts.ingest(&event, 1100).unwrap().remove(0);
        assert!(!legacy.interrupted);
        persist(&state.db, &call, &legacy).await.unwrap();
        let row = rows
            .find_one(doc! {"_id":&legacy.id})
            .await
            .unwrap()
            .unwrap();
        assert!(
            !row.get_document("voice")
                .unwrap()
                .contains_key("interrupted")
        );
        state.db.drop().await.unwrap();
    }

    #[test]
    fn bounded_continuations_and_disconnect_seals_never_infer_interruption() {
        let mut transcripts = Transcripts::default();
        let event = |id: &str, start, end| {
            json!({"type":"session.output_transcript.delta",
            "event_id":id,"start_ms":start,"end_ms":end,"delta":"continuing words"})
        };
        transcripts.ingest(&event("first", 0, 1000), 1000).unwrap();
        let continuation = transcripts
            .ingest(&event("next", 15000, 16000), 16000)
            .unwrap();
        assert!(continuation[0].sealed && !continuation[0].complete);
        assert!(!continuation[0].interrupted);
        assert!(
            transcripts
                .seal_ready(17000, true)
                .iter()
                .all(|row| !row.interrupted)
        );
    }
}
