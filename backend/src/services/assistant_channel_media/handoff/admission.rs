use super::*;
use crate::services::{assistant_nyxagent, audit_service, channel_turn_context};
use chrono::Utc;

pub(crate) async fn run(state: &AppState, row: &AssistantConversation) -> Option<String> {
    if !row.guest_turn || row.guest_model_setup || row.shared_agent_thread {
        return None;
    }
    let turn = row.active_turn.as_ref()?;
    let context = turn.channel_context.as_ref()?;
    if !context.guest
        || context.org_origin.is_some()
        || context.channel_guest.is_some()
        || turn.channel_event_id.as_deref() != Some(&context.source_event_id)
    {
        return None;
    }
    let id = row.agent_id.as_deref()?;
    let db = &state.db;
    if !enabled(db, &row.user_id).await.ok()? {
        return None;
    }
    let config = config(db, &row.user_id, id).await.ok()??;
    let event = db
        .collection::<NyxbotEvent>(EVENTS)
        .find_one(source_filter(
            row,
            &context.source_event_id,
            Some(&turn.turn_id),
        ))
        .await
        .ok()??;
    let declared = event
        .source_media_declared
        .or_else(|| event.media.as_ref().map(|m| m.declared))?;
    if !selected(declared, config.destination.include_text) {
        return None;
    }
    let sender = context.sender_id.as_deref()?;
    let bot = &context.channel_bot_id;
    let filter = source_filter(row, &event.id, Some(&turn.turn_id));
    let events = db.collection::<Document>(EVENTS);
    let claim = claim(db, filter.clone(), bot, sender).await;
    let mut files = Vec::new();
    let code = match claim {
        Ok(None) => {
            let existing = events.find_one(filter).await.ok()??;
            let receipt = existing.get_document("guest_handoff").ok()?;
            return Some(fact(
                receipt.get_str("code").unwrap_or("outcome_unknown"),
                receipt.get_array("files").map_or(0, Vec::len),
            ));
        }
        Err(_) => return Some(fact("admission_failed", 0)),
        Ok(Some("accepted")) => {
            if declared > wire::MAX_FILES {
                "too_many_files"
            } else if !guest::enabled(db, &row.user_id).await.unwrap_or(false) {
                "guest_media_disabled"
            } else {
                match tokio::time::timeout(
                    Duration::from_secs(60),
                    Box::pin(deliver(state, row, &event, &config, declared, &mut files)),
                )
                .await
                {
                    Ok(Ok(())) => "delivered",
                    Ok(Err(code)) => code,
                    Err(_) => "outcome_unknown",
                }
            }
        }
        Ok(Some(limit)) => limit,
    };
    let status = if code == "delivered" {
        "delivered"
    } else {
        "failed"
    };
    let data = json!({"event_id":event.id,"turn_id":turn.turn_id,"agent_id":id,"node_id":config.destination.node_id,
        "bot_id":bot,"sender_id":sender,"files":files,"status":status,"code":code});
    let _ = events
        .update_one(
            filter,
            doc! {"$set":{"guest_handoff.status":status,"guest_handoff.code":code,
            "guest_handoff.files":&files,"guest_handoff.node_id":&config.destination.node_id}},
        )
        .await;
    let _ = audit_service::log_system_event(db.clone(), "guest_handoff", Some(data)).await;
    let failure = (code != "delivered").then_some(code);
    let mut owner = owner_filter(&row.user_id, id);
    owner.insert("guest_handoff.revision", &config.revision);
    owner.insert("guest_handoff.failure", doc! {"$ne":failure});
    let notice = (db.clone(), owner, row.user_id.clone(), failure);
    let _=crate::services::transaction_service::run_db_only(db,&notice,|tx,(db,filter,user,failure)|Box::pin(async move{
        let changed=db.collection::<Document>(AGENTS)
            .find_one_and_update(filter.clone(),doc!{"$set":{"guest_handoff.failure":*failure}})
            .projection(doc!{"home_conversation_id":1}).session(&mut *tx).await?;
        if let (Some(code),Some(agent))=(failure,changed)
            && let Ok(home)=agent.get_str("home_conversation_id") {
            crate::services::erasure_admission::fence_in_session(db,user,tx).await?;
            let text=format!("Guest file handoff failed ({code}). Check the destination in Agent Details under Grants.");
            crate::services::assistant_service_execution::readiness_notice::append_owner_notice(
                db,tx,user,home,&uuid::Uuid::new_v4().to_string(),&text).await?;
        }
        Ok(())
    })).await;
    Some(fact(code, files.len()))
}

