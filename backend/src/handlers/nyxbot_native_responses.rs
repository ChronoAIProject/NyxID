//! Durable provider response protocol for native and negotiated relay sources.
use super::*;
use crate::{
    models::nyxbot_gateway_response::{
        COLLECTION_NAME as RESPONSES, GatewayResponse as StoredResponse,
    },
    services::{
        channel_supplemental_delivery as supplemental_sources,
        coordination_service::{EventDedupClaimResult, EventDedupStore},
        nyxbot_gateway_service::{gateway_call_at_base, side_message_available},
        nyxbot_gateway_source as source, nyxbot_response_recovery as recovery,
    },
};
use axum::extract::Query;
use serde::Deserialize;

pub(super) fn respond(
    state: AppState,
    row: NyxbotChannel,
    headers: HeaderMap,
    request: Value,
    idempotency: &str,
    checked: crate::services::platform_bot_authority::PersonalRouteCheck,
) -> futures::future::BoxFuture<'static, Response> {
    Box::pin(respond_impl(
        state,
        row,
        headers,
        request,
        idempotency.to_owned(),
        checked,
    ))
}

async fn respond_impl(
    state: AppState,
    row: NyxbotChannel,
    headers: HeaderMap,
    request: Value,
    idempotency: String,
    checked: crate::services::platform_bot_authority::PersonalRouteCheck,
) -> Response {
    // CMA retries only this exact refusal as proven pre-admission. A generic
    // 503 is an uncertain submission and must never be used for preparation.
    if row.gateway_native_phase.as_deref() == Some("preparing") {
        return provider_refusal::coded((
            StatusCode::TOO_MANY_REQUESTS,
            [("retry-after", "1")],
            Json(json!({"error":{"type":"invalid_request_error","code":"conversation_not_ready"}})),
        )
            .into_response(), "conversation_not_ready");
    }
    match Box::pin(accept(&state, &row, &request, &idempotency, &checked)).await {
        Ok(stored) => stream(state, row, headers, stored.response_id, None),
        Err(error) => {
            let code = match &error {
                AppError::ValidationError(_) => {
                    crate::services::channel_bot_health::codes::GATEWAY_INTAKE_REFUSED
                }
                error if error.status_code().is_client_error() => "intake_refused",
                _ => "intake_unavailable",
            };
            let _=state.db.collection::<NyxbotChannel>(CHANNELS).update_one(
                doc! {"_id":&row.id,"binding_id":&row.binding_id,"gateway_source":bson::to_bson(&row.gateway_source).unwrap_or(bson::Bson::Null)},
                doc! {"$set":{"gateway_native_delivery":code}}).await;
            provider_refusal::error(error)
        }
    }
}
async fn accept(
    state: &AppState,
    row: &NyxbotChannel,
    request: &Value,
    idempotency: &str,
    checked: &crate::services::platform_bot_authority::PersonalRouteCheck,
) -> AppResult<StoredResponse> {
    if !source::ready(row) {
        return Err(AppError::OAuthAuthorityUnavailable);
    }
    let binding = row
        .binding_id
        .as_deref()
        .ok_or(AppError::OAuthAuthorityUnavailable)?;
    let partition = request["conversation"]
        .as_str()
        .filter(|s| valid_partition(s))
        .ok_or_else(|| AppError::ValidationError("Invalid native conversation".into()))?;
    let response_id = dispatch_identity::native_response(&row.id, binding, idempotency);
    let request_hash = sha256_hex(request.to_string());
    if let Some(stored) = recovery::load(&state.db, row, &response_id).await? {
        if stored.request_hash != request_hash {
            return Err(AppError::Conflict("Response command changed".into()));
        }
        return Ok(stored);
    }
    let context = &request["event_context"];
    let Some(activity_kind) = source::provider_activity(row, context)
        .filter(|_| context["conversation_id"].as_str() == Some(partition))
    else {
        return Err(AppError::ValidationError(
            "Invalid native event context".into(),
        ));
    };
    let activity = &context["activity"];
    if matches!(
        row.gateway_source.as_ref(),
        Some(crate::models::nyxbot_channel::GatewaySource::WhatsApp { .. })
    ) {
        let bot = crate::services::platform_bot_authority::bot_with(
            &state.db,
            &row.channel_bot_id,
            Some(checked),
        )
        .await?;
        let config = crate::services::whatsapp_native::load(&state.db, &bot)
            .await?
            .ok_or_else(|| AppError::Forbidden("native_whatsapp_identity_unavailable".into()))?;
        let account = match activity_kind {
            source::NativeActivity::Message => crate::services::whatsapp_native::verified_account,
            source::NativeActivity::Notification => {
                crate::services::whatsapp_native::verified_source_account
            }
        };
        if account(
            &config,
            &bot,
            row.gateway_channel_id.as_deref().unwrap_or_default(),
            context,
        )
        .is_none()
        {
            return Err(AppError::Forbidden(
                "native_whatsapp_identity_unavailable".into(),
            ));
        }
    }
    let metadata = recovery::metadata(&request["metadata"])?;
    let event_id = activity["event_id"].as_str().unwrap_or_default();
    if !relay_responses::matches_command(&metadata, row, activity, event_id) {
        return Err(AppError::ValidationError(
            "Invalid native command metadata".into(),
        ));
    }
    // Notifications are terminal at admission. They never claim the affected
    // message's dedup key, including when that message is still running.
    let notification = activity_kind == source::NativeActivity::Notification;
    let claim = if notification {
        None
    } else {
        claim_message(state, row, activity).await?
    };
    use crate::services::channel_guest_access::HostedAdmission;
    let guest_admission = if claim.is_some() {
        HostedAdmission::from_selection(checked.guest_mode(&state.db).await)
    } else {
        HostedAdmission::Legacy
    };
    let now = Utc::now();
    let event_key = dispatch_identity::native_event(&response_id);
    let event = NyxbotEvent {
        accepted_answer: if claim.is_some() {
            relay_responses::accepted_answer(state, row, request, &response_id, event_id, now).await
        } else {
            None
        },
        dispatch_identity: Some(dispatch_identity::admission(&row.id, idempotency)),
        trace_request_id: crate::turn_trace::ingress_request_id(),
        id: event_key.clone(),
        channel_id: row.id.clone(),
        user_id: row.user_id.clone(),
        partition: partition.into(),
        event_id: event_id.into(),
        relay_message_id: None,
        custom_binding_id: None,
        event_context_version: event_record::version(&state.encryption_keys),
        event_context_ciphertext: Some(
            event_record::seal(
                &state.encryption_keys,
                &event_key,
                &row.user_id,
                &[event_record::CONTEXT, &row.id],
                &Zeroizing::new(
                    serde_json::to_vec(context).map_err(|_| AppError::OAuthAuthorityUnavailable)?,
                ),
            )
            .await?,
        ),
        status: if notification {
            "silent"
        } else if claim.is_some() {
            "running"
        } else {
            "refused"
        }
        .into(),
        conversation_id: None,
        turn_id: None,
        created_at: now,
        expires_at: now + ChronoDuration::hours(recovery::RETENTION_HOURS),
        media: None,
        source_media_declared: Some(
            activity["kind"]["attachments"]
                .as_array()
                .map_or(0, Vec::len),
        ),
        native_bot_budget_claimed: false,
        retry_request_sha256: Some(request_hash.clone()),
        delivery: None,
        resolved_thread_id: None,
        resolved_conversation_id: None,
    };
    let identity = recovery::conversation_identity(&row.id, binding, partition);
    let mut payload = recovery::Payload::new(&response_id, &identity, metadata);
    if claim.is_none() {
        payload.finish(None, false);
    }
    let mut stored = StoredResponse {
        id: Uuid::new_v4().to_string(),
        response_id,
        user_id: row.user_id.clone(),
        channel_id: row.id.clone(),
        binding_id: binding.into(),
        partition: partition.into(),
        event_key: event_key.clone(),
        request_hash,
        conversation_id: None,
        terminal: claim.is_none(),
        answer_delivery: None,
        revision: 0,
        payload_context_version: None,
        payload_ciphertext: Vec::new(),
        created_at: now,
        expires_at: event.expires_at,
    };
    recovery::storage::install(&state.encryption_keys, &mut stored, &payload).await?;
    let db = state.db.clone();
    let inserted = stored.clone();
    let event = event.clone();
    let tx_row = row.clone();
    let tx_claim = claim.clone();
    let mut session = db.client().start_session().await?;
    let result=session.start_transaction().and_run2(async move |session| {
        let row = &tx_row;
        let result:AppResult<()> = async {
            let discord = matches!(&row.gateway_source, Some(crate::models::nyxbot_channel::GatewaySource::Discord { .. }));
            // Clear intake uncertainty atomically with the existing admission
            // fence, never a genuine delivery error. This adds no DB operation.
            let mut fields = doc! {
                "native_admission_revision":{"$add":[{"$ifNull":["$native_admission_revision",0_i64]},1_i64]}
            };
            if discord {
                let clear = doc! {"$and":[{"$eq":["$delivery_status","unconfirmed"]},
                    {"$eq":["$delivery_error","discord_native_intake_unconfirmed"]}]};
                fields.insert("delivery_status", doc! {"$cond":[&clear,"unknown","$delivery_status"]});
                fields.insert("delivery_error", doc! {"$cond":[&clear,"$$REMOVE","$delivery_error"]});
            }
            if notification {
                fields.insert("gateway_native_delivery","response_ready");
            }
            let admission = vec![doc! {"$set":fields}];
            // Contend with transport changes, binding revocation and erasure.
            let fenced=db.collection::<NyxbotChannel>(CHANNELS).update_one(doc! {"_id":&row.id,"transport":"gateway","status":"active",
                "binding_id":&row.binding_id,"agent_api_key_id":&row.agent_api_key_id,"gateway_native_phase":"ready",
                "gateway_channel_id":&row.gateway_channel_id,"gateway_source":bson::to_bson(&row.gateway_source).map_err(|_|AppError::OAuthAuthorityUnavailable)?,
                "gateway_setup_release_id":bson::Bson::Null,"pending_agent_api_key_id":bson::Bson::Null},
                admission).session(&mut *session).await?;
            if fenced.matched_count!=1 {return Err(AppError::OAuthAuthorityUnavailable);}
            let owner=db.collection::<bson::Document>(crate::models::user::COLLECTION_NAME).update_one(
                doc! {"_id":&row.user_id,"is_active":true,"platform_personal_deleting":{"$ne":true}},
                doc! {"$inc":{"channel_metadata_admission_revision":1_i64}}).session(&mut *session).await?;
            if owner.matched_count!=1 {return Err(AppError::Forbidden("Owner unavailable".into()));}
            let mut bot_filter = doc! {"_id":&row.channel_bot_id,"user_id":bot_owner(row),"is_active":true,"status":{"$ne":"suspended"}};
            if let Some(crate::models::nyxbot_channel::GatewaySource::Discord { bot_id }) = &row.gateway_source {
                bot_filter.extend(doc! {"platform":"discord","platform_bot_id":bot_id,"status":{"$in":["active","pending_webhook"]}});
            }
            // Relay record_inbound already records this per message. Fold the
            // native equivalent into the mandatory bot fence instead of adding
            // another write or throttling the authoritative bot timestamp.
            let mut bot_update = doc! {"$inc":{"native_admission_revision":1_i64}};
            let inbound_source = match &row.gateway_source {
                Some(crate::models::nyxbot_channel::GatewaySource::Discord { .. }) => Some("native_discord_gateway"),
                Some(crate::models::nyxbot_channel::GatewaySource::WhatsApp { .. }) if tx_claim.is_some() => Some("native_whatsapp_gateway"),
                _ => None,
            };
            if let Some(source) = inbound_source {
                bot_update.insert("$set", doc! {"diagnostics.last_inbound_at":bson::DateTime::now(),
                    "diagnostics.last_inbound_source":source});
            }
            let bot=db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME).update_one(
                bot_filter.clone(), bot_update).session(&mut *session).await?;
            if bot.matched_count!=1 {return Err(AppError::Forbidden("Bot unavailable".into()));}
            if discord {
                // Only a first/current-hand-over or >60s-old observation writes
                // the channel evidence. Filter live storage, not the caller's
                // snapshot; concurrent admissions cannot undo newer evidence.
                db.collection::<NyxbotChannel>(CHANNELS).update_one(doc! {
                    "_id":&row.id,"binding_id":&row.binding_id,
                    "$or":[
                        {"gateway_intake.binding_id":{"$ne":&row.binding_id}},
                        {"gateway_intake.last_inbound_at":bson::Bson::Null},
                        {"gateway_intake.last_inbound_at":{"$lt":bson::DateTime::from_chrono(now-ChronoDuration::seconds(60))}},
                        {"$expr":{"$lt":["$gateway_intake.last_inbound_at","$gateway_intake.handed_over_at"]}}
                    ]}, vec![doc! {"$set":{"gateway_intake":{
                        "binding_id":{"$literal":&row.binding_id},
                        "handed_over_at":{"$cond":[{"$eq":["$gateway_intake.binding_id",{"$literal":&row.binding_id}]},
                            {"$ifNull":["$gateway_intake.handed_over_at",bson::Bson::Null]},bson::Bson::Null]},
                        "last_inbound_at":bson::DateTime::from_chrono(now)
                    }}}]).session(&mut *session).await?;
                bot_filter.insert("status", "pending_webhook");
                db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME).update_one(
                    bot_filter, doc! {"$set":{"status":"active","updated_at":bson::DateTime::now(),
                    "diagnostics.last_inbound_at":bson::DateTime::now(),"diagnostics.last_inbound_source":"native_discord_gateway"}})
                    .session(&mut *session).await?;
            }
            let partition=db.collection::<NyxbotThread>(THREADS).update_one(doc! {"channel_id":&row.id,"partition":&inserted.partition},
                doc! {"$inc":{"native_admission_revision":1_i64}}).session(&mut *session).await?;
            if partition.matched_count!=1 {return Err(AppError::NotFound("Conversation not found".into()));}
            if let Some(claim)=&tx_claim {
                let committed=db.collection::<bson::Document>(crate::models::coordination::EVENT_DEDUP_COLLECTION_NAME)
                    .update_one(doc! {"_id":&claim.id,"claim_id":&claim.claim_id,"state":"claimed","$expr":{"$gt":["$expires_at","$$NOW"]}},
                        vec![doc! {"$set":{"state":"committed","updated_at":"$$NOW","expires_at":{"$dateAdd":{"startDate":"$$NOW","unit":"day","amount":30}}}}])
                    .session(&mut *session).await?;
                if committed.matched_count!=1 {return Err(AppError::Conflict("Native admission changed".into()));}
            }
            if guest_admission == HostedAdmission::Legacy {
                db.collection::<NyxbotEvent>(EVENTS).insert_one(&event).session(&mut *session).await?;
            } else {
                let mut stored_event = bson::to_document(&event).map_err(|_| AppError::OAuthAuthorityUnavailable)?;
                stored_event.insert("channel_guest_admission", bson::to_bson(&guest_admission).map_err(|_| AppError::OAuthAuthorityUnavailable)?);
                db.collection::<bson::Document>(EVENTS).insert_one(stored_event).session(&mut *session).await?;
            }
            db.collection::<StoredResponse>(RESPONSES).insert_one(&inserted).session(&mut *session).await?;
            Ok(())
        }.await;
        crate::services::api_key_mutation_service::transaction_result(result)
    }).await.map_err(crate::services::api_key_mutation_service::map_transaction_error);
    if let Err(error) = result {
        if let Some(claim) = &claim {
            let _ = EventDedupStore::release(&state.db, claim).await;
        }
        // An uncertain commit is recovered by the exact command, never executed twice.
        if let Some(saved) = recovery::load(&state.db, row, &stored.response_id).await? {
            if saved.request_hash != stored.request_hash {
                return Err(AppError::Conflict("Response command changed".into()));
            }
            return Ok(saved);
        }
        return Err(error);
    }
    if claim.is_none() {
        return Ok(stored);
    }
    // Acceptance (including frame zero) is durable before platform reads or
    // turn admission. CMA observes it within its 20s submission budget, then
    // drops the POST stream and uses GET recovery. Never tie execution to that
    // observer, or resubmit it from a recovery read after a process restart.
    let task_state = state.clone();
    let task_row = row.clone();
    let task_stored = stored.clone();
    let task_context = context.clone();
    crate::turn_trace::spawn(async move {
        // Keep the provider dispatch future off the Tokio worker stack. It
        // nests channel admission, Mongo transactions and platform history,
        // and native tests exercise it with the CI-sized 1.5 MiB stack.
        if let Err(error) =
            Box::pin(execute(&task_state, &task_row, &task_stored, &task_context)).await
        {
            tracing::warn!(code = error.error_code(), response_id = %task_stored.response_id,
                "Native provider dispatch did not settle; durable recovery retains authority");
        }
    });
    Ok(stored)
}

