//! Durable provider responses. Reads never recreate or resubmit model/tool work.
pub(crate) mod primary;
pub(crate) mod storage;

use crate::{
    crypto::{
        aes::EncryptionKeys,
        record_field::{self, RecordContext},
    },
    errors::{AppError, AppResult},
    models::{
        assistant_message::AssistantMessage,
        nyxbot_channel::{EVENTS_COLLECTION_NAME as EVENTS, NyxbotChannel, NyxbotEvent},
        nyxbot_gateway_response::{COLLECTION_NAME as RESPONSES, GatewayResponse},
        nyxbot_response_read::ReplyPayload,
    },
};
use bson::{Document, doc};
use chrono::Utc;
use mongodb::{Database, IndexModel, options::IndexOptions};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};

pub const RELAY_READINESS: &str = "nyxbot:relay-response-recovery-v1";
pub const RETENTION_HOURS: i64 = 24;
pub const MEDIA_UNAVAILABLE: &str = "Attachments are unavailable on this native gateway connection. Please send the information as text or upload it in NyxID.";
const MAX_TEXT_CHARS: usize = 32_000;
// Relay turns retain the engine's complete answer, including multipart text.
// Snapshot + terminal + item frames repeat it; keep the encrypted document
// below MongoDB's 16 MiB document limit. Native output keeps its existing cap.
const MAX_PAYLOAD_BYTES: usize = 15 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct Payload {
    pub snapshot: Value,
    pub frames: Vec<Value>,
}
fn invalid() -> AppError {
    AppError::ValidationError("Invalid recovery command".into())
}
fn unavailable() -> AppError {
    AppError::Internal("Response recovery unavailable".into())
}

/// Only protocol command identity is echoed. In particular, opaque event
/// capabilities, credentials and arbitrary client metadata cannot enter replay.
pub fn metadata(value: &Value) -> AppResult<BTreeMap<String, String>> {
    let map: BTreeMap<String, String> =
        serde_json::from_value(value.clone()).map_err(|_| invalid())?;
    if map.len() != 4
        || map.iter().any(|(k, v)| {
            !matches!(
                k.as_str(),
                "cmaeg.channel" | "cmaeg.event" | "cmaeg.partition" | "cmaeg.actor"
            ) || v.is_empty()
                || v.len() > 512
        })
    {
        return Err(invalid());
    }
    Ok(map)
}
pub(crate) fn conversation_identity(channel: &str, binding: &str, partition: &str) -> String {
    let hash = crate::crypto::token::hash_token(&format!("{channel}:{binding}:{partition}"));
    format!("nyxbot_{}", &hash[..32])
}

