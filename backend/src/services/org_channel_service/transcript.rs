//! One org-owned public transcript per chat/topic; keys and private execution
//! history remain per actor. Reuses the org-group message shape and renderer.
use crate::models::channel_message::TextCompleteness;
use crate::{
    errors::{AppError, AppResult},
    models::{
        assistant_conversation::{AssistantConversation, ChannelOrigin},
        assistant_group::GroupMessage,
        org_channel::{LANES, MESSAGES},
    },
};
use bson::{Document, doc};
use futures::TryStreamExt;
use mongodb::{ClientSession, Database};

#[derive(serde::Deserialize)]
struct TranscriptRow {
    #[serde(flatten)]
    message: GroupMessage,
    #[serde(default)]
    text_completeness: Option<TextCompleteness>,
}

/// A verified gateway private chat adopts the relay partition atomically with
/// its actor-owned histories. Retain the relay alias for flag-off return. Never
/// merge an already established gateway conversation or another binding's lanes.
pub(crate) async fn adopt_private_partition(
    db: &Database,
    channel: &crate::models::nyxbot_channel::NyxbotChannel,
    relay: &str,
    gateway: &str,
) -> AppResult<()> {
    let context = (
        db.clone(),
        channel.clone(),
        relay.to_owned(),
        gateway.to_owned(),
    );
    crate::services::transaction_service::run_db_only(db, &context, |tx, (db, channel, relay, gateway)| Box::pin(async move {
        super::fence_binding_authority(db, tx, channel, &channel.user_id,false).await?;
        let binding = channel.org_specialist.as_ref().ok_or_else(super::denied)?;
        let threads = db.collection::<crate::models::nyxbot_channel::NyxbotThread>("nyxbot_threads");
        let Some(legacy) = threads.find_one(doc!{"channel_id":&channel.id,"user_id":&channel.user_id,"kind":"private",
            "$or":[{"partition":relay},{"relay_partition":relay}]}).session(&mut *tx).await? else {return Ok(())};
        if legacy.partition == *gateway {return Ok(())}
        let destination = threads.find_one(doc!{"channel_id":&channel.id,"partition":gateway})
            .session(&mut *tx).await?;
        if destination.as_ref().is_some_and(|row|row.kind.is_some()) {return Ok(())}
        use super::super::nyxbot_thread_mutation::exact;
        #[cfg(test)]
        super::super::nyxbot_thread_mutation::pause::after_read("org_adoption", &[exact(&legacy)], destination.as_ref().map(exact)).await;
        if let Some(destination) = destination
            && threads.delete_one(exact(&destination)).session(&mut *tx).await?.deleted_count != 1 {return Err(super::denied())}
        let changed = threads.update_one(exact(&legacy),
            doc!{"$set":{"partition":gateway,"relay_partition":relay,"updated_at":bson::DateTime::now()}})
            .session(&mut *tx).await?;
        if changed.matched_count != 1 {return Err(super::denied())}
        for field in ["channel", "reply_channel"] {
            db.collection::<Document>("assistant_conversations").update_many(doc!{
                format!("{field}.nyxbot_channel_id"):&channel.id,
                format!("{field}.partition"):&legacy.partition,
                format!("{field}.org_execution.org_id"):&binding.org_id,
                format!("{field}.org_execution.revision"):&binding.revision,
            },doc!{"$set":{format!("{field}.partition"):gateway}}).session(&mut *tx).await?;
        }
        db.collection::<Document>(LANES).update_many(doc!{"channel_id":&channel.id,"partition":&legacy.partition,
            "org_id":&binding.org_id,"binding_revision":&binding.revision},
            doc!{"$set":{"partition":gateway}}).session(tx).await?;
        Ok(())
    })).await
}

#[cfg(test)]
pub(crate) async fn lane(
    db: &Database,
    origin: &ChannelOrigin,
    actor: &str,
    agent: &str,
) -> AppResult<(String, bool)> {
    lane_for_grant(db, origin, actor, agent, None).await
}