fn selected(count: usize, include_text: bool) -> bool {
    count > 0 || include_text
}

fn fact(code: &str, count: usize) -> String {
    if code == "delivered" {
        format!(
            "Server fact for this message: handoff delivered ({count} files). This confirms delivery only."
        )
    } else {
        format!(
            "Server fact for this message: handoff failed ({code}). Do not claim delivery or retry."
        )
    }
}

// Serialize the rolling-window decision on the installation, even across
// specialists and conversations. Only a fresh claim may open a stream.
async fn claim(
    db: &Database,
    mut filter: Document,
    bot: &str,
    sender: &str,
) -> mongodb::error::Result<Option<&'static str>> {
    let mut session = db.client().start_session().await?;
    filter.insert("guest_handoff", bson::Bson::Null);
    let events = db.collection::<Document>(EVENTS);
    let bots = db.collection::<Document>(crate::models::channel_bot::COLLECTION_NAME);
    let bot = bot.to_owned();
    let sender = sender.to_owned();
    session.start_transaction().and_run2(async move |session|{
        if bots.update_one(doc!{"_id":&bot},doc!{"$inc":{"guest_handoff_serial":1_i64}}).session(&mut *session).await?.matched_count!=1{return Ok(None)}
        let now=Utc::now();
        let mut limits=doc!{"guest_handoff.bot_id":&bot,"guest_handoff.counted":true,
            "guest_handoff.at":{"$gt":bson::DateTime::from_chrono(now-chrono::Duration::days(1))}};
        let daily=events.count_documents(limits.clone()).session(&mut *session).await?;
        limits.insert("guest_handoff.sender_id",&sender);
        limits.insert("guest_handoff.at",doc!{"$gt":bson::DateTime::from_chrono(now-chrono::Duration::hours(1))});
        let hourly=events.count_documents(limits).session(&mut *session).await?;
        let code=quota(hourly,daily);
        let update=doc!{"$set":{"guest_handoff":{"at":bson::DateTime::from_chrono(now),"sender_id":&sender,
            "bot_id":&bot,"counted":code=="accepted","status":"claimed"}}};
        let changed=events.update_one(filter.clone(),update).session(&mut *session).await?;
        Ok((changed.modified_count==1).then_some(code))
    }).await
}

fn quota(hourly: u64, daily: u64) -> &'static str {
    if daily >= 500 {
        "bot_limit"
    } else if hourly >= 30 {
        "sender_limit"
    } else {
        "accepted"
    }
}