impl Payload {
    pub fn new(id: &str, identity: &str, metadata: BTreeMap<String, String>) -> Self {
        let snapshot = json!({"id":id,"object":"response","status":"queued", "output":[],
            "conversation":{"id":identity}, "metadata":metadata});
        let mut result = Self {
            snapshot,
            frames: vec![],
        };
        result.lifecycle("created");
        result
    }
    fn has_output(&self) -> bool {
        self.snapshot["output"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    }
    fn lifecycle(&mut self, name: &str) {
        self.frames.push(
            json!({"type":format!("response.{name}"),"sequence_number":self.frames.len(),
            "response":self.snapshot}),
        );
    }
    pub fn progress(&mut self) -> bool {
        if self.snapshot["status"] != "queued" {
            return false;
        }
        self.snapshot["status"] = json!("in_progress");
        self.lifecycle("in_progress");
        true
    }
    pub fn finish(&mut self, text: Option<&str>, failed: bool) {
        let text = text.map(|text| text.chars().take(MAX_TEXT_CHARS).collect::<String>());
        self.finish_text(text.as_deref(), failed);
    }
    pub(crate) fn finish_text(&mut self, text: Option<&str>, failed: bool) {
        self.progress();
        if let Some(text) = text.filter(|s| !s.trim().is_empty()) {
            let item = json!({"id":format!("msg_{}",self.snapshot["id"].as_str().unwrap_or_default()),
                "type":"message","role":"assistant","status":"completed",
                "content":[{"type":"output_text","text":text}]});
            self.snapshot["output"] = json!([item]);
            self.frames.push(
                json!({"type":"response.output_item.done", "sequence_number":self.frames.len(),
                "output_index":0,"item":item}),
            );
        }
        self.snapshot["status"] = json!(if failed { "failed" } else { "completed" });
        if failed {
            self.snapshot["error"] = json!({"code":"provider_turn_failed","message":"NyxBot could not finish this turn."});
        }
        self.lifecycle(if failed { "failed" } else { "completed" });
    }
    pub(crate) fn encoded(&self) -> AppResult<zeroize::Zeroizing<Vec<u8>>> {
        let bytes = zeroize::Zeroizing::new(serde_json::to_vec(self).map_err(|_| unavailable())?);
        if bytes.len() > MAX_PAYLOAD_BYTES {
            return Err(unavailable());
        }
        Ok(bytes)
    }
}
pub async fn payload(keys: &EncryptionKeys, row: &GatewayResponse) -> AppResult<Payload> {
    decode(&storage::open(keys, row).await?)
}

pub(crate) async fn event_reply(
    keys: &EncryptionKeys,
    event_id: &str,
    channel: &NyxbotChannel,
    response_id: &str,
    reply: &ReplyPayload,
) -> AppResult<Payload> {
    let field = [super::nyxbot_event_record::REPLY, &channel.id, response_id];
    let context = RecordContext::new(EVENTS, event_id, &channel.user_id, &field)?;
    open_payload(keys, &context, reply.context_version, &reply.ciphertext).await
}

async fn open_payload(
    keys: &EncryptionKeys,
    context: &RecordContext<'_>,
    version: Option<u8>,
    ciphertext: &[u8],
) -> AppResult<Payload> {
    let bytes = record_field::decrypt_context(keys, context, version, ciphertext).await?;
    decode(&bytes)
}

pub(super) fn decode(bytes: &[u8]) -> AppResult<Payload> {
    if bytes.len() > MAX_PAYLOAD_BYTES {
        return Err(unavailable());
    }
    serde_json::from_slice(bytes).map_err(|_| unavailable())
}
pub async fn ensure_indexes(db: &Database) -> Result<(), mongodb::error::Error> {
    super::nyxbot_response_read::ensure_indexes(db).await?;
    use super::channel_bot_health::answer;
    for (collection, partial) in [
        (EVENTS, answer::event_filter()),
        (RESPONSES, answer::response_filter()),
    ] {
        db.collection::<Document>(collection)
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"channel_id":1,"created_at":-1,"_id":-1})
                    .options(
                        IndexOptions::builder()
                            .partial_filter_expression(partial)
                            .build(),
                    )
                    .build(),
            )
            .await?;
    }
    for (keys, opts) in [
        (
            doc! {"response_id":1},
            IndexOptions::builder().unique(true).build(),
        ),
        (
            doc! {"expires_at":1},
            IndexOptions::builder().expire_after(Duration::ZERO).build(),
        ),
        (doc! {"event_key":1}, IndexOptions::default()),
        (
            doc! {"user_id":1,"conversation_id":1},
            IndexOptions::default(),
        ),
        (doc! {"terminal":1,"checked_at":1}, IndexOptions::default()),
    ] {
        db.collection::<Document>(RESPONSES)
            .create_index(IndexModel::builder().keys(keys).options(opts).build())
            .await?;
    }
    Ok(())
}
pub async fn load(
    db: &Database,
    channel: &NyxbotChannel,
    id: &str,
) -> AppResult<Option<GatewayResponse>> {
    if db
        .collection::<Document>(crate::models::user::COLLECTION_NAME)
        .find_one(doc! {
            "_id":&channel.user_id,"is_active":true,"platform_personal_deleting":{"$ne":true},
        })
        .projection(doc! {"_id":1})
        .await?
        .is_none()
    {
        return Ok(None);
    }
    let response = db
        .collection::<GatewayResponse>(RESPONSES)
        .find_one(doc! {"response_id":id,"channel_id":&channel.id,
        "user_id":&channel.user_id,"binding_id":&channel.binding_id,
        "expires_at":{"$gt":bson::DateTime::now()}})
        .await?;
    if channel.org_specialist.is_some()
        && let Some(response) = &response
        && let Some(event) = db
            .collection::<NyxbotEvent>(EVENTS)
            .find_one(doc! {"_id":&response.event_key,"channel_id":&channel.id})
            .await?
        && let Some(d) = event.delivery.as_ref()
    {
        let e = d
            .origin
            .org_execution
            .as_ref()
            .ok_or_else(super::org_channel_service::denied)?;
        super::org_channel_service::validate(db, &d.origin, &e.actor_id, &e.agent_id).await?;
    }
    Ok(response)
}
pub async fn finish(
    db: &Database,
    keys: &EncryptionKeys,
    row: &GatewayResponse,
    text: Option<&str>,
    failed: bool,
) -> AppResult<()> {
    finish_bound(db, keys, row, text, failed, None).await
}

