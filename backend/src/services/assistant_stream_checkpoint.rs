//! Coalesced, turn-fenced recovery of text already made safe by the relay.
use std::time::Duration;

use mongodb::{
    Database,
    bson::{self, doc},
};
use serde_json::Value;
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;

use crate::errors::AppResult;
use crate::models::assistant_conversation::{
    ActiveTurn, AssistantConversation, COLLECTION_NAME, StreamReply,
};

#[cfg(test)]
tokio::task_local! {
    pub(crate) static CHECKPOINT_WRITES: tokio::sync::mpsc::UnboundedSender<bool>;
    pub(crate) static BEFORE_CHECKPOINT_WRITE: std::sync::Arc<dyn Fn(StreamReply)->futures::future::BoxFuture<'static,()>+Send+Sync>;
}

/// Validate the complete saved snapshot, including ordinary/retained proof
/// compatibility. Callers withhold the whole reply, including replay cursors.
pub(crate) fn matches_snapshot(
    row: &AssistantConversation,
    turn: &ActiveTurn,
    reply: &StreamReply,
) -> bool {
    window_matches_snapshot(row, turn)
        && (!super::execution_permission_dispatch::proposals::retained_turn(row) || {
            let key = turn
                .restart_admission
                .as_ref()
                .and_then(|source| source.window.as_ref())
                .map(|window| window.key.as_str());
            let producing_key = reply.window_key.as_deref().or_else(|| {
                reply
                    .upstream
                    .as_ref()
                    .map(|cursor| cursor.window_key.as_str())
            });
            producing_key == key
                && reply.upstream.as_ref().is_none_or(|cursor| {
                    Some(cursor.window_key.as_str()) == key
                        && turn.running_response.as_ref().is_none_or(|response| {
                            response.response_id == cursor.response_id
                                && response.credential_api_key_id == row.credential_api_key_id
                        })
                })
        })
        && super::execution_permission_dispatch::proposals::checkpoint_identity(row, turn)
            .is_ok_and(|expected| expected == reply.retained_authority)
}

pub(crate) fn window_matches_snapshot(row: &AssistantConversation, turn: &ActiveTurn) -> bool {
    turn.restart_admission
        .as_ref()
        .is_none_or(|admission| !admission.retained_recovery_unavailable)
        && turn
            .restart_admission
            .as_ref()
            .and_then(|admission| admission.window.as_ref())
            .is_none_or(|window| {
                super::execution_permission_dispatch::proposals::window_identity(
                    row,
                    turn,
                    &window.key,
                )
                .is_ok_and(|expected| expected == window.retained_authority)
            })
}

pub(crate) fn reply_for_snapshot<'a>(
    row: &AssistantConversation,
    turn: &'a ActiveTurn,
) -> Option<&'a StreamReply> {
    turn.reply
        .as_ref()
        .filter(|reply| matches_snapshot(row, turn, reply))
}

pub(crate) fn observe(reply: &mut StreamReply, event: &Value) {
    let cursor = event["cursor"].as_i64().unwrap_or(0);
    if event["block_id"].as_str() != Some(&reply.block_id) || cursor <= reply.cursor {
        return;
    }
    match event["event"].as_str() {
        Some("block.delta") => {
            if let Some(text) = event["text"].as_str() {
                reply.text.push_str(text);
            }
        }
        Some("block.completed") => {
            if let Some(text) = event["block"]["text"].as_str() {
                reply.text = text.into();
            }
        }
        _ => return,
    }
    reply.cursor = cursor;
}

#[cfg(test)]
pub(crate) fn start(
    db: Database,
    worker_filter: bson::Document,
    message_id: String,
    block_id: String,
) -> (watch::Sender<StreamReply>, AbortOnDropHandle<()>) {
    start_inner(db, worker_filter, message_id, block_id, None, None)
}

pub(crate) fn start_owned(
    db: Database,
    row: &AssistantConversation,
    message_id: String,
    block_id: String,
) -> AppResult<(watch::Sender<StreamReply>, AbortOnDropHandle<()>)> {
    let identity = super::execution_permission_dispatch::proposals::checkpoint_identity(
        row,
        row.active_turn
            .as_ref()
            .ok_or(crate::errors::AppError::AssistantTurnRequired)?,
    )?;
    let filter = super::assistant_nyxagent::WorkerFence::capture(row)?.filter();
    let retained = identity.as_ref().map(|_| row.clone());
    Ok(start_inner(
        db, filter, message_id, block_id, retained, identity,
    ))
}

