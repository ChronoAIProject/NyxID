//! Recoverable post-turn routing. This record contains no model/replay input,
//! event text, session binding, stream cursor, or credential ciphertext.
use crate::{
    errors::{AppError, AppResult},
    models::{assistant_conversation::AssistantConversation, assistant_message::AssistantMessage},
};
use mongodb::{
    Database,
    bson::{self, Document, doc},
};

#[cfg(test)]
tokio::task_local! { pub(crate) static FAIL_PENDING_SCAN: std::sync::Arc<std::sync::atomic::AtomicBool>; pub(crate) static FAIL_CLAIM_ACK: std::sync::Arc<std::sync::atomic::AtomicBool>; pub(crate) static FAIL_DONE_ACK: std::sync::Arc<std::sync::atomic::AtomicBool>; }

const MESSAGES: &str = crate::models::assistant_message::COLLECTION_NAME;

/// Only the context consumed by the existing post-turn hooks is retained. The
/// in-memory snapshot is reconstructed for those hooks; it is never execution
/// authority and cannot restore a model request or checkpoint.
pub(crate) fn context(row: &AssistantConversation) -> AppResult<Document> {
    let encoded = bson::to_document(row)
        .map_err(|_| AppError::Internal("Post-turn scope unavailable".into()))?;
    let mut scope = doc! {};
    for field in [
        "_id",
        "user_id",
        "credential_api_key_id",
        "model",
        "role",
        "agent_id",
        "agent_owner_id",
        "org_use_revision",
        "eligibility_revision",
        "shared_agent_thread",
        "guest_turn",
        "guest_model_setup",
        "collaboration",
        "group_id",
        "group_request_id",
        "group_seen_seq",
        "automation_thread",
        "channel",
        "reply_channel",
        "reply_channel_meta_grant",
        "deliver_also",
        "platform_thread",
        "invocation_controlled",
        "credential_invocation_id",
        "voice_parent_conversation_id",
        "created_at",
        "updated_at",
        "message_count",
    ] {
        if let Some(value) = encoded.get(field) {
            scope.insert(field, value.clone());
        }
    }
    scope.insert("title", "");
    scope.insert("nyxagent_session_id", bson::Bson::Null);
    scope.insert("nyxagent_last_response_id", bson::Bson::Null);
    let turn = encoded
        .get_document("active_turn")
        .map_err(|_| AppError::AssistantTurnRequired)?;
    let mut routing = doc! {};
    for field in [
        "turn_id",
        "started_at",
        "origin",
        "channel_event_id",
        "execution_task",
        "invocation_id",
        "trigger_run_id",
        "trigger_continuation",
        "automation_work",
        "report_to",
        "with_nyxbot",
        "group_reply_in_settlement",
        "delegated_images",
        "asked_from",
        "also_deliver",
        "channel_context",
        "platform_origin",
        "platform_reply",
        "channel_adapter_origin",
        "execution_attempt",
        "question_key",
        "initiating_message_seq",
        "stop_requested",
    ] {
        if let Some(value) = turn.get(field) {
            routing.insert(field, value.clone());
        }
    }
    if let Ok(source) = turn.get_document("restart_admission") {
        let mut source = source.clone();
        for field in ["window", "reattach", "capacity", "generation"] {
            source.remove(field);
        }
        routing.insert("restart_admission", source);
    }
    let events: Vec<_> = turn
        .get_array("events")
        .into_iter()
        .flatten()
        .filter_map(|event| event.as_document())
        .map(|event| {
            let mut source = doc! {"text":""};
            for field in ["id", "kind", "created_at", "reply_to", "source_event_ids"] {
                if let Some(value) = event.get(field) {
                    source.insert(field, value.clone());
                }
            }
            source
        })
        .collect();
    routing.insert("events", events);
    scope.insert("active_turn", routing);
    // Validate the view now, while settlement can still roll back atomically.
    bson::from_document::<AssistantConversation>(scope.clone())
        .map_err(|_| AppError::Internal("Post-turn scope invalid".into()))?;
    Ok(scope)
}

pub(crate) fn canonical_error(
    message: &AssistantMessage,
) -> Option<super::assistant_nyxagent::TurnError> {
    let mut error = super::assistant_nyxagent::TurnError::new(message.error_code.as_deref()?);
    error.upstream_code = message
        .upstream_error_code
        .as_deref()
        .and_then(|code| super::assistant_nyxagent::TurnError::new(code).upstream_code);
    if let Some(detail) = &message.error_detail {
        error.stage = detail.stage.clone();
        error.http_status = detail.http_status;
        error.upstream_request_id = detail
            .upstream_request_id
            .clone()
            .map(String::into_boxed_str);
        error.response_id = detail.response_id.clone().map(String::into_boxed_str);
    }
    error.metadata = message.turn_metadata.clone().map(Box::new);
    Some(error)
}