async fn finish_bound(
    db: &Database,
    keys: &EncryptionKeys,
    row: &GatewayResponse,
    text: Option<&str>,
    failed: bool,
    source: Option<(&Document, &Document)>,
) -> AppResult<()> {
    if row.terminal {
        return Ok(());
    }
    let mut body = payload(keys, row).await?;
    let event = db
        .collection::<NyxbotEvent>(EVENTS)
        .find_one(doc! {"_id":&row.event_key})
        .await?;
    let mut text = text.map(str::to_owned);
    if let (Some(event), Some(text)) = (event.as_ref(), text.as_mut())
        && event.relay_message_id.is_none()
        && event.source_media_declared.unwrap_or(0) > 0
    {
        use super::channel_notices::Notice;
        use crate::models::nyxbot_channel::NoticeLanguage;
        let has_notice = [
            NoticeLanguage::English,
            NoticeLanguage::Simplified,
            NoticeLanguage::Traditional,
        ]
        .into_iter()
        .any(|language| text.contains(Notice::MediaUnavailable.text(Some(language))));
        if !has_notice {
            let language = if let Some(delivery) = &event.delivery {
                delivery.notice_language
            } else {
                super::channel_notices::chat_language(db, &row.channel_id, &row.partition).await?
            };
            *text = text.chars().take(MAX_TEXT_CHARS - 512).collect();
            text.push_str("\n\n");
            text.push_str(Notice::MediaUnavailable.text(language));
        }
    }
    if event
        .as_ref()
        .is_some_and(|event| event.relay_message_id.is_some())
    {
        body.finish_text(text.as_deref(), failed);
    } else {
        body.finish(text.as_deref(), failed);
    }
    // No upsert: a concurrent purge always wins. All frames and the snapshot
    // become visible atomically, before any network byte is exposed.
    let mut terminal = doc! {"terminal": true};
    if event.as_ref().is_some_and(|e| e.turn_id.is_some()) && body.has_output() {
        terminal.insert("answer_delivery", "prepared");
        if let Some(accepted) = event.as_ref().and_then(|e| e.accepted_answer.as_ref())
            && accepted.answer.response_id == row.response_id
        {
            body.mark_primary(&accepted.answer)?;
        }
    }
    let update = storage::revision_update(keys, row, &body, terminal).await?;
    let context = (db, row, &update, source);
    let changed = super::transaction_service::run_db_only(db, &context, |session, (db, row, update, source)| {
        Box::pin(async move {
            if let Some((event, message)) = source {
                for (collection, saved, fields) in [
                    (EVENTS, event, &["_id","user_id","channel_id","partition","conversation_id","turn_id","relay_message_id","delivery"][..]),
                    (crate::models::assistant_message::COLLECTION_NAME, message, &["_id","user_id","conversation_id","turn_id","role","text","status","error_code","error_detail"][..]),
                ] {
                    let filter = pinned_source_filter(saved, fields)?;
                    if db.collection::<Document>(collection).update_one(filter,doc!{"$inc":{"response_recovery_fence":1_i64}}).session(&mut *session).await?.matched_count!=1 {
                        return Err(AppError::Conflict("Saved response source changed".into()));
                    }
                }
            }
            db.collection::<GatewayResponse>(RESPONSES).update_one(
                doc!{"_id":&row.id,"terminal":false,"revision":row.revision,"expires_at":{"$gt":bson::DateTime::now()}},
                (*update).clone(),
            ).session(session).await.map_err(Into::into)
        })
    }).await?;
    if changed.modified_count == 1 {
        super::audit_service::log_async(
            db.clone(),
            Some(row.user_id.clone()),
            "nyxbot_channel_answer_delivery".into(),
            Some(
                json!({"event_id":row.event_key,"conversation_id":row.conversation_id,
                "turn_id":event.as_ref().and_then(|e| e.turn_id.as_deref()),
                "transport":"gateway","outcome":"recovery_ready",
                "reason":"gateway_delivery_receipt_not_available","response_failed":failed}),
            ),
            None,
            None,
            None,
            None,
        );

        db.collection::<Document>(crate::models::nyxbot_channel::COLLECTION_NAME).update_one(
            doc! {"_id":&row.channel_id,"binding_id":&row.binding_id,"transport":"gateway"},
            doc! {"$set":{"gateway_native_delivery":if failed {"response_failed"} else {"response_ready"}}}).await?;
    }
    Ok(())
}

