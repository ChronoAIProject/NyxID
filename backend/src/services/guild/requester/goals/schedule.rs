use super::*;
use crate::{
    models::{nyxbot_channel, trigger, trigger_run, trigger_schedule::DeliverTo},
    services::trigger_schedule::{continuation, date},
};

pub(super) async fn binding(
    db: &Database,
    chat: &ChatAuthority,
    thread: &AssistantConversation,
    run_id: &str,
) -> AppResult<String> {
    let turn = thread.active_turn.as_ref().ok_or_else(invalid)?;
    if chat.guild.is_some()
        || chat.org_agent_access.is_some()
        || !private_context(thread, chat, thread.automation_thread)
        || thread.guild_run_id.is_some()
        || thread.guild_continuation.is_some()
        || thread.channel.is_some()
        || thread.group_request_id.is_some()
        || turn.origin != TurnOrigin::Trigger
        || turn.guild.is_some()
        || turn.asked_from.is_some()
        || turn.channel_context.is_some()
        || turn.channel_event_id.is_some()
        || turn.automation_work != chat.automation_work
        || !delegated::active(db, &chat.user_id).await?
    {
        return Err(invalid());
    }
    let run = db
        .collection::<trigger_run::TriggerRun>(trigger_run::COLLECTION_NAME)
        .find_one(doc! {
            "_id":run_id, "user_id":&chat.user_id, "source":"schedule",
            "thread_id":&thread.id, "turn_id":&turn.turn_id,
            "agent_id":&chat.agent_id, "configured_agent_id":&chat.agent_id,
            "org_specialist_owner_id":null, "outcome":"started", "finished_at":null,
            "terminal_result_recorded":{"$ne":true}, "result_claimed":{"$ne":true}
        })
        .await?
        .ok_or_else(invalid)?;
    match (&run.coordinator, &turn.automation_work) {
        (None, None) => {}
        (Some(state), Some(work))
            if state.protocol == 2
                && !state.closed
                && !continuation::expired(&run, Utc::now())
                && *work == continuation::context(&run, &thread.id) => {}
        _ => return Err(invalid()),
    }
    let generation = date(run.trigger_generation.ok_or_else(invalid)?);
    db.collection::<Document>(trigger::COLLECTION_NAME)
        .find_one(doc! {
            "_id":&run.trigger_id, "user_id":&chat.user_id, "source":"schedule",
            "status":"active", "updated_at":generation, "delivery.type":"assistant",
            "delivery.agent_id":&chat.agent_id, "assistant_target_owner.owner_id":&chat.user_id,
            "assistant_target_owner.agent_id":&chat.agent_id
        })
        .projection(doc! {"_id":1})
        .await?
        .ok_or_else(invalid)?;
    if let DeliverTo::Chat { chat_id } = &run.deliver_to {
        db.collection::<Document>(nyxbot_channel::THREADS_COLLECTION_NAME)
            .find_one(doc! {
                "_id":chat_id, "user_id":&chat.user_id, "owner_chat":true, "kind":"private"
            })
            .projection(doc! {"_id":1})
            .await?
            .ok_or_else(invalid)?;
    }
    Ok(format!(
        "schedule:{run_id}:{}:{}",
        run.trigger_id,
        generation.timestamp_millis()
    ))
}
