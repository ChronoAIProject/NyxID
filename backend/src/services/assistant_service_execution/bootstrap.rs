//! Correlate model generation/compaction refusals with the executing upstream
//! turn. This is server-owned correlation, not a model-only provenance claim.
//! Compaction retains exact action consent; stateless inference has turn consent.
use super::*;

pub async fn begin_model_attempt(
    db: &Database,
    row: &crate::models::assistant_conversation::AssistantConversation,
) -> AppResult<String> {
    let active = row
        .active_turn
        .as_ref()
        .ok_or(AppError::AssistantTurnRequired)?;
    let turn = &active.turn_id;
    let attempt = active.restart_admission.as_ref().map_or_else(
        || uuid::Uuid::new_v4().to_string(),
        |source| source.reply_id.clone(),
    );
    let generation = if active.restart_admission.is_some() {
        uuid::Uuid::new_v4().to_string()
    } else {
        attempt.clone()
    };
    let context = (
        db.clone(),
        row.clone(),
        turn.clone(),
        attempt.clone(),
        generation.clone(),
    );
    crate::services::transaction_service::run_db_only(
        db, &context, |tx, (db, row, turn, attempt, generation)| {
            Box::pin(async move {
                crate::services::erasure_admission::fence_in_session(db, &row.user_id, tx).await?;
                let active = row.active_turn.as_ref().ok_or(AppError::AssistantTurnRequired)?;
                let enrolled = active.restart_admission.is_some();
                let window = active.restart_admission.as_ref().and_then(|source|source.window.as_ref()).map(|window|window.key.as_str());
                if crate::services::execution_permission_dispatch::proposals::retained_turn(row) {
                    crate::services::assistant_turn_restart::fence_recovery_in_session(db, tx, row, window).await?;
                }
                let filter = if enrolled {
                    crate::services::assistant_nyxagent::WorkerFence::matching(row, doc! {
                        "credential_api_key_id": &row.credential_api_key_id,
                        "active_turn.stop_requested": false,
                    })?
                } else {
                    doc! {"_id": &row.id, "user_id": &row.user_id,
                        "credential_api_key_id": &row.credential_api_key_id, "active_turn.turn_id": turn}
                };
                let live = db.collection::<Document>(crate::models::assistant_conversation::COLLECTION_NAME)
                    .update_one(filter, doc! {"$inc": {"model_attempt_fence": 1_i64}}).session(&mut *tx).await?;
                if live.matched_count != 1 {return Err(AppError::AssistantTurnRequired);}
                let authority = crate::services::execution_permission_dispatch::proposals::checkpoint_identity(row, active)?;
                let mut marker = doc! {
                    "kind": "model_attempt", "user_id": &row.user_id, "active": true,
                    "conversation_id": &row.id, "api_key_id": &row.credential_api_key_id,
                    "turn_id": turn, "key_version": row.credential_version_floor(),
                    "generation": generation, "authority": authority, "window_key": window,
                    "expires_at": bson::DateTime::from_chrono(Utc::now() + Duration::minutes(35)),
                };
                let markers = db.collection::<Document>(COLLECTION);
                if enrolled {
                    let claim = active.execution_attempt.as_ref().ok_or(AppError::AssistantTurnRequired)?;
                    marker.insert("claim_id", &claim.claim_id);
                    markers.update_one(doc! {
                        "_id": attempt, "user_id": &row.user_id,
                        "conversation_id": &row.id, "turn_id": turn,
                    }, doc! {"$set": marker, "$unset": {"refused_card_id": ""}})
                        .upsert(true).session(&mut *tx).await?;
                } else {
                    marker.insert("_id", attempt);
                    markers.insert_one(marker).session(&mut *tx).await?;
                }
                Ok(())
            })
        },
    ).await?;
    Ok(generation)
}