async fn deliver(
    state: &AppState,
    row: &AssistantConversation,
    event: &NyxbotEvent,
    config: &Config,
    declared: usize,
    files: &mut Vec<Document>,
) -> Result<(), &'static str> {
    let db = &state.db;
    let dest = &config.destination;
    let node = target(db, &row.user_id, dest).await?;
    let live = assistant_nyxagent::get(db, &row.user_id, &row.id)
        .await
        .map_err(|_| "source_unavailable")?;
    guest::validate_source(db, &live, event, declared > 0)
        .await
        .map_err(|_| "source_unavailable")?;
    let req = request(db, row, event)
        .await
        .map_err(|_| "source_unavailable")?;
    let source = authority::source(db, &req)
        .await
        .map_err(|_| "source_unavailable")?;
    let turn = live.active_turn.as_ref().ok_or("source_unavailable")?;
    let context = turn.channel_context.as_ref().ok_or("source_unavailable")?;
    let sender_id = channel_turn_context::sender_identity(
        &source.platform,
        &req.channel.channel_bot_id,
        &req.sender_id,
    )
    .ok_or("source_unavailable")?;
    if Some(&sender_id) != context.sender_id.as_ref()
        || context.channel_bot_id != req.channel.channel_bot_id
        || event
            .delivery
            .as_ref()
            .is_none_or(|d| d.sender_id != req.sender_id)
    {
        return Err("source_unavailable");
    }
    let message = initiating_message(
        db,
        &live.user_id,
        &live.id,
        &turn.turn_id,
        turn.initiating_message_seq.ok_or("source_unavailable")?,
        &event.id,
        declared > 0,
    )
    .await?;
    let mut manifest = Manifest {
        platform: source.platform,
        bot_id: context.channel_bot_id.clone(),
        sender_id,
        conversation_id: req.chat_id,
        platform_message_id: source
            .platform_message_id
            .filter(|id| !id.is_empty())
            .ok_or("source_unavailable")?,
        received_at_ms: event.created_at.timestamp_millis(),
        untrusted_text: message.text,
        files: Vec::new(),
    };
    let mut ids = Vec::new();
    if declared > 0 {
        let receipt = message
            .media_bound
            .filter(|r| {
                r.event_ids.as_slice() == std::slice::from_ref(&event.id)
                    && r.failed.is_empty()
                    && r.ok.len() == declared
            })
            .ok_or("media_unavailable")?;
        for item in &receipt.ok {
            let id = item
                .upload_id
                .as_deref()
                .filter(|_| item.event_id == event.id)
                .ok_or("media_unavailable")?;
            let upload = guest::for_turn(db, &live, id)
                .await
                .map_err(|_| "media_unavailable")?;
            let sha256 = upload.content_sha256.ok_or("media_unavailable")?;
            let length = upload.size as u64;
            if length > state.config.channel_media_max_bytes
                || length > nyxid_machine::MAX_ATTACHMENT_UPLOAD_BYTES as u64
            {
                return Err("media_too_large");
            }
            files.push(doc! {"size":upload.size,"sha256":&sha256});
            manifest.files.push(wire::File {
                name: wire::filename(ids.len(), &upload.label),
                size: length,
                sha256,
            });
            ids.push(id.to_owned());
        }
    }
    let (params, header) = encode(dest, &manifest)?;
    let db = db.clone();
    let keys = state.encryption_keys.clone();
    let stream = async_stream::try_stream! {
        yield axum::body::Bytes::from(header);
        for id in ids {
            let row = assistant_nyxagent::get(&db, &live.user_id, &live.id).await?;
            let upload = guest::for_turn(&db, &row, &id).await?;
            let _budget = uploads::byte_budget::reserve(upload.size as usize).await?;
            let (_, bytes) = uploads::payload(&db, &keys, &upload).await?;
            let row = assistant_nyxagent::get(&db, &live.user_id, &live.id).await?;
            guest::for_turn(&db, &row, &id).await?;
            for chunk in bytes.chunks(nyxid_machine::STREAM_CHUNK_BYTES) {
                yield axum::body::Bytes::copy_from_slice(chunk);
            }
        }
    };
    fn bounded(
        stream: impl futures::Stream<Item = AppResult<axum::body::Bytes>> + Send + 'static,
    ) -> Body {
        Body::from_stream(stream)
    }
    send(state, &node, params, bounded(stream)).await
}

fn encode(dest: &Destination, manifest: &Manifest) -> Result<(Value, Vec<u8>), &'static str> {
    if manifest.files.len() > wire::MAX_FILES {
        return Err("too_many_files");
    }
    let header = serde_json::to_vec(manifest).map_err(|_| "manifest_invalid")?;
    if header.len() > wire::MAX_MANIFEST {
        return Err("manifest_invalid");
    }
    let size = manifest.files.iter().map(|file| file.size).sum::<u64>();
    let params = json!({
        "path": dest.directory,
        "manifest_len": header.len(),
        "manifest_sha256": hex::encode(Sha256::digest(&header)),
        "max_bytes": size + header.len() as u64
    });
    Ok((params, header))
}

// Channel admission pins both the event and the initiating message sequence.
// Keep the event ID as a map key in Rust, never a Mongo path expression.
async fn initiating_message(
    db: &Database,
    owner: &str,
    conversation: &str,
    turn: &str,
    seq: i64,
    event: &str,
    with_media: bool,
) -> Result<AssistantMessage, &'static str> {
    let mut filter = doc! {
        "user_id":owner, "conversation_id":conversation, "turn_id":turn,
        "seq":seq, "role":"user", "author":"guest"
    };
    if with_media {
        filter.insert("media_event_ids", bson::Bson::Array(vec![event.into()]));
    } else {
        filter.insert("media_event_ids.0", doc! {"$exists":false});
    }
    db.collection::<AssistantMessage>(MESSAGES)
        .find_one(filter)
        .await
        .map_err(|_| "source_unavailable")?
        .filter(|message| {
            message.turn_metadata.as_ref().is_some_and(|metadata| {
                let sources = &metadata.channel_text_completeness;
                sources.len() == 1 && sources.contains_key(event)
            })
        })
        .ok_or("source_unavailable")
}

#[cfg(test)]
mod tests;
