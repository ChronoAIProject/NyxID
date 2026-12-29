//! A standing employee can speak first only on the successful creation path.
use super::*;
use crate::models::{assistant_acknowledgement, assistant_message};
use mongodb::bson::{Document, doc};

pub(super) fn chat_url(state: &AppState, id: &str) -> String {
    crate::services::assistant_links::AssistantPage::Conversation { conversation: id }
        .url(&state.config.frontend_url)
}

// A model can flag the ongoing role but cannot substitute an event, setup
// task, group message or another person's request for the owner's input.
pub(super) async fn require_owner_request(
    state: &AppState,
    chat: &ChatAuthority,
    args: &Value,
) -> AppResult<()> {
    let invalid = || {
        AppError::ValidationError(
            "Only a direct personal request to NyxBot can start a standing employee.".into(),
        )
    };
    if !chat.is_orchestrator()
        || !chat.turn_live
        || chat.turn_stopped
        || chat.guest
        || chat.guild.is_some()
        || chat.invocation_controlled
        || chat.invocation_id.is_some()
        || chat.collaboration_thread
        || chat.execution_group_id.is_some()
        || chat.execution_voice_task
        || chat.voice_parent_conversation_id.is_some()
        || chat.org_agent_access.is_some()
        || chat.platform_thread
        || chat.channel_adapter_origin.is_some()
        || chat.automation_work.is_some()
        || chat.confirmation_policy.is_some()
    {
        return Err(invalid());
    }
    // The ordinary action gate below still verifies and consumes the exact
    // arguments. Here we need the original turn even on a card continuation.
    let request = if let Some(id) = args["acknowledgement_id"].as_str() {
        let filter = doc! {
            "_id":id, "user_id":&chat.user_id, "conversation_id":&chat.conversation_id,
            "api_key_id":&chat.api_key_id, "tool_name":"nyxid__spawn_subagent", "kind":"action",
        };
        let card = state
            .db
            .collection::<Document>(assistant_acknowledgement::COLLECTION_NAME)
            .find_one(filter)
            .projection(doc! {"requested_turn_id":1})
            .await?
            .ok_or_else(invalid)?;
        card.get_str("requested_turn_id")
            .map_err(|_| invalid())?
            .to_owned()
    } else {
        chat.turn_id.clone().ok_or_else(invalid)?
    };
    state
        .db
        .collection::<Document>(assistant_message::COLLECTION_NAME)
        .find_one(
            doc! {"user_id":&chat.user_id,"conversation_id":&chat.conversation_id,
            "turn_id":request,"role":"user","author":"owner","steering":null,
            "origin":{"$in":["user","channel"]}},
        )
        .projection(doc! {"_id":1})
        .await?
        .ok_or_else(invalid)?;
    Ok(())
}

// Creation committed already. Preserve the home and the creation receipt
// on every failure, including a busy pool or uncertain start.
pub(super) async fn introduce(
    state: &AppState,
    agent: &AssistantAgent,
    home: &AssistantConversation,
) -> Value {
    let owner = agent.user_id.as_str();
    let credit = crate::services::assistant_credit_notice::web(
        state,
        owner,
        &agent.id,
        Some(&home.id),
        None,
    )
    .await
    .and_then(|s| s.positive_credits);
    let status = match credit {
        Some(true) => {
            let limit = team_pool_limit(state, owner).await;
            let mut start = event_turn(&home.id);
            start.origin = TurnOrigin::Orchestrator;
            start.agent_id = Some(agent.id.clone());
            match start_server_turn(state, owner, start, Pool::Team { owner, limit }).await {
                Ok(Started::Turn { .. }) => "started",
                Ok(Started::Busy) => "chat_already_started",
                Ok(Started::PoolFull) => "pool_full",
                Err(_) => "start_unconfirmed",
            }
        }
        Some(false) => "no_credits",
        None => "credits_unverified",
    };
    json!({"status":status,"kind":"introduction",
        "note":"The employee exists. Give the person the named chat link and this status. Started means pending. Never recreate, retry or ask the work questions yourself."})
}