pub async fn finish_model_attempt(
    db: &Database,
    attempt: &str,
    row: &crate::models::assistant_conversation::AssistantConversation,
    window_key: Option<&str>,
) -> AppResult<Option<String>> {
    let marker_id = row
        .active_turn
        .as_ref()
        .and_then(|turn| turn.restart_admission.as_ref())
        .map_or(attempt, |source| source.reply_id.as_str());
    let active = row
        .active_turn
        .as_ref()
        .ok_or(AppError::AssistantTurnRequired)?;
    let authority = crate::services::execution_permission_dispatch::proposals::checkpoint_identity(
        row, active,
    )?;
    let mut filter = doc! {"_id":marker_id,"generation":attempt,"user_id":&row.user_id,"conversation_id":&row.id,
    "api_key_id":&row.credential_api_key_id,"turn_id":&active.turn_id,"authority":authority,"window_key":window_key,
    "kind":"model_attempt","active":true,"expires_at":{"$gt":bson::DateTime::now()}};
    if let Some(active) = row
        .active_turn
        .as_ref()
        .filter(|turn| turn.restart_admission.is_some())
    {
        let claim = active
            .execution_attempt
            .as_ref()
            .ok_or(AppError::AssistantTurnRequired)?;
        filter.insert("claim_id", &claim.claim_id);
    }
    let context = (db, row, &filter, window_key);
    let marker = crate::services::transaction_service::run_db_only(
        db,
        &context,
        |tx, (db, row, filter, key)| {
            Box::pin(async move {
                if crate::services::execution_permission_dispatch::proposals::retained_turn(row) {
                    crate::services::assistant_turn_restart::fence_recovery_in_session(
                        db, tx, row, *key,
                    )
                    .await?;
                } else {
                    let mut live =
                        crate::services::assistant_nyxagent::WorkerFence::matching(row, doc! {})?;
                    match key {
                        Some(key) => {
                            live.insert("active_turn.restart_admission.window.key", *key);
                        }
                        None => {
                            live.insert("active_turn.restart_admission.window", bson::Bson::Null);
                        }
                    }
                    if db
                        .collection::<Document>(
                            crate::models::assistant_conversation::COLLECTION_NAME,
                        )
                        .find_one(live)
                        .session(&mut *tx)
                        .await?
                        .is_none()
                    {
                        return Ok(None);
                    }
                }
                db.collection::<Document>(COLLECTION)
                    .find_one_and_update((*filter).clone(), doc! {"$set":{"active":false}})
                    .session(&mut *tx)
                    .await
                    .map_err(Into::into)
            })
        },
    )
    .await?;
    let Some(marker) = marker else {
        return Ok(None);
    };
    let live = acks::chat_for_key_version(
        db,
        marker
            .get_str("user_id")
            .map_err(|_| AppError::AssistantTurnRequired)?,
        Some(
            marker
                .get_str("api_key_id")
                .map_err(|_| AppError::AssistantTurnRequired)?,
        ),
        marker.get_i64("key_version").unwrap_or_default(),
        None,
    )
    .await?;
    if live.as_ref().is_none_or(|chat| {
        !chat.turn_live
            || chat.turn_stopped
            || chat.turn_id.as_deref() != marker.get_str("turn_id").ok()
    }) {
        return Ok(None);
    }
    let Ok(card_id) = marker.get_str("refused_card_id") else {
        return Ok(None);
    };
    let card = db.collection::<Document>("assistant_acknowledgements").find_one(doc! {
        "_id":card_id,"user_id":marker.get_str("user_id").ok(),
        "conversation_id":marker.get_str("conversation_id").ok(),"api_key_id":marker.get_str("api_key_id").ok(),
        "$or":[
            {"creation_turn_id":marker.get_str("turn_id").ok()},
            {"creation_turn_id":null,"requested_turn_id":marker.get_str("turn_id").ok()},
        ],"tool_name":"nyxid.service_execution",
        "status":"pending","expires_at":{"$gt":bson::DateTime::now()},
    }).await?;
    Ok(card.map(|card| {
        card.get_str("summary")
            .unwrap_or("use the organization connection for this turn")
            .to_owned()
    }))
}

pub(crate) async fn model_attempt_for_recovery(
    db: &Database,
    row: &crate::models::assistant_conversation::AssistantConversation,
    key: &str,
) -> AppResult<Option<String>> {
    let active = row
        .active_turn
        .as_ref()
        .ok_or(AppError::AssistantTurnRequired)?;
    active
        .restart_admission
        .as_ref()
        .ok_or(AppError::AssistantTurnRequired)?;
    let context = (db, row, key);
    crate::services::transaction_service::run_db_only(db, &context, |tx, (db, row, key)| {
        Box::pin(async move {
            if crate::services::execution_permission_dispatch::proposals::retained_turn(row) {
                crate::services::assistant_turn_restart::fence_recovery_in_session(
                    db,
                    tx,
                    row,
                    Some(key),
                )
                .await?;
            } else {
                let filter = crate::services::assistant_nyxagent::WorkerFence::matching(
                    row,
                    doc! {"active_turn.restart_admission.window.key":*key},
                )?;
                if db
                    .collection::<Document>(crate::models::assistant_conversation::COLLECTION_NAME)
                    .find_one(filter)
                    .session(&mut *tx)
                    .await?
                    .is_none()
                {
                    return Err(AppError::AssistantTurnRequired);
                }
            }
            bind_live_model_marker(db, tx, row, row, key).await
        })
    })
    .await
}