pub(crate) struct Pending {
    pub row: AssistantConversation,
    pub message: AssistantMessage,
    id: String,
    claim: String,
}

/// One claim token is reused on every retry of this physical invocation. A
/// lost acknowledgement before invoking the hook leaves durable pending work;
/// another worker can recover it after the bounded lease. The message/proof is
/// the stable logical operation, independent of channel transport delivery.
pub(crate) async fn claim(
    db: &Database,
    owner: &str,
    conversation: &str,
    turn: &str,
) -> AppResult<Option<Pending>> {
    let claim = uuid::Uuid::new_v4().to_string();
    let filter = doc! {"user_id":owner,"conversation_id":conversation,"turn_id":turn,
    "retained_completion.handoff.version":1,"retained_completion.handoff.done":{"$ne":true},
    "$or":[{"retained_completion.handoff.available_at":{"$lte":bson::DateTime::now(),"$type":"date"}},
        {"retained_completion.handoff.claim":&claim}],
    "$expr":{"$or":[{"$eq":["$retained_completion.handoff.claim",&claim]},
        {"$lte":["$retained_completion.handoff.available_at","$$NOW"]}]}};
    let mut saved = None;
    let mut last_error = None;
    for _ in 0..3 {
        let result: AppResult<Option<Document>> = db
            .collection::<Document>(MESSAGES)
            .find_one_and_update(
                filter.clone(),
                vec![doc! {"$set":{
                    "retained_completion.handoff.claim":{"$literal":&claim},
                    "retained_completion.handoff.lease_until":{"$add":["$$NOW",60_000]},
                    "retained_completion.handoff.available_at":{"$add":["$$NOW",60_000]},
                }}],
            )
            .return_document(mongodb::options::ReturnDocument::After)
            .write_concern(mongodb::options::WriteConcern::majority())
            .await
            .map_err(Into::into);
        #[cfg(test)]
        let result = if result.as_ref().is_ok_and(|row| row.is_some())
            && FAIL_CLAIM_ACK
                .try_with(|flag| flag.swap(false, std::sync::atomic::Ordering::SeqCst))
                .unwrap_or(false)
        {
            Err(AppError::Internal(
                "Injected committed claim acknowledgement loss".into(),
            ))
        } else {
            result
        };
        match result {
            Ok(row) => {
                saved = row;
                break;
            }
            Err(error) => {
                if let Some(row) = db.collection::<Document>(MESSAGES).find_one(doc! {"user_id":owner,"conversation_id":conversation,"turn_id":turn,"retained_completion.handoff.claim":&claim,"retained_completion.handoff.done":{"$ne":true}}).await? {saved=Some(row);break;}
                last_error = Some(error);
            }
        }
    }
    let Some(saved) = saved else {
        return match last_error {
            Some(error) => Err(error),
            None => Ok(None),
        };
    };
    let id = saved
        .get_str("_id")
        .map_err(|_| AppError::AssistantTurnRequired)?
        .to_owned();
    let scope = saved
        .get_document("retained_completion")
        .and_then(|completion| completion.get_document("handoff"))
        .and_then(|handoff| handoff.get_document("context"))
        .map_err(|_| AppError::AssistantTurnRequired)?
        .clone();
    let row = bson::from_document(scope)
        .map_err(|_| AppError::Internal("Post-turn scope unreadable".into()))?;
    let message = bson::from_document(saved)
        .map_err(|_| AppError::Internal("Post-turn receipt unreadable".into()))?;
    Ok(Some(Pending {
        row,
        message,
        id,
        claim,
    }))
}

/// Renew immediately before invoking a hook and during every awaited hook.
/// An expired/replaced claimant cannot resume invocation or acknowledge it.
pub(crate) async fn renew(db: &Database, pending: &Pending) -> AppResult<bool> {
    Ok(db
        .collection::<Document>(MESSAGES)
        .update_one(
            doc! {
                "_id":&pending.id,"user_id":&pending.row.user_id,
                "retained_completion.handoff.claim":&pending.claim,
                "retained_completion.handoff.done":false,
                "$expr":{"$gt":["$retained_completion.handoff.lease_until","$$NOW"]},
            },
            vec![doc! {"$set":{
                "retained_completion.handoff.lease_until":{"$add":["$$NOW",60_000]},
                "retained_completion.handoff.available_at":{"$add":["$$NOW",60_000]},
            }}],
        )
        .write_concern(mongodb::options::WriteConcern::majority())
        .await?
        .matched_count
        == 1)
}