async fn claim_message(
    state: &AppState,
    row: &NyxbotChannel,
    activity: &Value,
) -> AppResult<Option<crate::services::coordination_service::EventDedupClaim>> {
    // Native IDs are parsed by the selected source's closed validator.
    let (namespace, native_id) = source::message_identity(row, activity)?;
    let scope = serde_json::to_string(&(Some(&row.channel_bot_id), bot_owner(row)))
        .map_err(|_| AppError::OAuthAuthorityUnavailable)?;
    Ok(
        match EventDedupStore::claim(
            &state.db,
            namespace,
            &scope,
            native_id,
            Duration::from_secs(30),
        )
        .await?
        {
            EventDedupClaimResult::Claimed(claim) => Some(claim),
            EventDedupClaimResult::Duplicate => {
                if !EventDedupStore::is_committed(&state.db, namespace, &scope, native_id).await? {
                    return Err(AppError::Conflict(
                        "Native message admission in progress".into(),
                    ));
                }
                None
            }
        },
    )
}

pub(super) fn native_sender(activity: &Value) -> Sender<'_> {
    use crate::models::channel_thread::ThreadSenderKind as Kind;
    Sender {
        source_message: None,
        truncated_original_bytes: None,
        guest_facts: Default::default(),
        guest_mode: None,
        native_discord_activity: None,
        original_kind: Some(match activity["actor"]["kind"].as_str() {
            Some("human") => Kind::Human,
            Some("bot") => Kind::Bot,
            _ => Kind::Unknown,
        }),
        id: activity["actor"]["id"].as_str().unwrap_or_default(),
        display_name: activity["actor"]["display_name"]
            .as_str()
            .filter(|name| !name.trim().is_empty()),
        // Preserve the deployed native-chat behavior. Permission enrollment
        // separately requires the provider's positive human classification.
        kind: Kind::Human,
        media: vec![],
        original_message: true,
        owner_eligible: true,
    }
}