fn start_inner(
    db: Database,
    worker_filter: bson::Document,
    message_id: String,
    block_id: String,
    retained: Option<AssistantConversation>,
    identity: Option<String>,
) -> (watch::Sender<StreamReply>, AbortOnDropHandle<()>) {
    #[cfg(test)]
    let writes = CHECKPOINT_WRITES.try_with(Clone::clone).ok();
    #[cfg(test)]
    let before_write = BEFORE_CHECKPOINT_WRITE.try_with(Clone::clone).ok();
    let (sender, mut receiver) = watch::channel(StreamReply {
        window_key: retained
            .as_ref()
            .and_then(|row| row.active_turn.as_ref())
            .and_then(|turn| turn.restart_admission.as_ref())
            .and_then(|source| source.window.as_ref())
            .map(|window| window.key.clone()),
        retained_authority: identity,
        upstream: None,
        message_id,
        block_id,
        cursor: 0,
        text: String::new(),
    });
    let task = AbortOnDropHandle::new(crate::services::shutdown::process().spawn_worker(
        async move {
            let collection = db.collection::<bson::Document>(COLLECTION_NAME);
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut saved_cursor = 0;
            loop {
                tick.tick().await;
                let reply = receiver.borrow_and_update().clone();
                if reply.cursor <= saved_cursor {
                    continue;
                }
                if retained.is_some() && reply.upstream.as_ref().is_some_and(|cursor| {
                    reply.window_key.as_deref().is_some_and(|key| key != cursor.window_key)
                }) {
                    saved_cursor = reply.cursor;
                    continue;
                }
                let Ok(value) = bson::to_bson(&reply) else {
                    continue;
                };
                #[cfg(test)]
                if let Some(before_write)=&before_write {before_write(reply.clone()).await;}
                let mut filter = worker_filter.clone();
                filter.extend(doc! {"active_turn.stop_requested": false,
                "$or": [
                    {"active_turn.reply.cursor": {"$exists": false}},
                    {"active_turn.reply.cursor": {"$lt": reply.cursor}}
                ]});
                if retained.is_some() || reply.window_key.is_some() {
                    let producing_key = reply.window_key.as_deref().or_else(|| reply.upstream.as_ref().map(|cursor| cursor.window_key.as_str()));
                    if let Some(key) = producing_key {
                        filter.insert("active_turn.restart_admission.window.key", key);
                    } else {
                        filter.insert("active_turn.restart_admission.window", bson::Bson::Null);
                    }
                    if let Some(cursor) = &reply.upstream {
                        filter.insert("$and", vec![doc! {"$or": [
                            {"active_turn.running_response": null},
                            {"active_turn.running_response.response_id": &cursor.response_id},
                        ]}]);
                    }
                }
                let write = async {
                    if let Some(row) = &retained {
                        let context = (&db, row, &filter, &value);
                        super::transaction_service::run_db_only(
                            &db,
                            &context,
                            |session, (db, row, filter, value)| {
                                Box::pin(async move {
                                    super::execution_permission_dispatch::proposals::fence_checkpoint(
                                        db, session, row,
                                    )
                                    .await?;
                                    Ok(db.collection::<bson::Document>(COLLECTION_NAME)
                                        .update_one(
                                            (*filter).clone(),
                                            doc! {"$set": {"active_turn.reply": (*value).clone()}},
                                        )
                                        .session(session)
                                        .await?)
                                })
                            },
                        )
                        .await
                    } else {
                        Ok(collection.update_one(filter, doc! {"$set": {"active_turn.reply": value}}).await?)
                    }
                };
                let result: Result<AppResult<mongodb::results::UpdateResult>, _> =
                    tokio::time::timeout(Duration::from_secs(2), write).await;
                #[cfg(test)]
                if let Some(writes) = &writes {
                    let _ = writes.send(matches!(&result, Ok(Ok(result)) if result.matched_count == 1));
                }
                match result {
                    Ok(Ok(result)) if result.matched_count == 0 => {
                        if retained.is_some() || reply.window_key.is_some() || reply.upstream.is_some() && saved_cursor == 0 {
                            saved_cursor = reply.cursor;
                        } else {
                            break;
                        }
                    }
                    Ok(Ok(_)) => saved_cursor = reply.cursor,
                    Ok(Err(error)) if error.is_forbidden() || matches!(error, crate::errors::AppError::NotFound(_)) => break,
                    // Keep the latest text and retry; checkpoint outages cannot stall tokens.
                    _ => {}
                }
            }
        },
    ));
    (sender, task)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn checkpoints_recover_unicode_and_authoritative_text_without_duplicate_deltas() {
        let mut reply = StreamReply {
            window_key: None,
            retained_authority: None,
            upstream: None,
            message_id: "message".into(),
            block_id: "block".into(),
            cursor: 0,
            text: String::new(),
        };
        for event in [
            json!({"event":"block.delta", "block_id":"block", "cursor":4, "text":"Hello 界"}),
            json!({"event":"block.delta", "block_id":"other", "cursor":5, "text":"wrong block"}),
            json!({"event":"block.delta", "block_id":"block", "cursor":4, "text":"duplicate"}),
        ] {
            observe(&mut reply, &event);
        }
        assert_eq!(reply.text, "Hello 界");
        observe(
            &mut reply,
            &json!({"event":"block.completed", "block_id":"block", "cursor":6, "block":{"text":"Revised answer 🌏"}}),
        );
        assert_eq!(reply.text, "Revised answer 🌏");
        assert_eq!(reply.cursor, 6);
    }

    #[tokio::test]
    async fn checkpoints_are_durable_coalesced_and_cannot_recreate_a_settled_turn() {
        let Some(db) = crate::test_utils::connect_test_database("stream_checkpoint").await else {
            return;
        };
        let collection = db.collection::<bson::Document>(COLLECTION_NAME);
        collection.insert_one(doc! {"_id":"conversation", "user_id":"owner", "active_turn":{"turn_id":"turn", "stop_requested":false}}).await.unwrap();
        let (sender, task) = start(
            db.clone(),
            doc! {"_id":"conversation", "user_id":"owner", "active_turn.turn_id":"turn"},
            "message".into(),
            "block".into(),
        );
        for cursor in 1..=100 {
            sender.send_modify(|reply| observe(reply, &json!({"event":"block.delta", "block_id":"block", "cursor":cursor, "text":"界"})));
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let row = collection
                    .find_one(doc! {"_id":"conversation"})
                    .await
                    .unwrap()
                    .unwrap();
                if let Ok(reply) = row
                    .get_document("active_turn")
                    .unwrap()
                    .get_document("reply")
                {
                    assert_eq!(reply.get_i64("cursor").unwrap(), 100);
                    assert_eq!(reply.get_str("text").unwrap(), "界".repeat(100));
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        collection
            .update_one(
                doc! {"_id":"conversation"},
                doc! {"$set":{"active_turn":{"turn_id":"next", "stop_requested":false}}},
            )
            .await
            .unwrap();
        sender.send_modify(|reply| {
            observe(
                reply,
                &json!({"event":"block.delta", "block_id":"block", "cursor":101, "text":"late"}),
            )
        });
        tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap();
        let row = collection
            .find_one(doc! {"_id":"conversation"})
            .await
            .unwrap()
            .unwrap();
        assert!(
            !row.get_document("active_turn")
                .unwrap()
                .contains_key("reply")
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn checkpoints_reject_wrong_owners_and_stopped_turns() {
        let Some(db) = crate::test_utils::connect_test_database("checkpoint_fence").await else {
            return;
        };
        let collection = db.collection::<bson::Document>(COLLECTION_NAME);
        for (id, owner, stopped) in [
            ("wrong-owner", "someone-else", false),
            ("stopped", "owner", true),
        ] {
            collection.insert_one(doc! {"_id":id, "user_id":owner, "active_turn":{"turn_id":"turn", "stop_requested":stopped}}).await.unwrap();
            let (sender, task) = start(
                db.clone(),
                doc! {"_id":id, "user_id":"owner", "active_turn.turn_id":"turn"},
                "message".into(),
                "block".into(),
            );
            sender.send_modify(|reply| {
                reply.cursor = 1;
                reply.text = "safe text".into();
            });
            tokio::time::timeout(Duration::from_secs(3), task)
                .await
                .unwrap()
                .unwrap();
            let row = collection.find_one(doc! {"_id":id}).await.unwrap().unwrap();
            assert!(
                !row.get_document("active_turn")
                    .unwrap()
                    .contains_key("reply")
            );
        }
        db.drop().await.unwrap();
    }
}