/// The provider successfully returns a notice for a failed relay turn. Only a
/// proven start refusal may tell the caller that nothing was done.
fn relay_failure_reply(
    message: &AssistantMessage,
    org_guest: bool,
    language: Option<crate::models::nyxbot_channel::NoticeLanguage>,
) -> String {
    use super::channel_notices::Notice;

    let code = message.error_code.as_deref();
    let rejected_at_start = message.status == "failed"
        && code == Some("assistant_unavailable")
        && message.upstream_error_code.as_deref() == Some("invalid_request")
        && message
            .turn_metadata
            .as_ref()
            .and_then(|metadata| metadata.failure_reason.as_ref())
            .is_none_or(|reason| reason.source == "nyxagent")
        && message.error_detail.as_ref().is_some_and(|detail| {
            detail.turn_id == message.turn_id
                && detail.stage == "upstream_response"
                && detail.http_status == Some(400)
                && detail.attempts == Some(1)
                && detail.continuations == 0
                && detail.upstream_request_id.is_none()
                && detail.response_id.is_none()
        });
    if (rejected_at_start || code == Some("guest_model_route_required"))
        && message.activity_count == Some(0)
        && message.activities.is_empty()
        && message.activity_total == 0
        && message.text.trim().is_empty()
        && !message
            .turn_metadata
            .as_ref()
            .and_then(|m| m.work.as_ref())
            .is_some_and(|work| work.business_system_success)
    {
        if rejected_at_start {
            return Notice::NoTools.text(language).into();
        }
        let reason = message
            .turn_metadata
            .as_ref()
            .and_then(|m| m.failure_reason.as_ref())
            .and_then(|r| r.model_route.as_ref())
            .map(|route| route.reason.as_str());
        let notice = if org_guest {
            Notice::GuestModelRouteNoTools
        } else if reason.is_some_and(super::assistant_guest_model_setup::failure_code) {
            Notice::GuestSetupNoTools
        } else {
            Notice::NoTools
        };
        return notice.text(language).into();
    }

    let notice = if org_guest
        && matches!(
            code,
            Some(
                "capacity_exceeded"
                    | "session_busy"
                    | "queue_timeout"
                    | "guest_model_route_required"
            )
        ) {
        Notice::org_guest_failure(code)
    } else {
        Notice::OutcomeUnknown
    }
    .text(language);
    if org_guest || message.text.trim().is_empty() {
        notice.into()
    } else {
        format!("{}\n\n{notice}", message.text)
    }
}

/// Called by snapshots/replay and the existing delivery sweep. Transcript is
/// authoritative across process restarts; no in-memory receiver is required.
fn pinned_source_filter(saved: &Document, fields: &[&str]) -> AppResult<Document> {
    Ok(
        doc! {"_id":saved.get_str("_id").map_err(|_|unavailable())?,"$expr":{"$and":fields.iter().map(|field| {
            doc!{"$eq":[{"$ifNull":[format!("${field}"),bson::Bson::Null]}, {"$literal":saved.get(*field).cloned().unwrap_or(bson::Bson::Null)}]}
        }).collect::<Vec<_>>()}},
    )
}

