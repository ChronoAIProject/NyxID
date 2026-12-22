//! Passive transcript entries never acquire a turn or an execution credential.
use crate::{
    errors::{AppError, AppResult},
    models::{
        assistant_conversation::COLLECTION_NAME as CONVERSATIONS,
        assistant_message::{AssistantMessage, COLLECTION_NAME as MESSAGES},
        nyxbot_channel::{
            COLLECTION_NAME as CHANNELS, NyxbotChannel, NyxbotThread,
            THREADS_COLLECTION_NAME as THREADS,
        },
    },
};
use bson::{Document, doc};
use futures::TryStreamExt;
use mongodb::Database;
use serde_json::{Value, json};

pub(crate) const READINESS: &str = "channel:listen-forward-v1";

pub(crate) async fn require_ready(db: &Database) -> AppResult<()> {
    super::security_readiness_service::require_serving(db, READINESS).await
}

pub(crate) fn enabled(row: &NyxbotChannel, chat: &NyxbotThread) -> bool {
    chat.listen_only.or(row.listen_only).unwrap_or(false)
}

pub(crate) async fn suppressed(db: &Database, channel: &str, partition: &str) -> AppResult<bool> {
    let row = db
        .collection::<Document>(CHANNELS)
        .find_one(doc! {"_id":channel})
        .projection(doc! {"listen_only":1})
        .await?;
    let chat = db
        .collection::<NyxbotThread>(THREADS)
        .find_one(doc! {"channel_id":channel,"partition":partition})
        .await?;
    let chat = if let Some(id) = chat
        .as_ref()
        .and_then(|c| c.follow.settings_chat_id.as_ref())
    {
        db.collection::<NyxbotThread>(THREADS)
            .find_one(doc! {"_id":id,"channel_id":channel})
            .await?
    } else {
        chat
    };
    Ok(chat
        .and_then(|c| c.listen_only)
        .or_else(|| row?.get_bool("listen_only").ok())
        .unwrap_or(false))
}

pub(crate) fn attachment_note(values: &Value) -> String {
    let mut note = String::new();
    for item in values.as_array().into_iter().flatten().take(10) {
        let bounded = |keys: &[&str]| {
            keys.iter()
                .find_map(|k| item[*k].as_str())
                .unwrap_or("unknown")
                .chars()
                .filter(|c| !c.is_control())
                .take(128)
                .collect::<String>()
        };
        let size = item["size"]
            .as_u64()
            .or_else(|| item["size_bytes"].as_u64())
            .map_or_else(|| "unknown".into(), |n| n.to_string());
        note.push_str(&format!(
            "\n[attachment {} | {} | {} bytes]",
            bounded(&["file_name", "filename", "name"]),
            bounded(&["mime_type", "content_type", "type", "kind"]),
            size
        ));
    }
    note
}