pub(crate) async fn done(db: &Database, pending: &Pending) -> AppResult<()> {
    let filter = doc! {"_id":&pending.id,"user_id":&pending.row.user_id,
    "retained_completion.handoff.claim":&pending.claim};
    let mut owned = filter.clone();
    owned.insert("retained_completion.handoff.done", false);
    owned.insert(
        "$expr",
        doc! {"$gt":["$retained_completion.handoff.lease_until","$$NOW"]},
    );
    let context = (db, pending, &owned);
    let result: AppResult<_> =
        super::transaction_service::run_db_only(db, &context, |tx, (db, pending, owned)| {
            Box::pin(async move {
                if let Some(turn) = pending.row.active_turn.as_ref()
                    && let Some(invocation) = &turn.invocation_id
                {
                    // A returned hook is not an acknowledgement. The actual
                    // invocation row proves its required durable work.
                    let acknowledged = db
                        .collection::<Document>(crate::models::assistant_invocation::TURNS)
                        .find_one(doc! {
                            "_id": &turn.turn_id, "user_id": &pending.row.user_id,
                            "invocation_id": invocation, "conversation_id": &pending.row.id,
                            "result_message_id": &pending.message.id, "hooks_pending": false,
                            "state": {"$in": ["completed", "failed", "cancelled"]},
                        })
                        .session(&mut *tx)
                        .await?
                        .is_some();
                    if !acknowledged {
                        return Err(AppError::Conflict(
                            "Invocation hooks are not acknowledged".into(),
                        ));
                    }
                }
                db.collection::<Document>(MESSAGES)
                    .update_one(
                        (*owned).clone(),
                        doc! {
                            "$set": {"retained_completion.handoff.done": true},
                            "$unset": {
                                "retained_completion.handoff.context": "",
                                "retained_completion.handoff.lease_until": "",
                                "retained_completion.handoff.available_at": "",
                            },
                        },
                    )
                    .session(tx)
                    .await
                    .map_err(Into::into)
            })
        })
        .await;
    #[cfg(test)]
    let result = if result
        .as_ref()
        .is_ok_and(|result| result.matched_count == 1)
        && FAIL_DONE_ACK
            .try_with(|flag| flag.swap(false, std::sync::atomic::Ordering::SeqCst))
            .unwrap_or(false)
    {
        Err(AppError::Internal(
            "Injected committed hook acknowledgement loss".into(),
        ))
    } else {
        result
    };
    if result
        .as_ref()
        .is_ok_and(|result| result.matched_count == 1)
    {
        return Ok(());
    }
    // A committed acknowledgement is success only for this exact claim. A
    // later claimant's receipt cannot be mistaken for our own lost reply.
    if db
        .collection::<Document>(MESSAGES)
        .find_one(filter)
        .await?
        .is_some_and(|row| {
            row.get_document("retained_completion")
                .and_then(|completion| completion.get_document("handoff"))
                .and_then(|handoff| handoff.get_bool("done"))
                .is_ok_and(|done| done)
        })
    {
        return Ok(());
    }
    match result {
        Err(error) => Err(error),
        Ok(_) => Err(AppError::NotFound("Post-turn claim ended".into())),
    }
}

pub(crate) async fn pending(db: &Database) -> AppResult<Vec<(String, String, String)>> {
    use futures::TryStreamExt;
    #[cfg(test)]
    if FAIL_PENDING_SCAN
        .try_with(|failure| failure.swap(false, std::sync::atomic::Ordering::SeqCst))
        .unwrap_or(false)
    {
        // Actual one-shot Mongo failure, confined to this consumer task.
        db.run_command(doc! {"find":"","filter":{}}).await?;
    }
    let rows: Vec<Document> = db
        .collection::<Document>(MESSAGES)
        .find(
            doc! {"retained_completion.handoff.version":1,"retained_completion.handoff.done":false,"retained_completion.handoff.available_at":{"$lte":bson::DateTime::now(),"$type":"date"}},
        )
        .sort(doc! {"retained_completion.handoff.available_at":1,"_id":1})
        .limit(100)
        .projection(doc! {"user_id":1,"conversation_id":1,"turn_id":1})
        .await?
        .try_collect()
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            Some((
                row.get_str("user_id").ok()?.into(),
                row.get_str("conversation_id").ok()?.into(),
                row.get_str("turn_id").ok()?.into(),
            ))
        })
        .collect())
}

/// The hook future has ended, but its required durable acknowledgement did not.
/// Make only this still-owned claim retryable; never release a successor's lease.
pub(crate) async fn defer(db: &Database, pending: &Pending) -> AppResult<()> {
    db.collection::<Document>(MESSAGES)
        .update_one(
            doc! {
                "_id": &pending.id, "user_id": &pending.row.user_id,
                "retained_completion.handoff.claim": &pending.claim,
                "retained_completion.handoff.done": false,
                "$expr": {"$gt": ["$retained_completion.handoff.lease_until", "$$NOW"]},
            },
            vec![doc! {"$set": {
                "retained_completion.handoff.lease_until": "$$NOW",
                "retained_completion.handoff.available_at": "$$NOW",
            }}],
        )
        .write_concern(mongodb::options::WriteConcern::majority())
        .await?;
    Ok(())
}