pub(crate) async fn lane_for_grant(
    db: &Database,
    origin: &ChannelOrigin,
    actor: &str,
    agent: &str,
    grant: Option<&crate::models::channel_meta::GrantRef>,
) -> AppResult<(String, bool)> {
    let e = origin.org_execution.as_ref().ok_or_else(super::denied)?;
    let filter = doc! {"channel_id":&origin.nyxbot_channel_id,"partition":&origin.partition,"actor_id":actor,
    "agent_id":agent,"binding_revision":&e.revision,"guest_revision":&e.guest_revision,"sender_hash":if e.guest {e.sender_hash.as_str()} else {""}};
    let rows = db.collection::<Document>(LANES);
    let revision = e.member_use.eligibility_revision;
    let same_revision = doc! {"$eq":[{"$ifNull":["$eligibility_revision",0_i64]},revision]};
    let mut writable = filter.clone();
    writable.insert("$or", bson::bson!([{"eligibility_revision":{"$exists":false}},{"eligibility_revision":{"$lte":revision}}]));
    if let Some(grant) = grant {
        let reserved = format!("nyxa-{}", uuid::Uuid::new_v4().simple());
        let lane=crate::services::transaction_service::run_db_only(db,&(db,grant,&writable,&reserved,e,&same_revision),|tx,&(db,grant,filter,reserved,e,same_revision)| {
            Box::pin(async move {
                crate::services::channel_meta_service::scopes::fence_reference(db,tx,grant,true).await?;
                db.collection::<Document>(LANES).find_one_and_update(filter.clone(),vec![doc! {"$set":{
                    "_id":{"$ifNull":["$_id",uuid::Uuid::new_v4().to_string()]},"org_id":{"$literal":&e.org_id},
                    "created_at":{"$ifNull":["$created_at","$$NOW"]},"eligibility_revision":e.member_use.eligibility_revision,
                    "conversation_id":{"$cond":[{"$and":[same_revision,{"$eq":["$meta_grant.grant_id",&grant.grant_id]}]},"$conversation_id",reserved]},
                    "meta_grant":{"$literal":bson::to_bson(grant).map_err(|_|super::denied())?},
                    "channel_bot_id":{"$literal":&grant.bot_id},
                }}]).upsert(true).return_document(mongodb::options::ReturnDocument::After).session(tx).await?.ok_or_else(super::denied)
            })
        }).await?;
        let id = lane
            .get_str("conversation_id")
            .map_err(|_| super::denied())?
            .to_owned();
        let exists = db
            .collection::<Document>("assistant_conversations")
            .find_one(doc! {"_id":&id,"user_id":actor})
            .await?
            .is_some();
        return Ok((id, exists));
    }
    let reserved = format!("nyxa-{}", uuid::Uuid::new_v4().simple());
    let result = rows.update_one(writable,vec![doc! {"$set":{
        "_id":{"$ifNull":["$_id",uuid::Uuid::new_v4().to_string()]},
        "org_id":{"$literal":&e.org_id},"created_at":{"$ifNull":["$created_at","$$NOW"]},
        "eligibility_revision":revision,"conversation_id":{"$cond":[same_revision,{"$ifNull":["$conversation_id",&reserved]},&reserved]}
    }}]).upsert(true).await;
    if let Err(error) = result
        && !crate::services::assistant_team_service::is_duplicate(&error)
    {
        return Err(error.into());
    }
    let lane = rows.find_one(filter).await?.ok_or_else(super::denied)?;
    if super::eligibility_revision(&lane)? != revision {
        return Err(super::denied());
    }
    let id = lane
        .get_str("conversation_id")
        .map_err(|_| super::denied())?
        .to_owned();
    let exists = db
        .collection::<Document>("assistant_conversations")
        .find_one(doc! {"_id":&id,"user_id":actor})
        .await?
        .is_some();
    Ok((id, exists))
}

pub(crate) async fn context(db: &Database, origin: &ChannelOrigin) -> AppResult<String> {
    let e = origin.org_execution.as_ref().ok_or_else(super::denied)?;
    let mut rows: Vec<TranscriptRow> = db
        .collection(MESSAGES)
        .find(doc! {"user_id":&e.org_id,"group_id":group_id(origin)})
        .sort(doc! {"seq":-1})
        .limit(40)
        .await?
        .try_collect()
        .await?;
    rows.reverse();
    Ok(format!(
        "\nEveryone in this chat sees only the public transcript below. Never publish private memory, tool traces or another actor's cards. Only the initiating verified member can decide their cards.\n{}",
        render_context(&rows)
    ))
}