/// Follow only an authorized transaction's actual request-key transition.
pub(crate) async fn bind_model_window_in_session(
    db: &Database,
    tx: &mut mongodb::ClientSession,
    row: &crate::models::assistant_conversation::AssistantConversation,
    predecessor: &str,
    next: Option<&str>,
) -> AppResult<()> {
    let Some(active) = &row.active_turn else {
        return Err(AppError::AssistantTurnRequired);
    };
    let Some(source) = &active.restart_admission else {
        return Ok(());
    };
    let claim = active
        .execution_attempt
        .as_ref()
        .ok_or(AppError::AssistantTurnRequired)?;
    db.collection::<Document>(COLLECTION)
        .update_one(
            doc! {
                "_id": &source.reply_id, "user_id": &row.user_id, "conversation_id": &row.id,
                "turn_id": &active.turn_id, "kind": "model_attempt", "active": true,
                "claim_id": &claim.claim_id, "window_key": predecessor,
            },
            doc! {"$set": {"window_key": next}},
        )
        .session(tx)
        .await?;
    Ok(())
}

/// Only an authorized offer or exact successor claim transfers a live marker.
/// Consumed markers stay consumed even when their reply has not settled yet.
pub(crate) async fn transfer_model_attempt_in_session(
    db: &Database,
    tx: &mut mongodb::ClientSession,
    previous: &crate::models::assistant_conversation::AssistantConversation,
    current: &crate::models::assistant_conversation::AssistantConversation,
) -> AppResult<()> {
    let Some(key) = previous
        .active_turn
        .as_ref()
        .and_then(|turn| turn.restart_admission.as_ref())
        .and_then(|source| source.window.as_ref())
        .map(|window| window.key.as_str())
    else {
        return Ok(());
    };
    bind_live_model_marker(db, tx, previous, current, key).await?;
    Ok(())
}

async fn bind_live_model_marker(
    db: &Database,
    tx: &mut mongodb::ClientSession,
    previous: &crate::models::assistant_conversation::AssistantConversation,
    current: &crate::models::assistant_conversation::AssistantConversation,
    key: &str,
) -> AppResult<Option<String>> {
    let active = previous
        .active_turn
        .as_ref()
        .ok_or(AppError::AssistantTurnRequired)?;
    let source = active
        .restart_admission
        .as_ref()
        .ok_or(AppError::AssistantTurnRequired)?;
    let old_claim = active
        .execution_attempt
        .as_ref()
        .ok_or(AppError::AssistantTurnRequired)?;
    let current_turn = current
        .active_turn
        .as_ref()
        .ok_or(AppError::AssistantTurnRequired)?;
    let current_claim = current_turn
        .execution_attempt
        .as_ref()
        .ok_or(AppError::AssistantTurnRequired)?;
    let scope = doc! {"_id":&source.reply_id,"kind":"model_attempt","active":true,
    "user_id":&previous.user_id,"conversation_id":&previous.id,"turn_id":&active.turn_id,
    "api_key_id":&previous.credential_api_key_id,"claim_id":&old_claim.claim_id,
    "expires_at":{"$gt":bson::DateTime::now()}};
    let markers = db.collection::<Document>(COLLECTION);
    let Some(marker) = markers.find_one(scope.clone()).session(&mut *tx).await? else {
        return Ok(None);
    };
    let retained =
        crate::services::execution_permission_dispatch::proposals::retained_turn(previous);
    let authority = crate::services::execution_permission_dispatch::proposals::checkpoint_identity(
        previous, active,
    )?;
    let generation = marker
        .get_str("generation")
        .ok()
        .filter(|generation| !generation.is_empty());
    let legacy = generation.is_none()
        && !retained
        && (1..=3).contains(&source.version)
        && marker
            .get("generation")
            .is_none_or(|value| matches!(value, bson::Bson::Null))
        && marker
            .get("window_key")
            .is_none_or(|value| matches!(value, bson::Bson::Null))
        && marker
            .get("authority")
            .is_none_or(|value| matches!(value, bson::Bson::Null));
    if !legacy
        && (generation.is_none()
            || marker.get_str("window_key").ok() != Some(key)
            || marker.get_str("authority").ok() != authority.as_deref())
    {
        return Ok(None);
    };
    let generation = generation
        .map(str::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let mut filter = scope;
    for field in ["generation", "window_key", "authority"] {
        filter.insert(
            field,
            marker.get(field).cloned().unwrap_or(bson::Bson::Null),
        );
    }
    let current_authority =
        crate::services::execution_permission_dispatch::proposals::checkpoint_identity(
            current,
            current_turn,
        )?;
    let changed = markers
        .update_one(
            filter,
            doc! {"$set":{
                "generation":&generation,"window_key":key,"claim_id":&current_claim.claim_id,
                "authority":current_authority,
            }},
        )
        .session(tx)
        .await?
        .matched_count
        == 1;
    Ok(changed.then_some(generation))
}