pub async fn refresh<F, Fut>(
    db: &Database,
    keys: &EncryptionKeys,
    row: &GatewayResponse,
    relay_images: F,
) -> AppResult<()>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = String>,
{
    if row.terminal {
        return Ok(());
    }
    db.collection::<GatewayResponse>(RESPONSES)
        .update_one(
            doc! {"_id":&row.id},
            doc! {"$set":{"checked_at":bson::DateTime::now()}},
        )
        .await?;
    // Pin the BSON actually read. Re-serializing typed models can add defaults
    // or reorder nested documents, which would reject an unchanged legacy row.
    let Some(event_source) = db
        .collection::<Document>(EVENTS)
        .find_one(doc! {"_id":&row.event_key,"user_id":&row.user_id})
        .await?
    else {
        return finish(db, keys, row, None, true).await;
    };
    let event: NyxbotEvent =
        bson::from_document(event_source.clone()).map_err(|_| unavailable())?;
    if let (Some(conversation), Some(turn)) = (&event.conversation_id, &event.turn_id) {
        use crate::models::assistant_message::COLLECTION_NAME as MESSAGES;
        if let Some(message_source) = db.collection::<Document>(MESSAGES).find_one(doc! {"user_id":super::org_channel_service::event_actor(&event),
            "conversation_id":conversation,"turn_id":turn,"role":"assistant", "status":{"$in":["completed","failed","cancelled","interrupted"]}}).await? {
            let message: AssistantMessage = bson::from_document(message_source.clone()).map_err(|_| unavailable())?;
            let org_guest = event.delivery.as_ref().and_then(|d| d.origin.org_execution.as_ref()).is_some_and(|e| e.guest);
            let language = event.delivery.as_ref().and_then(|d| d.notice_language);
            let (mut text, failed) = if message.status == "completed" {
                (message.text, false)
            } else if message.error_code.as_deref() == Some("channel_retry_attachment_unavailable") && !org_guest {
                (super::channel_notices::Notice::RetryAttachmentUnavailable.text(language).into(), false)
            } else if message.error_code.as_deref() == Some("capacity_exceeded") && !org_guest {
                let notice = super::channel_notices::capacity(language,message.error_detail.as_ref().and_then(|d| d.capacity_wait_ms));
                let text = if message.text.trim().is_empty() { notice } else { format!("{}\n\n{notice}", message.text.trim()) };
                (text, false)
            } else if message.error_code.as_deref() == Some("assistant_start_unavailable") && (!org_guest || event.relay_message_id.is_some()) {
                (super::channel_notices::Notice::DependencyUnavailable.text(language).into(), false)
            } else if event.relay_message_id.is_some() {
                (relay_failure_reply(&message, org_guest, language), false)
            } else if org_guest {
                (super::channel_notices::Notice::org_guest_failure(message.error_code.as_deref()).text(language).into(), false)
            } else {
                (message.text, true)
            };
            let images=super::assistant_nyxagent::turn_tool_attachments(db,super::org_channel_service::event_actor(&event),conversation,turn).await?;
            if event.relay_message_id.is_none() && images.iter().any(super::assistant_nyxagent::chat_tool_image) {
                text = text.chars().take(MAX_TEXT_CHARS - 512).collect();
                text.push_str("\n\n");
                text.push_str(super::channel_notices::Notice::ImagesUnavailable.text(language));
            }
            if event.relay_message_id.is_some() && images.iter().any(super::assistant_nyxagent::chat_tool_image) {
                // The HTTP/delivery layer supplies the existing relay image
                // ledger. Persist its result with the terminal frames so GET
                // replay cannot change the answer or repeat uncertain sends.
                text = relay_images(text).await;
            }
            finish_bound(db,keys,row,Some(&text),failed,Some((&event_source,&message_source))).await?;
        } else {
            let mut body=payload(keys,row).await?;
            if body.progress() {
                let update = storage::revision_update(keys, row, &body, Document::new()).await?;
                db.collection::<GatewayResponse>(RESPONSES)
                    .update_one(doc! {"_id": &row.id, "revision": row.revision, "terminal": false}, update)
                    .await?;
            }
        }
    } else if event.status != "queued"
        && Utc::now() - event.created_at > chrono::Duration::minutes(2)
    {
        // A crash before turn admission must not leave a permanently queued
        // response. Fence any slow admission before publishing a terminal error.
        if db
            .collection::<NyxbotEvent>(EVENTS)
            .update_one(
                doc! {"_id":&event.id,"turn_id":bson::Bson::Null,
                "status":{"$in":["running","resuming"]}},
                doc! {"$set":{"status":"refused"}},
            )
            .await?
            .matched_count
            == 1
            || event.status == "refused"
        {
            finish(db, keys, row, None, true).await?;
        }
    }
    Ok(())
}