fn render_context(rows: &[TranscriptRow]) -> String {
    // Reserve space for the marker so a partial final row identifies its own loss.
    let mut output = String::new();
    let mut remaining: usize = 12_000;
    for (index, entry) in rows.iter().enumerate() {
        let row = &entry.message;
        let author = if row.role == "user" {
            format!(
                "member {}",
                crate::services::assistant_nyxagent::identifier(
                    row.author_display_name.as_deref().unwrap_or("Member")
                )
            )
        } else {
            crate::services::assistant_nyxagent::identifier(
                row.agent_name.as_deref().unwrap_or("agent"),
            )
        };
        let header = format!("[{author}]: ");
        let indented = row.text.replace('\n', "\n    ");
        let original_bytes = entry
            .text_completeness
            .map_or(row.text.len(), |info| info.original_bytes);
        let budget = remaining.saturating_sub(header.chars().count() + 100);
        if budget < 100 {
            output.push_str(&format!(
                "[{} further transcript messages omitted]",
                rows.len() - index
            ));
            break;
        }
        let (text, info) = crate::services::channel_turn_context::bounded_message(
            &indented,
            budget,
            original_bytes,
            false,
        );
        let line = if info.truncated || entry.text_completeness.is_some_and(|info| info.truncated) {
            format!("{header}[truncated=true, original_bytes={original_bytes}] {text}\n")
        } else {
            format!("{header}{text}\n")
        };
        remaining -= line.chars().count();
        output.push_str(&line);
    }
    output
}

fn group_id(origin: &ChannelOrigin) -> String {
    crate::crypto::token::hash_token(&format!(
        "org-channel-transcript:{}:{}",
        origin.nyxbot_channel_id, origin.partition
    ))
}

pub(crate) async fn publish(
    db: &Database,
    tx: &mut ClientSession,
    row: &AssistantConversation,
    id: &str,
    text: &str,
    role: &str,
    source: Option<TextCompleteness>,
) -> AppResult<()> {
    if row.guest_model_setup {
        return Ok(());
    }
    let Some(origin) = super::origin(row) else {
        return Ok(());
    };
    let e = origin.org_execution.as_ref().ok_or_else(super::denied)?;
    // Direct/private history is never copied into a public group transcript.
    let Some(thread)=db.collection::<Document>("nyxbot_threads").find_one_and_update(doc!{
        "channel_id":&origin.nyxbot_channel_id,"partition":&origin.partition,"kind":{"$ne":"private"}},
        doc!{"$inc":{"public_message_seq":1_i64}}).return_document(mongodb::options::ReturnDocument::After).session(&mut *tx).await? else {return Ok(())};
    let (text, mut completeness) = crate::services::channel_turn_context::bounded_message(
        text,
        if role == "user" {
            crate::services::assistant_nyxagent::MAX_MESSAGE_CHARS
        } else {
            12_000
        },
        source.map_or(text.len(), |info| info.original_bytes),
        false,
    );
    completeness.truncated |= source.is_some_and(|info| info.truncated);
    let message = GroupMessage {
        owner_task_source: false,
        task_proposal: None,
        collaboration: None,
        activities: Vec::new(),
        org_group: true,
        author_user_id: (!e.guest && role == "user").then(|| e.actor_id.clone()),
        author_display_name: Some(
            if role == "agent" {
                "Assistant"
            } else if e.guest {
                "Visitor"
            } else {
                "Member"
            }
            .into(),
        ),
        request_id: row.active_turn.as_ref().map(|t| t.turn_id.clone()),
        attachments: Vec::new(),
        id: id.into(),
        group_id: group_id(origin),
        user_id: e.org_id.clone(),
        seq: thread.get_i64("public_message_seq").unwrap_or(1),
        role: role.into(),
        agent_id: (role == "agent").then(|| e.agent_id.clone()),
        agent_name: None,
        text,
        recipient_agent_ids: Vec::new(),
        mentioned_participant_ids: Vec::new(),
        created_at: chrono::Utc::now(),
    };
    let mut document = bson::to_document(&message)
        .map_err(|_| AppError::Internal("Channel transcript unavailable".into()))?;
    document.insert("text_completeness", doc! {"original_bytes":completeness.original_bytes as i64,"truncated":completeness.truncated});
    document.insert("channel_id", &origin.nyxbot_channel_id);
    document.insert("partition", &origin.partition);
    document.insert("conversation_id", &row.id);
    document.insert("actor_id", &e.actor_id);
    db.collection::<Document>(MESSAGES)
        .update_one(doc! {"_id":id}, doc! {"$setOnInsert":document})
        .upsert(true)
        .session(tx)
        .await?;
    Ok(())
}
