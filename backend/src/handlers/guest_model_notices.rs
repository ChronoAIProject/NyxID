//! Deliver fixed assistant notices without a model turn.
use super::*;
use crate::services::assistant_service_execution::{COLLECTION, readiness_notice};
use crate::services::guild::capacity;

pub(crate) fn due_notices() -> bson::Document {
    let now = bson::DateTime::now();
    doc! {"kind":{"$in":[readiness_notice::KIND,capacity::KIND]},"pending":true,
    "$or":[{"notice_due_at":null},{"notice_due_at":{"$lte":now}}],
    "expires_at":{"$gt":now}}
}

pub(crate) fn notice_order() -> bson::Document {
    // Missing retry dates sort first, including notices from older replicas.
    doc! {"notice_due_at":1,"created_at":1}
}

pub(crate) async fn sweep(state: &AppState) -> AppResult<()> {
    let rows: Vec<bson::Document> = state
        .db
        .collection::<bson::Document>(COLLECTION)
        .find(due_notices())
        .sort(notice_order())
        .limit(25)
        .await?
        .try_collect()
        .await?;
    let mut directory_unavailable = false;
    for notice in rows {
        let Some(_claim) = state.shutdown.background() else {
            break;
        };
        let workspace = notice.get_str("kind").ok() == Some(capacity::KIND);
        let defer = workspace
            && directory_unavailable
            && notice.get_str("reason") == Ok("needs_confirmation");
        let failed = if defer {
            false
        } else if workspace {
            Box::pin(capacity::deliver(
                state,
                &notice,
                &mut directory_unavailable,
            ))
            .await
            .is_err()
        } else {
            Box::pin(deliver(state, &notice)).await.is_err()
        };
        if failed {
            tracing::warn!("Assistant notice deferred");
        }
        if defer || failed {
            // Reused keys can already refer to a newer notice window.
            state
                .db
                .collection::<bson::Document>(COLLECTION)
                .update_one(
                    doc! {"_id":notice.get("_id").cloned(),"pending":true,
                    "created_at":notice.get("created_at").cloned()},
                    vec![doc! {"$set":{"notice_due_at":{"$add":["$$NOW",60_000]}}}],
                )
                .await?;
        }
    }
    Ok(())
}

async fn deliver(state: &AppState, notice: &bson::Document) -> AppResult<()> {
    let owner = notice
        .get_str("user_id")
        .map_err(|_| AppError::Internal("Invalid setup notice".into()))?;
    let agent_id = notice
        .get_str("agent_id")
        .map_err(|_| AppError::Internal("Invalid setup notice".into()))?;
    let id = notice
        .get_str("_id")
        .map_err(|_| AppError::Internal("Invalid setup notice".into()))?;
    let agent =
        match crate::services::assistant_team_service::agent(&state.db, owner, agent_id).await {
            Ok(agent) if agent.destroyed_at.is_none() => agent,
            Ok(_) | Err(AppError::NotFound(_)) => {
                state
                    .db
                    .collection::<bson::Document>(COLLECTION)
                    .update_one(doc! {"_id":id}, doc! {"$set":{"pending":false}})
                    .await?;
                return Ok(());
            }
            Err(error) => return Err(error),
        };
    let home = crate::services::assistant_team_service::home_thread_for(
        &state.db,
        &state.encryption_keys,
        owner,
        &agent,
    )
    .await?;
    let link = crate::services::assistant_links::AssistantPage::AgentDetails {
        agent: &agent.id,
        tab: crate::services::assistant_links::AGENT_DETAILS_GRANTS,
    }
    .url(&state.config.frontend_url);
    let text = format!(
        "{} could not finish model setup for visitors. {}\n\nOpen assistant settings: {link}",
        crate::services::assistant_nyxagent::identifier(&agent.name),
        notice.get_str("fix").unwrap_or(
            "Check the model connection and available credits. Visitor setup retries automatically."
        )
    );
    readiness_notice::in_app(&state.db, notice, &home.id, &text).await?;
    // Each destination has an at-most-once send barrier. A process crash or
    // uncertain platform send never causes automatic duplicate messages.
    let chats: Vec<NyxbotThread> = state
        .db
        .collection::<NyxbotThread>(THREADS)
        .find(doc! {"user_id":owner,"owner_chat":true,"kind":"private"})
        .limit(100)
        .await?
        .try_collect()
        .await?;
    let nyxbot = state
        .db
        .collection::<bson::Document>("assistant_agents")
        .find_one(doc! {"user_id":owner,"kind":"nyxbot"})
        .projection(doc! {"_id":1})
        .await?;
    let nyxbot_id = nyxbot.as_ref().and_then(|r| r.get_str("_id").ok());
    for chat in chats {
        let Some(_claim) = state.shutdown.background() else {
            return Ok(());
        };
        let channel = match load_channel(state, owner, &chat.channel_id).await {
            Ok(channel) => channel,
            Err(AppError::NotFound(_)) => continue,
            Err(error) => return Err(error),
        };
        if channel.status != "active"
            || channel.owner_sender_ids.is_empty()
            || channel.agent_id.as_deref().or(nyxbot_id) != Some(agent_id)
        {
            continue;
        }
        let claimed = state
            .db
            .collection::<bson::Document>(COLLECTION)
            .update_one(
                doc! {"_id":id,"pending":true,"sent_chats":{"$ne":&chat.id}},
                doc! {"$addToSet":{"sent_chats":&chat.id}},
            )
            .await?;
        if claimed.modified_count == 1 {
            let _ = chats::setup_notice(state, owner, &chat.id, &text, id).await;
        }
    }
    state
        .db
        .collection::<bson::Document>(COLLECTION)
        .update_one(doc! {"_id":id}, doc! {"$set":{"pending":false}})
        .await?;
    Ok(())
}