async fn execute(
    state: &AppState,
    row: &NyxbotChannel,
    stored: &StoredResponse,
    context: &Value,
) -> AppResult<()> {
    let activity = &context["activity"];
    let partition = stored.partition.as_str();
    let event_key = stored.event_key.as_str();
    let mut thread_reply = false;
    let mut sender = native_sender(activity);
    if matches!(
        row.gateway_source.as_ref(),
        Some(crate::models::nyxbot_channel::GatewaySource::WhatsApp { .. })
    ) {
        use crate::services::channel_guest_access::{
            AnswerAudience, HostedAdmission, hosted_admission,
        };
        let admission = hosted_admission(&state.db, event_key, &row.id).await?;
        sender.guest_mode = Some(admission);
        if matches!(admission, HostedAdmission::AddOn { .. }) {
            let bot = channel_bot_service::get_bot(&state.db, &row.channel_bot_id).await?;
            let config = crate::services::whatsapp_native::load(&state.db, &bot)
                .await?
                .ok_or_else(|| {
                    AppError::Forbidden("native_whatsapp_identity_unavailable".into())
                })?;
            let account = crate::services::whatsapp_native::verified_account(
                &config,
                &bot,
                row.gateway_channel_id.as_deref().unwrap_or_default(),
                context,
            )
            .ok_or_else(|| AppError::Forbidden("native_whatsapp_identity_unavailable".into()))?;
            sender.guest_facts = crate::services::channel_guest_access::transport::TransportFacts {
                sender_id: Some(account),
                audience: AnswerAudience::Private,
                shared_room_verified: false,
            };
        }
    }
    let text = if row.platform == "whatsapp"
        && crate::services::whatsapp_native::has_unavailable_media(activity)
    {
        let text = activity["kind"]["text"].as_str().unwrap_or_default();
        if text.trim().is_empty() {
            crate::services::whatsapp_native::MEDIA_UNAVAILABLE.to_owned()
        } else {
            format!(
                "{text}\n\n{}",
                crate::services::whatsapp_native::MEDIA_UNAVAILABLE
            )
        }
    } else {
        activity["kind"]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    let result = Box::pin(gateway_inbound(
        state,
        row,
        partition,
        activity,
        context["event_ref"].as_str(),
        &sender,
        &text,
        true,
        event_key,
        &mut thread_reply,
    ))
    .await;
    match result {
        Ok(Inbound::Turn(_)) | Ok(Inbound::Queued) => {}
        Ok(Inbound::Reply(text)) => {
            recovery::finish(
                &state.db,
                &state.encryption_keys,
                stored,
                Some(&text),
                false,
            )
            .await?
        }
        Ok(Inbound::Silent(_)) => {
            recovery::finish(&state.db, &state.encryption_keys, stored, None, false).await?
        }
        Ok(Inbound::Busy) => {
            recovery::finish(
                &state.db,
                &state.encryption_keys,
                stored,
                Some(
                    Notice::NativeBusy.text(
                        crate::services::channel_notices::chat_language(
                            &state.db, &row.id, partition,
                        )
                        .await?,
                    ),
                ),
                false,
            )
            .await?
        }
        Err(_) => {
            // A turn/queue commit may have won despite an uncertain return.
            let event = state
                .db
                .collection::<NyxbotEvent>(EVENTS)
                .find_one(doc! {"_id":&event_key})
                .await?;
            if event.is_some_and(|e| e.turn_id.is_none() && e.status != "queued") {
                recovery::finish(&state.db, &state.encryption_keys, stored, None, true).await?;
            }
        }
    }
    state.db.collection::<NyxbotChannel>(CHANNELS).update_one(doc! {"_id":&row.id,"binding_id":&row.binding_id},
        doc! {"$set":{"delivery_status":"ok","delivery_error":bson::Bson::Null,"delivery_seen_at":bson::DateTime::now()}}).await?;
    Ok(())
}

#[derive(Deserialize)]
pub struct Cursor {
    pub(super) starting_after: Option<String>,
}
fn cursor(value: Option<&str>) -> AppResult<Option<u64>> {
    value
        .map(|s| {
            s.parse::<u64>()
                .ok()
                .filter(|n| *n < u64::MAX && n.to_string() == s)
                .ok_or_else(|| AppError::ValidationError("Invalid replay cursor".into()))
        })
        .transpose()
}
pub async fn snapshot(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    provider_refusal::scope(
        &state.db,
        provider_refusal::Endpoint::ResponseGet,
        snapshot_inner(State(state.clone()), Path(id), headers),
    )
    .await
}
async fn snapshot_inner(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let (row, _) = match provider_channel_classified(&state, &headers, false).await {
        Ok(v) => v,
        Err(failure) => {
            return Box::pin(response_read::closed_response(
                &state,
                failure,
                &id,
                None,
                response_read::Format::Snapshot,
            ))
            .await;
        }
    };
    match response_read::load(&state, &row, &id).await {
        Ok(Some(view)) => {
            return ([("cache-control", "no-store")], Json(view.payload.snapshot)).into_response();
        }
        Ok(None) => {}
        Err(error) => return provider_refusal::error(error),
    }
    let output = match relay_responses::claim_replay(&state, &row, &id).await {
        Ok(output) => output,
        Err(error) => return provider_refusal::error(error),
    };
    match current(&state, &row, &id, !output).await {
        Ok(Some((stored, body, trace, hosted))) => {
            if let Err(error) = recovery::observe_answer_output(&state.db, &stored, &body).await {
                return provider_refusal::error(error);
            }
            if let Some(hosted) = &hosted
                && !late_delivery::hosted_stream_allowed(&state, &stored.event_key, hosted).await
            {
                return problem(StatusCode::NOT_FOUND, "response_not_found");
            }
            if let Some(trace) = trace {
                crate::turn_trace::associate(trace);
            }
            crate::turn_trace::response(trace, crate::turn_trace::Stage::Replay, async {
                Ok(([("cache-control", "no-store")], Json(body.snapshot)).into_response())
            })
            .await
            .unwrap_or_else(provider_refusal::error)
        }
        Ok(None) => problem(StatusCode::NOT_FOUND, "response_not_found"),
        Err(e) => provider_refusal::error(e),
    }
}
pub async fn events(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<Cursor>,
    headers: HeaderMap,
) -> Response {
    provider_refusal::scope(
        &state.db,
        provider_refusal::Endpoint::Events,
        events_inner(State(state.clone()), Path(id), Query(query), headers),
    )
    .await
}
async fn events_inner(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<Cursor>,
    headers: HeaderMap,
) -> Response {
    let (row, _) = match provider_channel_classified(&state, &headers, false).await {
        Ok(v) => v,
        Err(failure) if failure.closed.is_some() => {
            let after = match cursor(query.starting_after.as_deref()) {
                Ok(after) => after,
                Err(error) => return provider_refusal::error(error),
            };
            return Box::pin(response_read::closed_response(
                &state,
                failure,
                &id,
                None,
                response_read::Format::Events(after),
            ))
            .await;
        }
        Err(failure) => return failure.response,
    };
    let after = match cursor(query.starting_after.as_deref()) {
        Ok(v) => v,
        Err(e) => return provider_refusal::error(e),
    };
    match response_read::load(&state, &row, &id).await {
        Ok(Some(view)) if after.is_none_or(|n| n < view.payload.frames.len() as u64) => {
            return response_read::stream(state, row, headers, id, after);
        }
        Ok(Some(_)) => return problem(StatusCode::BAD_REQUEST, "invalid_replay_cursor"),
        Ok(None) => {}
        Err(error) => return provider_refusal::error(error),
    }
    let output = match relay_responses::claim_replay(&state, &row, &id).await {
        Ok(output) => output,
        Err(error) => return provider_refusal::error(error),
    };
    match current(&state, &row, &id, !output).await {
        Ok(Some((_, body, trace, _))) if after.is_none_or(|n| n < body.frames.len() as u64) => {
            if let Some(trace) = trace {
                crate::turn_trace::associate(trace);
            }
            stream(state, row, headers, id, after)
        }
        Ok(Some(_)) => problem(StatusCode::BAD_REQUEST, "invalid_replay_cursor"),
        Ok(None) => problem(StatusCode::NOT_FOUND, "response_not_found"),
        Err(e) => provider_refusal::error(e),
    }
}
async fn current(
    state: &AppState,
    row: &NyxbotChannel,
    id: &str,
    suppress: bool,
) -> AppResult<
    Option<(
        StoredResponse,
        recovery::Payload,
        Option<crate::turn_trace::TurnContext>,
        Option<late_delivery::HostedReply>,
    )>,
> {
    if row.transport != "gateway"
        || row.status != "active"
        || (row.gateway_source.is_some() && !source::ready(row))
    {
        return Ok(None);
    }
    let Some(stored) = recovery::load(&state.db, row, id).await? else {
        return Ok(None);
    };
    let event = state
        .db
        .collection::<NyxbotEvent>(EVENTS)
        .find_one(doc! {"_id":&stored.event_key})
        .await?;
    let hosted = event
        .as_ref()
        .and_then(late_delivery::HostedReply::for_event);
    if stored
        .conversation_id
        .as_deref()
        .is_some_and(crate::services::channel_guest_access::is_hosted_conversation)
        && event.as_ref().is_none_or(|event| {
            event.delivery.is_none() || event.conversation_id != stored.conversation_id
        })
    {
        return Ok(None);
    }
    if let Some(event) = event.as_ref() {
        provider_refusal::partition_known();
        provider_refusal::event(&event.event_id);
    }
    let trace = event
        .as_ref()
        .and_then(|event| event.turn_id.as_deref())
        .and_then(crate::turn_trace::TurnContext::for_turn);
    if let Some(event) = event.as_ref()
        && let (Some(delivery), Some(conversation)) = (&event.delivery, &event.conversation_id)
    {
        let history = engine::get(
            &state.db,
            crate::services::org_channel_service::event_actor(event),
            conversation,
        )
        .await?;
        if late_delivery::eligible(state, event, delivery, &history)
            .await?
            .is_none()
        {
            if state.db.collection::<bson::Document>(RESPONSES).update_one(
                doc! {"_id":&stored.id,"replay_refusal_recorded":{"$ne":true}},
                doc! {"$set":{"replay_refusal_recorded":true,"replay_refusal_reason":"authority_changed"}},
            ).await?.modified_count == 1 {
                audit(state, &row.user_id, "nyxbot_channel_answer_delivery", json!({
                    "event_id":stored.event_key,"conversation_id":stored.conversation_id,"turn_id":event.turn_id,
                    "transport":"gateway","outcome":"refused","reason":"authority_changed"
                })).await;
            }
            return Ok(None);
        }
    }
    drop(event);
    let original_event_key = stored.event_key.clone();
    let event_key = &stored.event_key;
    recovery::refresh(
        &state.db,
        &state.encryption_keys,
        &stored,
        |text| async move {
            late_delivery::stream_images(
                state,
                event_key,
                &text,
                std::time::Instant::now() + Duration::from_secs(135),
            )
            .await
        },
    )
    .await?;
    let Some(stored) = recovery::load(&state.db, row, id).await? else {
        return Ok(None);
    };
    let mut payload = recovery::payload(&state.encryption_keys, &stored).await?;
    let hosted = match hosted {
        Some(hosted) => {
            if stored.event_key != original_event_key
                || !hosted.is_for_conversation(stored.conversation_id.as_deref())
            {
                return Ok(None);
            }
            Some(hosted)
        }
        None if stored
            .conversation_id
            .as_deref()
            .is_some_and(crate::services::channel_guest_access::is_hosted_conversation) =>
        {
            // The first event read may precede the transaction that admits the turn.
            let Some(event) = state
                .db
                .collection::<NyxbotEvent>(EVENTS)
                .find_one(
                    doc! {"_id": &original_event_key, "conversation_id": &stored.conversation_id},
                )
                .await?
                .filter(|event| event.id == stored.event_key)
            else {
                return Ok(None);
            };
            late_delivery::HostedReply::for_event(&event)
        }
        None => None,
    };
    if row.gateway_source.is_none() && stored.terminal {
        let event = state
            .db
            .collection::<NyxbotEvent>(EVENTS)
            .find_one(doc! {"_id":&stored.event_key})
            .await?;
        if suppress
            || event
                .as_ref()
                .and_then(|e| e.delivery.as_ref())
                .is_some_and(|d| {
                    matches!(d.state.as_str(), "sending" | "sent" | "unknown" | "refused")
                })
        {
            relay_responses::suppress_output(&mut payload);
        }
    }
    if let Some(hosted) = &hosted
        && !late_delivery::hosted_stream_allowed(state, &stored.event_key, hosted).await
    {
        return Ok(None);
    }
    Ok(Some((stored, payload, trace, hosted)))
}
pub(super) fn stream(
    state: AppState,
    row: NyxbotChannel,
    headers: HeaderMap,
    id: String,
    after: Option<u64>,
) -> Response {
    let response_id = id.clone();
    let observer = relay_responses::Observer::new(&state, &row, &id);
    let stream = async_stream::stream! {
        let _observer = observer;
        let deadline=tokio::time::Instant::now()+Duration::from_secs(if row.gateway_source.is_some() {55} else {570});
        let mut next=after.map_or(0,|n|n+1);
        let mut trace_operation: Option<crate::turn_trace::Operation> = None;
        'responses: loop {
            // Recheck the fresh key and binding, including while a stream waits.
            let live=provider_channel(&state,&headers).await;
            let result=match live {
                Ok((live,_)) if live.id==row.id && live.binding_id==row.binding_id => current(&state,&live,&id,false).await,
                _=>Err(AppError::OAuthAuthorityUnavailable),
            };
            match result {
                Ok(Some((stored,mut body, trace, hosted)))=>{
                    if trace_operation.is_none() && trace.is_some() {
                        trace_operation = Some(crate::turn_trace::Operation::start(trace, crate::turn_trace::Stage::Replay));
                    }
                    if stored.terminal && !relay_responses::stream_output(&state, &row, &stored, body.snapshot["status"].as_str().unwrap_or("failed")).await.unwrap_or(false) {
                        relay_responses::suppress_output(&mut body);
                    }
                    if stored.terminal && next < body.frames.len() as u64
                        && recovery::observe_answer_output(&state.db, &stored, &body).await.is_err()
                    {
                        yield Ok(axum::response::sse::Event::default().event("error").data("{\"type\":\"error\",\"code\":\"provider_unavailable\"}"));
                        break;
                    }
                    for frame in body.frames.iter().skip(next as usize) {
                        if let Some(hosted) = &hosted
                            && late_delivery::frame_has_answer(frame)
                            && !late_delivery::hosted_stream_allowed(&state, &stored.event_key, hosted).await
                        {
                            yield Ok(axum::response::sse::Event::default().event("error").data(r#"{"type":"error","code":"provider_unavailable"}"#));
                            break 'responses;
                        }
                        let seq=frame["sequence_number"].as_u64().unwrap_or_default();
                        next=seq+1;
                        yield Ok::<_,Infallible>(axum::response::sse::Event::default()
                            .id(seq.to_string()).event(frame["type"].as_str().unwrap_or_default()).data(frame.to_string()));
                    }
                    if stored.terminal {
                        if let Some(operation) = &mut trace_operation {
                            operation.finish(crate::turn_trace::Outcome::Streamed, Some(200), None);
                        }
                        break;
                    }
                },
                _=>{yield Ok(axum::response::sse::Event::default().event("error").data("{\"type\":\"error\",\"code\":\"provider_unavailable\"}"));break;},
            }
            if tokio::time::Instant::now()>=deadline {break;}
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    let mut response = axum::response::Sse::new(stream)
        .keep_alive(axum::response::sse::KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response();
    response
        .headers_mut()
        .insert("cache-control", "no-store".parse().expect("static header"));
    response
        .headers_mut()
        .insert("x-accel-buffering", "no".parse().expect("static header"));
    response.headers_mut().insert(
        "x-cma-response-id",
        response_id.parse().expect("response identifier"),
    );
    response
}

/// Unrelated asynchronous updates retain their original event, including a
/// followed thread. A newer message never substitutes a destination capability.
pub(super) fn send_update<'a>(
    state: &'a AppState,
    row: &'a NyxbotChannel,
    origin: &'a ChannelOrigin,
    conversation: &'a str,
    text: &'a str,
) -> futures::future::BoxFuture<'a, AppResult<()>> {
    Box::pin(async move {
        match send_update_impl(state, row, origin, conversation, text, None, None).await? {
            Some("confirmed") => Ok(()),
            _ => Err(AppError::NotFound("Native reply source unavailable".into())),
        }
    })
}

pub(super) async fn send_supplemental(
    state: &AppState,
    row: &NyxbotChannel,
    origin: &ChannelOrigin,
    conversation: &str,
    text: &str,
    decision: &mut super::supplemental::Decision,
) -> AppResult<Option<&'static str>> {
    Box::pin(send_update_impl(
        state,
        row,
        origin,
        conversation,
        text,
        None,
        Some(decision),
    ))
    .await
}

/// An independently claimed permission result has its own stable occurrence.
pub(super) async fn send_occurrence(
    state: &AppState,
    row: &NyxbotChannel,
    origin: &ChannelOrigin,
    conversation: &str,
    text: &str,
    occurrence: &str,
    decision: &mut super::supplemental::Decision,
) -> AppResult<&'static str> {
    send_update_impl(
        state,
        row,
        origin,
        conversation,
        text,
        Some(occurrence),
        Some(decision),
    )
    .await?
    .ok_or_else(|| AppError::NotFound("Native reply source unavailable".into()))
}

#[derive(Clone)]
pub(super) enum SupplementalRoute {
    Replies,
    SideMessages { base: String, path: String },
}

impl SupplementalRoute {
    pub(super) fn is_side_message(&self) -> bool {
        matches!(self, Self::SideMessages { .. })
    }

    fn egress(&self) -> supplemental::Egress {
        match self {
            Self::Replies => supplemental::Egress::GatewayEvent,
            Self::SideMessages { .. } => supplemental::Egress::GatewaySideMessage,
        }
    }
}

async fn supplemental_route(
    state: &AppState,
    bearer: &str,
    reference: &str,
) -> AppResult<SupplementalRoute> {
    let path = format!("/events/{}/side-messages", urlencode(reference));
    if let Ok(base) = gateway_base(state).await
        && side_message_available(&base, &path, bearer).await?
    {
        return Ok(SupplementalRoute::SideMessages { base, path });
    }
    Ok(SupplementalRoute::Replies)
}

fn supplemental_part_key(
    decision: &supplemental::Decision,
    event: &NyxbotEvent,
    origin: &ChannelOrigin,
    occurrence: Option<&str>,
    index: usize,
) -> Option<String> {
    use supplemental::Purpose;
    use supplemental_sources::{saved_key, side_message_key};

    if let Some(occurrence) = occurrence {
        return Some(side_message_key(&("permission_result", occurrence), index));
    }
    match decision.purpose {
        Purpose::TeamResult | Purpose::TeamAdditionalResult => decision
            .turn
            .as_deref()
            .map(|turn| side_message_key(&("result", saved_key(turn, origin)), index)),
        Purpose::CheckingNotice | Purpose::CapacityNotice => decision
            .turn
            .as_deref()
            .or(event.turn_id.as_deref())
            .map(|turn| {
                side_message_key(&(decision.purpose, turn, saved_key(turn, origin)), index)
            }),
        Purpose::WorkspaceQuestion => decision
            .question_receipt
            .as_ref()
            .map(|receipt| side_message_key(&(decision.purpose, receipt), index)),
        Purpose::MachineDesktopNotice => decision
            .machine_control
            .as_ref()
            .map(|request| side_message_key(&(decision.purpose, request), index)),
        Purpose::PermissionResult | Purpose::SupervisorReview => None,
    }
}

async fn send_update_impl(
    state: &AppState,
    row: &NyxbotChannel,
    origin: &ChannelOrigin,
    conversation: &str,
    text: &str,
    occurrence: Option<&str>,
    mut decision: Option<&mut super::supplemental::Decision>,
) -> AppResult<Option<&'static str>> {
    if crate::services::channel_listening::suppressed(
        &state.db,
        &origin.nyxbot_channel_id,
        &origin.partition,
    )
    .await?
    {
        return Ok(None);
    }
    let unavailable = || AppError::NotFound("Native reply source unavailable".into());
    if !source::ready(row) {
        return Err(unavailable());
    }
    let event_id = origin.native_event_id.as_deref().ok_or_else(unavailable)?;
    let response = state
        .db
        .collection::<StoredResponse>(RESPONSES)
        .find_one(doc! {
            "event_key":event_id,"channel_id":&row.id,"user_id":&row.user_id,
            "binding_id":&row.binding_id,"conversation_id":conversation,
            "expires_at":{"$gt":bson::DateTime::now()},
        })
        .await?
        .ok_or_else(unavailable)?;
    let event = state.db.collection::<NyxbotEvent>(EVENTS).find_one(doc! {
        "_id":&response.event_key,"user_id":&row.user_id,"conversation_id":conversation,
        "created_at":{"$gt":bson::DateTime::from_chrono(Utc::now()-ChronoDuration::minutes(29))},
    }).await?.ok_or_else(unavailable)?;
    let trace = event
        .turn_id
        .as_deref()
        .and_then(crate::turn_trace::TurnContext::for_turn);
    let mut operation =
        crate::turn_trace::Operation::start(trace, crate::turn_trace::Stage::Channel);
    let send = async {
        let delivery = event.delivery.as_ref().ok_or_else(unavailable)?;
        if delivery.origin != *origin || delivery.transport != "gateway" {
            return Err(unavailable());
        }
        let history = engine::get(
            &state.db,
            crate::services::org_channel_service::event_actor(&event),
            conversation,
        )
        .await?;
        if late_delivery::eligible(state, &event, delivery, &history)
            .await?
            .is_none()
        {
            return Err(unavailable());
        }
        let ciphertext = event
            .event_context_ciphertext
            .as_ref()
            .ok_or_else(unavailable)?;
        let context: Value = serde_json::from_slice(
            &crate::services::nyxbot_event_record::event_context(
                &state.encryption_keys,
                &event,
                ciphertext,
            )
            .await?,
        )
        .map_err(|_| unavailable())?;
        if !source::provider_context(row, &context) {
            return Err(unavailable());
        }
        let reference = context["event_ref"].as_str().ok_or_else(unavailable)?;
        let key = decrypt_agent_key(state, row)
            .await?
            .ok_or_else(unavailable)?;
        let reply_parts = if matches!(
            row.gateway_source.as_ref(),
            Some(crate::models::nyxbot_channel::GatewaySource::WhatsApp { .. })
        ) {
            let reply = crate::services::channel_platform::OutboundReply {
                attachments: Vec::new(),
                text: Some(text.to_owned()),
                reply_to_platform_message_id: None,
                metadata: None,
            };
            crate::services::whatsapp_native::text_reply(&reply)?;
            crate::services::channel_reply_plan::text_parts(&reply, "whatsapp")?
        } else {
            vec![crate::services::channel_platform::OutboundReply {
                attachments: Vec::new(),
                text: Some(bounded_reply(text)),
                reply_to_platform_message_id: None,
                metadata: None,
            }]
        };
        let saved_key = decision.as_deref().and_then(|decision| {
            decision.supervisor_occurrence.clone().or_else(|| {
                decision
                    .saved_result
                    .then(|| {
                        decision
                            .turn
                            .as_deref()
                            .map(|turn| supplemental_sources::saved_key(turn, origin))
                    })
                    .flatten()
            })
        });
        if let Some(decision) = decision.as_deref_mut()
            && decision.needs_post_turn_claim()
            && !decision
                .claim_result(state, &history.user_id, conversation, origin)
                .await?
        {
            return Ok(None);
        }
        use crate::models::channel_text_delivery::TextPartState;
        use crate::services::{
            channel_text_delivery as journal, channel_text_preparation as preparation,
        };
        const SIDE_FINGERPRINT_PREFIX: &str = "gateway-side-message:";
        let previous_plan = if let Some(key) = &saved_key {
            journal::load(&state.db, key).await?
        } else {
            None
        };
        let side_plan = previous_plan
            .as_ref()
            .is_some_and(|plan| plan.fingerprint.starts_with(SIDE_FINGERPRINT_PREFIX));
        let fingerprint = saved_key
            .as_ref()
            .map(|_| crate::services::channel_reply_plan::fingerprint(&reply_parts));
        // The fingerprint pins the route across recovery. A concurrent worker
        // selecting another route loses the existing plan comparison.
        if let Some(plan) = &previous_plan
            && side_plan
            && plan.user_id == row.user_id
            && plan.source_id == event.id
            && plan
                .channel_bot_id
                .as_ref()
                .is_none_or(|id| id == &row.channel_bot_id)
            && plan.parts.len() == reply_parts.len()
            && plan
                .parts
                .iter()
                .all(|part| part.state == TextPartState::Sent)
            && plan.fingerprint.strip_prefix(SIDE_FINGERPRINT_PREFIX) == fingerprint.as_deref()
        {
            if let Some(decision) = decision {
                decision.dispatch(supplemental::Egress::GatewaySideMessage);
            }
            return Ok(Some("confirmed"));
        }
        let route = if let Some(decision) = decision.as_deref_mut() {
            let route = if let Some(route) = &decision.native_route {
                route.clone()
            } else if previous_plan.is_some() && !side_plan {
                SupplementalRoute::Replies
            } else {
                supplemental_route(state, &key, reference).await?
            };
            if route.is_side_message() {
                if decision.purpose.result() && decision.turn.as_deref().is_none_or(str::is_empty) {
                    decision.skip(supplemental::Reason::MissingResultIdentity);
                    return Ok(None);
                }
            } else {
                if decision.purpose.progress() {
                    decision.skip(supplemental::Reason::NativeProgressUnsupported);
                    return Ok(None);
                }
                if side_plan || decision.require_side_message {
                    return Err(unavailable());
                }
            }
            if occurrence.is_some() {
                decision.native_route = Some(route.clone());
            }
            route
        } else {
            SupplementalRoute::Replies
        };
        let side_message = route.is_side_message();
        let saved_plan = if let Some((key, fingerprint)) = saved_key.as_ref().zip(fingerprint) {
            let fingerprint = if side_message {
                format!("{SIDE_FINGERPRINT_PREFIX}{fingerprint}")
            } else {
                fingerprint
            };
            let bot = crate::services::channel_bot_service::get_bot_for_user(
                &state.db,
                &row.channel_bot_id,
                row.bot_owner_id.as_deref().unwrap_or(&row.user_id),
            )
            .await?;
            Some(
                journal::begin_parented(
                    &state.db,
                    key,
                    &row.user_id,
                    &event.id,
                    &fingerprint,
                    reply_parts.len(),
                    &bot,
                )
                .await?,
            )
        } else {
            None
        };
        let mut outcome = "reply_confirmed";
        let replies_path = format!("/events/{}/replies", urlencode(reference));
        let hosted = late_delivery::HostedReply::new(conversation, event.turn_id.as_deref());
        for (index, part) in reply_parts.into_iter().enumerate() {
            let mut part_trace = crate::turn_trace::Operation::part(
                crate::turn_trace::TurnContext::current(),
                index,
            );
            let mut body = json!({"text":part.text.unwrap_or_default()});
            // A local followed reply chain is not necessarily a Discord thread.
            // CMA accepts native-thread mode only for the original thread channel.
            if !side_message && context["activity"]["conversation"]["thread_id"].is_string() {
                body["thread_reply"] = json!(true);
            }
            let idempotency = if side_message {
                Some(
                    decision
                        .as_deref()
                        .and_then(|decision| {
                            supplemental_part_key(decision, &event, origin, occurrence, index)
                        })
                        .ok_or_else(unavailable)?,
                )
            } else {
                occurrence.map(|id| format!("{id}:{index}"))
            };
            if side_message {
                #[cfg(test)]
                crate::services::durable_wake_tests::after("native_side_message_before_authority")
                    .await;
                let (current, _) = late_delivery::eligible(state, &event, delivery, &history)
                    .await?
                    .ok_or_else(unavailable)?;
                if !source::ready(&current)
                    || current.binding_id != row.binding_id
                    || current.agent_api_key_id != row.agent_api_key_id
                    || !source::provider_context(&current, &context)
                    || event.created_at + ChronoDuration::minutes(29) <= Utc::now()
                {
                    return Err(unavailable());
                }
                if saved_plan.is_some() {
                    crate::services::channel_platform::revalidate_post_effect().await?;
                }
            }
            if let Some(hosted) = &hosted
                && !late_delivery::hosted_stream_allowed(state, &event.id, hosted).await
            {
                return Err(unavailable());
            }
            let attempt = if let Some(plan) = &saved_plan {
                match preparation::claim(&state.db, plan, index).await? {
                    journal::PartClaim::Sent(_) => continue,
                    journal::PartClaim::Send(attempt) => Some(attempt),
                }
            } else {
                None
            };
            let send = async {
                if let Some(decision) = decision.as_deref_mut() {
                    decision.dispatch(route.egress());
                }
                match &route {
                    SupplementalRoute::Replies => {
                        gateway_call(
                            state,
                            reqwest::Method::POST,
                            &replies_path,
                            &key,
                            Some(&body),
                            idempotency.as_deref(),
                        )
                        .await
                    }
                    SupplementalRoute::SideMessages { base, path } => {
                        gateway_call_at_base(
                            base,
                            reqwest::Method::POST,
                            path,
                            &key,
                            Some(&body),
                            idempotency.as_deref(),
                        )
                        .await
                    }
                }
            };
            let send = crate::turn_trace::scope(part_trace.context(), send);
            let result = if let (Some(plan), Some(attempt)) = (&saved_plan, &attempt) {
                preparation::with_part(&state.db, plan, index, attempt, async {
                    crate::services::channel_platform::revalidate_post_effect().await?;
                    preparation::effect().await?;
                    send.await
                })
                .await
            } else {
                send.await
            };
            if side_message
                && let (Some(plan), Some(attempt), Err(_)) = (&saved_plan, &attempt, &result)
                && preparation::release(&state.db, plan, index, attempt).await?
            {
                // The release only matches this attempt while it is Pending.
                // A failed or ambiguous POST leaves the part Sending.
                return result.map(|_| None);
            }
            // Transport success alone is not a platform send receipt. Do not retry
            // an unknown outcome or report a rejected send as successful.
            outcome = match &result {
                Ok(result) if (200..300).contains(&result.status) => {
                    match result.body["delivery"]["outcome"].as_str() {
                        Some("confirmed") => "reply_confirmed",
                        Some("rejected") => "reply_rejected",
                        Some("unsupported") => "reply_unsupported",
                        Some("rate_limited") => "reply_rate_limited",
                        _ => "reply_unknown",
                    }
                }
                Ok(result) if side_message && result.status == 409 => "reply_unknown",
                Ok(result) if (500..600).contains(&result.status) => "reply_unknown",
                Ok(_) => "reply_refused",
                Err(_) => "reply_unknown",
            };
            part_trace.finish(
                match outcome {
                    "reply_confirmed" => crate::turn_trace::Outcome::Confirmed,
                    "reply_rejected" | "reply_unsupported" | "reply_rate_limited"
                    | "reply_refused" => crate::turn_trace::Outcome::Rejected,
                    _ => crate::turn_trace::Outcome::Unknown,
                },
                None,
                None,
            );
            if outcome != "reply_confirmed" {
                break;
            }
            if let (Some(plan), Some(attempt)) = (&saved_plan, attempt) {
                journal::finish(
                    &state.db,
                    plan,
                    index,
                    &attempt,
                    TextPartState::Sent,
                    None,
                    None,
                )
                .await?;
                #[cfg(test)]
                crate::services::durable_wake_tests::after("native_supplemental_part_confirmed")
                    .await;
            }
        }
        if !side_message {
            state.db.collection::<NyxbotChannel>(CHANNELS).update_one(
                doc! {"_id":&row.id,"binding_id":&row.binding_id,"transport":"gateway","gateway_native_phase":"ready"},
                doc! {"$set":{"gateway_native_delivery":outcome}},
            ).await?;
        }
        Ok(Some(match outcome {
            "reply_confirmed" => "confirmed",
            "reply_rejected" | "reply_unsupported" | "reply_rate_limited" | "reply_refused" => {
                "rejected"
            }
            _ => "unknown",
        }))
    };
    let result = crate::turn_trace::scope(operation.context(), send).await;
    operation.finish(
        match &result {
            Ok(Some("confirmed")) => crate::turn_trace::Outcome::Confirmed,
            Ok(Some("rejected")) => crate::turn_trace::Outcome::Rejected,
            Ok(None) => crate::turn_trace::Outcome::Silent,
            _ => crate::turn_trace::Outcome::Unknown,
        },
        None,
        None,
    );
    result
}
