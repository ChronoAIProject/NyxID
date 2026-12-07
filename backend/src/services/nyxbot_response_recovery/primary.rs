//! Freeze the outbound message before the first marked frame or accepted-answer POST.
use super::*;
use crate::models::accepted_answer::{AcceptedAnswer, AnswerIdentity};
use crate::models::nyxbot_response_read::ResponseRead;
use crate::services::nyxbot_event_record as record;

pub(crate) const READINESS: &str = "nyxbot:accepted-answer-receipts-v1";

impl AcceptedAnswer {
    pub(crate) fn matches_channel(&self, channel: &NyxbotChannel) -> bool {
        channel.status == "active"
            && channel.transport == "gateway"
            && channel.gateway_setup_release_id.is_none()
            && channel.pending_agent_api_key_id.is_none()
            && channel.gateway_channel_id.as_ref() == Some(&self.answer.channel_id)
            && channel.binding_id.as_ref() == Some(&self.answer.binding_id)
            && channel.agent_api_key_id.as_ref() == Some(&self.agent_key_id)
    }
}

impl Payload {
    pub(crate) fn mark_primary(&mut self, answer: &AnswerIdentity) -> AppResult<()> {
        if self.snapshot["id"] != answer.response_id
            || self.snapshot["output"][0]["id"] != answer.item_id
        {
            return Err(unavailable());
        }
        let frame = self
            .frames
            .iter_mut()
            .find(|f| f["type"] == "response.output_item.done" && f["item"]["id"] == answer.item_id)
            .ok_or_else(unavailable)?;
        frame["item"]["cmaeg_delivery"] = json!("primary_v1");
        Ok(())
    }

    pub(crate) fn accepted_request(&self, answer: &AnswerIdentity) -> AppResult<Value> {
        let item = self
            .frames
            .iter()
            .find(|f| {
                f["type"] == "response.output_item.done"
                    && f["item"]["id"] == answer.item_id
                    && f["item"]["cmaeg_delivery"] == "primary_v1"
            })
            .map(|f| &f["item"])
            .ok_or_else(unavailable)?;
        let text = item["content"][0]["text"]
            .as_str()
            .ok_or_else(unavailable)?;
        if self.snapshot["id"] != answer.response_id {
            return Err(unavailable());
        }
        let mut message = json!({"text":text});
        if self
            .frames
            .first()
            .is_some_and(|f| f["response"]["thread_reply"] == true)
        {
            message["thread_reply"] = json!(true);
        }
        Ok(json!({"response_id":answer.response_id,"item_id":answer.item_id,"message":message}))
    }
}

pub(crate) async fn schedule(
    db: &Database,
    event: &str,
    response: &str,
    item: &str,
) -> AppResult<()> {
    db.collection::<Document>(EVENTS).update_one(doc! {"_id":event,
        "accepted_answer.answer.response_id":response,"accepted_answer.answer.item_id":item,
        "accepted_answer.expires_at":{"$gt":bson::DateTime::now()},"accepted_answer.started":null},
        doc! {"$set":{"accepted_answer.started":true,"accepted_answer.due":bson::DateTime::now()}}).await?;
    Ok(())
}

pub(crate) enum Commit<'a> {
    Live(&'a str),
    Late(&'a str),
    Frozen,
}

impl<'a> Commit<'a> {
    fn text(&self) -> AppResult<&'a str> {
        match self {
            Self::Live(text) | Self::Late(text) => Ok(text),
            Self::Frozen => Err(unavailable()),
        }
    }
}