pub async fn observe_answer_output(
    db: &Database,
    row: &GatewayResponse,
    body: &Payload,
) -> AppResult<()> {
    if let Some(frame) = body
        .frames
        .iter()
        .find(|f| f["item"]["cmaeg_delivery"] == "primary_v1")
    {
        let item = frame["item"]["id"].as_str().ok_or_else(unavailable)?;
        primary::schedule(db, &row.event_key, &row.response_id, item).await?;
    }
    if row.answer_delivery.as_deref() == Some("prepared") && body.has_output() {
        db.collection::<Document>(RESPONSES)
            .update_one(
                doc! {"_id":&row.id,"answer_delivery":"prepared"},
                doc! {"$set":{"answer_delivery":"unconfirmed"}},
            )
            .await?;
    }
    Ok(())
}

pub fn suppress_output(body: &mut Payload) {
    body.snapshot["output"] = json!([]);
    body.snapshot["status"] = json!("completed");
    body.snapshot
        .as_object_mut()
        .expect("snapshot")
        .remove("error");
    body.frames.retain(|frame| {
        matches!(
            frame["type"].as_str(),
            Some(
                "response.created"
                    | "response.in_progress"
                    | "response.completed"
                    | "response.failed"
            )
        )
    });
    for (sequence, frame) in body.frames.iter_mut().enumerate() {
        frame["sequence_number"] = json!(sequence);
    }
    if let Some(last) = body.frames.last_mut() {
        last["type"] = json!("response.completed");
        last["response"] = body.snapshot.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn relay_invalid_request_requires_a_proven_start_refusal() {
        use crate::models::nyxbot_channel::NoticeLanguage;
        use crate::services::channel_notices::Notice;
        let message: AssistantMessage = bson::from_document(doc! {
            "_id":"reply","user_id":"owner","conversation_id":"chat","seq":2_i64,
            "turn_id":"turn","role":"assistant","status":"failed","text":"",
            "created_at":bson::DateTime::now(),"activity_count":0_i64,
            "error_code":"assistant_unavailable","upstream_error_code":"invalid_request",
            "error_detail":{"turn_id":"turn","occurred_at":bson::DateTime::now(),
                "stage":"upstream_response","http_status":400,"attempts":1,"continuations":0}
        })
        .unwrap();
        for language in [None, Some(NoticeLanguage::Simplified)] {
            assert_eq!(
                relay_failure_reply(&message, false, language),
                Notice::NoTools.text(language)
            );
        }
        for case in [
            "legacy",
            "activity",
            "partial",
            "stream",
            "response",
            "request",
            "source",
            "retry",
            "continuation",
            "unknown",
        ] {
            let mut uncertain = message.clone();
            let detail = uncertain.error_detail.as_mut().unwrap();
            match case {
                "legacy" => uncertain.activity_count = None,
                "activity" => uncertain.activity_total = 1,
                "partial" => uncertain.text = "partial".into(),
                "stream" => detail.stage = "stream".into(),
                "response" => detail.response_id = Some("resp_1".into()),
                "request" => detail.upstream_request_id = Some("req_1".into()),
                "source" => {
                    use crate::models::assistant_message::TurnFailureReason;
                    uncertain
                        .turn_metadata
                        .get_or_insert_default()
                        .failure_reason = Some(Box::new(TurnFailureReason::new(
                        "nyxid",
                        "model_proxy",
                        "invalid_request",
                        Some(400),
                    )));
                }
                "retry" => detail.attempts = Some(2),
                "continuation" => detail.continuations = 1,
                "unknown" => uncertain.error_code = Some("outcome_unknown".into()),
                _ => unreachable!(),
            }
            assert!(
                relay_failure_reply(&uncertain, false, None)
                    .ends_with(Notice::OutcomeUnknown.text(None)),
                "{case}"
            );
        }
    }

    #[test]
    fn replay_frames_are_contiguous_and_bind_exact_command_identity() {
        for text in [None, Some("Refused"), Some("Completed answer")] {
            let metadata=metadata(&json!({"cmaeg.channel":"abc","cmaeg.event":"discord:100:500","cmaeg.partition":"def","cmaeg.actor":"7"})).unwrap();
            let mut p = Payload::new("resp_1", "nyxbot_stable", metadata.clone());
            assert_eq!(p.frames[0]["response"]["status"], "queued");
            p.finish(text, false);
            for (seq, frame) in p.frames.iter().enumerate() {
                assert_eq!(frame["sequence_number"], seq);
                if let Some(response) = frame.get("response") {
                    assert_eq!(response["conversation"]["id"], "nyxbot_stable");
                    assert_eq!(response["metadata"], json!(metadata));
                    assert_eq!(response["id"], "resp_1");
                }
            }
            assert_eq!(p.frames.last().unwrap()["response"], p.snapshot);
            assert_eq!(p.snapshot["status"], "completed");
        }
    }
    #[test]
    fn command_metadata_never_echoes_event_capabilities_or_credentials() {
        for extra in ["cmaeg.event_ref", "agent_key", "token"] {
            let mut value = json!({"cmaeg.channel":"a","cmaeg.event":"b","cmaeg.partition":"c","cmaeg.actor":"d"});
            value[extra] = json!("secret");
            assert!(metadata(&value).is_err());
        }
    }
    #[test]
    fn terminal_frame_and_output_are_bounded() {
        let mut p = Payload::new("resp_1", "nyxbot_1", BTreeMap::new());
        p.finish(Some(&"😀".repeat(1_000_000)), true);
        assert!(serde_json::to_vec(&p).unwrap().len() < MAX_PAYLOAD_BYTES);
        assert_eq!(p.snapshot["status"], "failed");
    }
    #[test]
    fn relay_recovery_preserves_a_long_multipart_answer() {
        let text = "完整回复".repeat(20_000);
        let mut payload = Payload::new("resp_long", "nyxbot_1", BTreeMap::new());
        payload.finish_text(Some(&text), false);
        assert_eq!(payload.snapshot["output"][0]["content"][0]["text"], text);
        assert!(serde_json::to_vec(&payload).unwrap().len() < MAX_PAYLOAD_BYTES);
    }
}

#[cfg(test)]
mod source_binding_tests {
    use super::*;

    #[tokio::test]
    async fn rendered_gateway_answer_refuses_deleted_rebound_or_modified_source_at_terminal_commit()
    {
        let db = crate::test_utils::connect_transaction_test_database("gateway_saved_source_fence")
            .await;
        let keys = crate::test_utils::test_encryption_keys();
        let now = Utc::now();
        let event:NyxbotEvent=bson::from_document(doc!{"_id":"event","channel_id":"channel","user_id":"owner","partition":"partition","event_id":"original","status":"completed","conversation_id":"chat","turn_id":"turn","relay_message_id":"relay","created_at":bson::DateTime::from_chrono(now),"expires_at":bson::DateTime::from_chrono(now+chrono::Duration::hours(1))}).unwrap();
        let message:AssistantMessage=bson::from_document(doc!{"_id":"reply","user_id":"owner","conversation_id":"chat","turn_id":"turn","seq":1_i64,"role":"assistant","text":"Original rendered answer","status":"completed","created_at":bson::DateTime::from_chrono(now)}).unwrap();
        let mut row = GatewayResponse {
            id: "response".into(),
            response_id: "resp_test".into(),
            user_id: "owner".into(),
            channel_id: "channel".into(),
            binding_id: "binding".into(),
            partition: "partition".into(),
            event_key: "event".into(),
            request_hash: "hash".into(),
            conversation_id: Some("chat".into()),
            terminal: false,
            answer_delivery: None,
            revision: 1,
            payload_ciphertext: vec![],
            payload_context_version: None,
            created_at: now,
            expires_at: now + chrono::Duration::hours(1),
        };
        let body = Payload::new(
            &row.response_id,
            &conversation_identity(&row.channel_id, &row.binding_id, &row.partition),
            BTreeMap::new(),
        );
        storage::install(&keys, &mut row, &body).await.unwrap();
        for scenario in [
            "deleted",
            "rebound",
            "message_changed",
            "healthy",
            "legacy_defaults",
        ] {
            db.collection::<Document>(EVENTS)
                .delete_many(doc! {})
                .await
                .unwrap();
            db.collection::<Document>(crate::models::assistant_message::COLLECTION_NAME)
                .delete_many(doc! {})
                .await
                .unwrap();
            db.collection::<Document>(RESPONSES)
                .delete_many(doc! {})
                .await
                .unwrap();
            let event_source = bson::to_document(&event).unwrap();
            let mut message_source = bson::to_document(&message).unwrap();
            if scenario == "legacy_defaults" {
                message_source.insert(
                    "error_detail",
                    doc! {
                        "turn_id":"turn","occurred_at":bson::DateTime::from_chrono(now),
                        "continuations":0,"stage":"permit"
                    },
                );
                let typed: AssistantMessage = bson::from_document(message_source.clone()).unwrap();
                assert_ne!(
                    message_source.get("error_detail"),
                    bson::to_document(&typed).unwrap().get("error_detail"),
                    "the fixture must differ from a typed round trip"
                );
            }
            db.collection::<Document>(EVENTS)
                .insert_one(&event_source)
                .await
                .unwrap();
            db.collection::<Document>(crate::models::assistant_message::COLLECTION_NAME)
                .insert_one(&message_source)
                .await
                .unwrap();
            db.collection::<GatewayResponse>(RESPONSES)
                .insert_one(&row)
                .await
                .unwrap();
            match scenario {
                "deleted" => {
                    db.collection::<Document>(EVENTS)
                        .delete_one(doc! {"_id":"event"})
                        .await
                        .unwrap();
                }
                "rebound" => {
                    db.collection::<Document>(EVENTS)
                        .update_one(doc! {"_id":"event"}, doc! {"$set":{"turn_id":"successor"}})
                        .await
                        .unwrap();
                }
                "message_changed" => {
                    db.collection::<Document>(crate::models::assistant_message::COLLECTION_NAME)
                        .update_one(
                            doc! {"_id":"reply"},
                            doc! {"$set":{"text":"Replacement private answer"}},
                        )
                        .await
                        .unwrap();
                }
                _ => {}
            }
            let before = db
                .collection::<Document>(RESPONSES)
                .find_one(doc! {"_id":"response"})
                .await
                .unwrap()
                .unwrap();
            let outcome = if scenario == "legacy_defaults" {
                refresh(&db, &keys, &row, std::future::ready).await
            } else {
                finish_bound(
                    &db,
                    &keys,
                    &row,
                    Some(&message.text),
                    false,
                    Some((&event_source, &message_source)),
                )
                .await
            };
            if matches!(scenario, "healthy" | "legacy_defaults") {
                outcome.unwrap();
                let saved = db
                    .collection::<GatewayResponse>(RESPONSES)
                    .find_one(doc! {"_id":"response"})
                    .await
                    .unwrap()
                    .unwrap();
                assert!(saved.terminal);
                let saved = payload(&keys, &saved).await.unwrap();
                assert_eq!(
                    saved.snapshot["output"][0]["content"][0]["text"],
                    message.text
                );
            } else {
                assert!(outcome.is_err(), "{scenario}");
                assert_eq!(
                    db.collection::<Document>(RESPONSES)
                        .find_one(doc! {"_id":"response"})
                        .await
                        .unwrap()
                        .unwrap(),
                    before,
                    "{scenario}"
                );
            }
        }
        crate::test_utils::drop_test_database(&db).await;
    }
}