pub(crate) async fn append(
    db: &Database,
    row: &NyxbotChannel,
    chat: &NyxbotThread,
    event: &str,
    guest: bool,
    text: &str,
) -> AppResult<()> {
    let now = bson::DateTime::now();
    let conversation = chat
        .conversation_id
        .as_deref()
        .ok_or_else(|| AppError::Conflict("Missing channel transcript".into()))?;
    let message_id = uuid::Uuid::new_v4().to_string();
    let mut entry = doc! {"_id":&message_id,"user_id":&row.user_id,"conversation_id":conversation,
    "turn_id":&message_id,"role":"user","author":if guest {"guest"}else{"owner"},
    "origin":"channel","via":&row.platform,"status":"completed","created_at":now,
    "text":text.chars().take(12000).collect::<String>(),"listen_chat_id":&chat.id,
    "listen_event":event,"activities":[],"attachments":[],"activity_total":0_i64};
    let filter = doc! {"_id":conversation,"user_id":&row.user_id,"channel.nyxbot_channel_id":&row.id,
    "channel.partition":&chat.partition};
    let agent = chat.agent_id.as_deref().or(row.agent_id.as_deref());
    let owner = row
        .org_specialist
        .as_ref()
        .map_or(row.user_id.as_str(), |binding| &binding.org_id);
    let initial = doc! {"title":chat.title.as_deref().unwrap_or(&row.bot_label),
    "agent_id":agent,"credential_api_key_id":"",
    "channel.platform":&row.platform,"created_at":now,"access_mode":"full",
    "pending_events":[],"event_streak":0_i64,"learning_epoch":0_i64};
    entry.insert("seq", 0_i64);
    bson::from_document::<AssistantMessage>(entry.clone())
        .map_err(|_| AppError::Internal("Invalid listen entry".into()))?;
    super::transaction_service::run_db_only(db,&(db,filter,initial,entry,owner,agent),move |tx,(db,filter,initial,entry,owner,agent)|Box::pin(async move {
        let messages=db.collection::<Document>(MESSAGES);
        if messages.find_one(doc!{"conversation_id":entry.get("conversation_id"),"listen_event":entry.get("listen_event")})
            .session(&mut *tx).await?.is_some(){return Ok(())}
        let conversations = db.collection::<Document>(CONVERSATIONS);
        let mut update = doc!{"$inc":{"message_count":1_i64},"$set":{"updated_at":now}};
        let existing = conversations.find_one_and_update(filter.clone(), update.clone())
            .return_document(mongodb::options::ReturnDocument::After).session(&mut *tx).await?;
        let thread = if let Some(thread) = existing {
            thread
        } else {
            use super::assistant_nyxagent::{ThreadDefaults, thread_model};
            let mut initial = initial.clone();
            if let Some(defaults) = ThreadDefaults::load(db, tx, owner, *agent).await? {
                initial.insert("role", bson::to_bson(&defaults.role()).expect("agent role"));
                initial.insert("model", thread_model(None, &defaults.model));
                initial.insert("model_choice", defaults.model_choice);
                initial.insert("reasoning_effort", defaults.reasoning_effort);
            } else if agent.is_none() {
                initial.insert("role", "orchestrator");
                initial.insert("model", super::assistant_nyxagent::DEFAULT_MODEL);
            } else {
                return Err(AppError::NotFound("Agent not found".into()));
            }
            update.insert("$setOnInsert", initial);
            conversations.find_one_and_update(filter.clone(), update)
                .upsert(true).return_document(mongodb::options::ReturnDocument::After).session(&mut *tx).await?
                .ok_or_else(||AppError::Conflict("Missing transcript".into()))?
        };
        let mut line=entry.clone();
        line.insert("seq",thread.get("message_count").cloned().ok_or_else(||AppError::Conflict("Missing transcript sequence".into()))?);
        messages.insert_one(line).session(tx).await?;
        Ok(())
    })).await
}

pub(crate) const DEFAULT_HOURS: i64 = 24;
pub(crate) const MAX_HOURS: i64 = 168;
const PAGE_SIZE: usize = 20;
const PAGE_CHARS: usize = 8_000;

#[derive(Default)]
pub(crate) struct Page {
    pub messages: Vec<Value>,
    pub before: Option<i64>,
    pub more: bool,
}

pub(crate) async fn recent(
    db: &Database,
    chat: &NyxbotThread,
    before: Option<i64>,
    hours: Option<i64>,
) -> AppResult<Page> {
    let hours = hours.unwrap_or(DEFAULT_HOURS);
    if !(1..=MAX_HOURS).contains(&hours) || before.is_some_and(|seq| seq < 1) {
        return Err(AppError::ValidationError(
            "Invalid chat history window or cursor".into(),
        ));
    }
    let mut page = Page::default();
    let Some(id) = &chat.conversation_id else {
        return Ok(page);
    };
    let cutoff = bson::DateTime::from_chrono(chrono::Utc::now() - chrono::Duration::hours(hours));
    let mut filter = doc! {
        "conversation_id": id, "user_id": &chat.user_id, "listen_chat_id": &chat.id,
        "created_at": {"$gte": cutoff},
    };
    if let Some(seq) = before {
        filter.insert("seq", doc! {"$lt": seq});
    }
    let mut cursor = db
        .collection::<AssistantMessage>(MESSAGES)
        .find(filter)
        .sort(doc! {"seq": -1})
        .limit((PAGE_SIZE + 1) as i64)
        .await?;
    let mut remaining = PAGE_CHARS;
    while let Some(line) = cursor.try_next().await? {
        // A sequence cursor cannot resume partway through a message.
        if page.messages.len() == PAGE_SIZE
            || (!page.messages.is_empty() && line.text.chars().count() > remaining)
        {
            page.more = true;
            break;
        }
        let text = line.text.chars().take(remaining).collect::<String>();
        remaining -= text.chars().count();
        page.before = Some(line.seq);
        page.messages.push(json!({
            "seq": line.seq, "at": line.created_at, "author": line.author,
            "text": text, "truncated": text.len() < line.text.len(),
        }));
    }
    page.messages.reverse();
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listen_only_attachment_keeps_metadata_without_download_handles() {
        let value = json!([{"filename":"receipt.pdf","mime_type":"application/pdf","size":110,"download_url":"secret","file_key":"key"}]);
        assert_eq!(
            attachment_note(&value),
            "\n[attachment receipt.pdf | application/pdf | 110 bytes]"
        );
    }
}