/// Mapped turns keep their command and frozen thread on the event. Stored
/// turns keep their bytes on the existing gateway response. Both choose the
/// winning encrypted body before a caller can submit it.
pub(crate) async fn committed(
    db: &Database,
    keys: &EncryptionKeys,
    channel: &NyxbotChannel,
    event: &NyxbotEvent,
    accepted: &AcceptedAnswer,
    commit: Commit<'_>,
) -> AppResult<Payload> {
    let answer = &accepted.answer;
    if !accepted.matches_channel(channel)
        || answer.event_id != event.event_id
        || event.turn_id.is_none()
        || accepted.expires_at <= Utc::now()
    {
        return Err(AppError::Forbidden("Answer authority changed".into()));
    }
    let events = db.collection::<Document>(EVENTS);
    let filter = doc! {"_id":&event.id,"channel_id":&channel.id,"user_id":&channel.user_id,
    "turn_id":&event.turn_id,"accepted_answer.answer.response_id":&answer.response_id,
    "accepted_answer.expires_at":{"$gt":bson::DateTime::now()}};
    let raw = events
        .find_one(filter.clone())
        .projection(doc! {"gateway_response_id":1,"response_read":1,"response_reply":1})
        .await?
        .ok_or_else(unavailable)?;
    if raw.get_str("gateway_response_id").is_ok() {
        let mut stored = load(db, channel, &answer.response_id)
            .await?
            .filter(|r| r.event_key == event.id)
            .ok_or_else(unavailable)?;
        if !stored.terminal {
            finish(db, keys, &stored, Some(commit.text()?), false).await?;
            stored = load(db, channel, &answer.response_id)
                .await?
                .ok_or_else(unavailable)?;
        }
        return payload(keys, &stored).await;
    }
    let read: ResponseRead = bson::from_document(
        raw.get_document("response_read")
            .map_err(|_| unavailable())?
            .clone(),
    )
    .map_err(|_| unavailable())?;
    let command = read
        .commands
        .first()
        .filter(|c| c.response_id == answer.response_id)
        .ok_or_else(unavailable)?;
    let thread = read.thread_reply.ok_or_else(unavailable)?;
    if read.version != 1 || read.binding_id != channel.binding_id || read.expires_at <= Utc::now() {
        return Err(unavailable());
    }
    let reply: ReplyPayload = if let Some(value) = raw.get("response_reply") {
        if matches!(commit, Commit::Live(_)) {
            return Err(unavailable());
        }
        bson::from_bson(value.clone()).map_err(|_| unavailable())?
    } else {
        let mut body = Payload::new(
            &answer.response_id,
            &read.conversation_id,
            command.metadata.clone(),
        );
        if thread {
            body.snapshot["thread_reply"] = json!(true);
            body.frames[0]["response"]["thread_reply"] = json!(true);
        }
        body.finish_text(Some(commit.text()?), false);
        body.mark_primary(answer)?;
        let reply = ReplyPayload {
            version: 1,
            response_id: answer.response_id.clone(),
            context_version: record::version(keys),
            ciphertext: record::seal(
                keys,
                &event.id,
                &event.user_id,
                &[record::REPLY, &channel.id, &answer.response_id],
                &body.encoded()?,
            )
            .await?,
        };
        let mut exact = filter.clone();
        exact.extend(
            doc! {"response_read.thread_reply":thread,"response_read.binding_id":&answer.binding_id,
            "response_read.commands.0.response_id":&answer.response_id,"response_reply":null},
        );
        let mut fields = doc! {"response_reply":bson::to_bson(&reply).map_err(|_|unavailable())?};
        if matches!(commit, Commit::Live(_)) {
            exact.extend(doc! {"delivery.version":1, "delivery.state":"waiting",
            "delivery.stream_deadline":{"$gt":bson::DateTime::now()}});
            fields.extend(doc! {"delivery.state":"streamed","status":"completed",
            "accepted_answer.started":true,"accepted_answer.due":bson::DateTime::now()});
        }
        let update = doc! {"$set":fields};
        let changed = if matches!(commit, Commit::Live(_))
            && event
                .conversation_id
                .as_deref()
                .is_some_and(crate::services::channel_guest_access::is_hosted_conversation)
        {
            crate::services::channel_guest_access::claim_hosted_delivery(db, event, exact, update)
                .await?
        } else {
            events.update_one(exact, update).await?.modified_count == 1
        };
        if changed {
            return Ok(body);
        }
        if matches!(commit, Commit::Live(_)) {
            return Err(unavailable());
        }
        let winner = events
            .find_one(filter)
            .projection(doc! {"response_reply":1})
            .await?
            .ok_or_else(unavailable)?;
        bson::from_document(
            winner
                .get_document("response_reply")
                .map_err(|_| unavailable())?
                .clone(),
        )
        .map_err(|_| unavailable())?
    };
    if reply.version != 1 || reply.response_id != answer.response_id {
        return Err(unavailable());
    }
    event_reply(keys, &event.id, channel, &answer.response_id, &reply).await
}
