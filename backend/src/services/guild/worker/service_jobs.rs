//! A service job stays on its original key, thread and turn. Only an
//! authenticated continuation can change its local run receipt.
mod continuation;
use super::*;
use crate::models::async_service_operation::{AsyncServiceOperation, COLLECTION_NAME as WATCHES};
use crate::services::async_service_operation as operations;
pub(in crate::services::guild) use continuation::recheck;
pub(super) use continuation::{briefing, checkpoint, require_support, take_over};
pub(crate) use continuation::{delivery_access, with_poll_access};
use futures::TryStreamExt;
use mongodb::ClientSession;
use serde_json::json;

fn source(row: &Run) -> Document {
    doc! {"user_id":&row.user_id,"agent_id":&row.agent_id,"conversation_id":&row.conversation_id,
    "turn_id":{"$in":row.turn_id.iter().chain(&row.previous_turns).chain(&row.child_turns).collect::<Vec<_>>()},
    "workspace_run_id":&row.id,"workspace_owner":null,"workspace_parent":null}
}

fn pending(row: &Run) -> Document {
    let mut filter = source(row);
    filter.extend(doc! {"state":{"$in":["submitting","waiting","ready","queued"]},"workspace_result_turn":null});
    filter
}

/// The turn transaction fences concurrent reservations on the conversation.
/// Keep references across a wake even if TTL removes the watch in the meantime.
pub(super) async fn settle(
    db: &Database,
    tx: &mut ClientSession,
    row: &Run,
    thread: &AssistantConversation,
    result: &engine::TurnResult,
) -> AppResult<()> {
    let turn = thread.active_turn.as_ref().ok_or_else(invalid)?;
    if !row.owner_kind.is_person()
        || row.reason.is_some()
        || row.round >= limits::SYNTHESIS_ROUNDS
        || turn.stop_requested
        || result.error.is_some()
        || (!row.has_children
            && !result.text.trim().is_empty()
            && remote::blocked(&result.text).is_none())
    {
        return Ok(());
    }
    let mut filter = pending(row);
    filter.insert("api_key_id", &thread.credential_api_key_id);
    let mut cursor = db
        .collection::<Document>(WATCHES)
        .find(filter)
        .projection(doc! {"_id":1})
        .limit(operations::MAX_CONVERSATION as i64 + 1)
        .session(&mut *tx)
        .await?;
    let mut ids = row.service_jobs.clone();
    while let Some(w) = cursor.next(&mut *tx).await.transpose()? {
        let id = w.get_str("_id").map_err(|_| invalid())?;
        if !ids.iter().any(|v| v == id) {
            ids.push(id.to_owned());
        }
    }
    if ids.is_empty() {
        return Ok(());
    }
    if ids.len() > operations::MAX_CONVERSATION as usize {
        return Err(invalid());
    }
    jobs(db)
        .update_one(
            doc! {"_id":&row.id,"phase":"settled"},
            vec![
                doc! {"$set":{"has_children":true,"parked":"$_id","service_jobs":{"$literal":ids},
                "wait_signal":{"$concat":["$workspace_id","/jobs"]},
                "deadline":{"$add":["$$NOW",limits::CHILD_WAIT.num_milliseconds()]},
                "due_at":"$lease_until"}},
                store::schedule(),
            ],
        )
        .session(tx)
        .await?;
    Ok(())
}

/// A local transition has no Guild event position. Use the same coalesced
/// workspace invalidation as other local waits, including across replicas.
pub(crate) async fn notify(db: &Database, watch: &AsyncServiceOperation) -> AppResult<()> {
    if let Some(run) = &watch.workspace_run_id {
        jobs(db).update_one(doc!{"_id":run,"$or":[{"phase":"settled","has_children":true},{"phase":"waiting","reason":authorization::WAIT}],
            "service_jobs":&watch.id,
            "user_id":&watch.user_id,"agent_id":&watch.agent_id,"conversation_id":&watch.conversation_id},
            vec![doc!{"$set":{"wait_signal":{"$concat":["$workspace_id","/jobs/",&watch.id]}}}]).await?;
    }
    Ok(())
}

async fn thread_key(db: &Database, row: &Run) -> AppResult<String> {
    let thread = db.collection::<Document>(assistant_conversation::COLLECTION_NAME)
        .find_one(doc!{"_id":&row.conversation_id,"guild_run_id":&row.id,"user_id":&row.user_id,"agent_id":&row.agent_id})
        .projection(doc!{"credential_api_key_id":1}).await?.ok_or_else(invalid)?;
    Ok(thread
        .get_str("credential_api_key_id")
        .map_err(|_| invalid())?
        .to_owned())
}

#[derive(Default)]
pub(in crate::services::guild) struct Batch {
    pub results: Vec<String>,
    pub open: Vec<serde_json::Value>,
}

pub(in crate::services::guild) async fn batch(db: &Database, row: &Run) -> AppResult<Batch> {
    let mut batch = Batch::default();
    if row.service_jobs.is_empty() {
        return Ok(batch);
    }
    let mut filter = source(row);
    let key = thread_key(db, row).await?;
    filter.extend(doc! {"_id":{"$in":&row.service_jobs},"api_key_id":key});
    let watches: Vec<Document> = db.collection::<Document>(WATCHES).find(filter)
        .projection(doc!{"state":1,"workspace_service":1,"operation_id":1,"cma.agent_id":1,"deadline":1,"expires_at":1})
        .await?.try_collect().await?;
    let now = DateTime::now();
    for id in &row.service_jobs {
        if let Some(w) = watches.iter().find(|w| w.get_str("_id") == Ok(id.as_str()))
            && matches!(w.get_str("state"), Ok("submitting" | "waiting"))
            && w.get_datetime("deadline").is_ok_and(|d| *d > now)
            && w.get_datetime("expires_at").is_ok_and(|d| *d > now)
        {
            let reference = json!({"service":w.get_str("workspace_service").ok(),
                "operation":w.get_str("operation_id").ok(),
                "agent":w.get_document("cma").and_then(|c|c.get_str("agent_id")).ok()});
            if crate::services::assistant_team_service::workspace_credential(&reference.to_string())
                .is_some()
            {
                batch.open.push(json!({"watch":id}));
            } else {
                batch.open.push(reference);
            }
        } else {
            batch.results.push(id.clone());
        }
    }
    Ok(batch)
}

/// Pin each outcome to this exact new turn. A concurrent enqueue or late
/// receipt conflicts with this transaction. Never persist plaintext in a run.
pub(super) async fn bind(
    db: &Database,
    tx: &mut ClientSession,
    row: &Run,
    thread: &AssistantConversation,
    turn: &str,
    results: &[String],
    destination: &str,
) -> AppResult<Vec<String>> {
    let mut remaining = row.service_jobs.clone();
    for id in results {
        let i = remaining.iter().position(|v| v == id).ok_or_else(invalid)?;
        remaining.remove(i);
        let mut filter = source(row);
        filter.extend(
            doc! {"_id":id,"api_key_id":&thread.credential_api_key_id,"workspace_result_turn":null},
        );
        let watches = db.collection::<Document>(WATCHES);
        let Some(w) = watches
            .find_one(filter.clone())
            .projection(doc! {"state":1,"deadline":1,"expires_at":1})
            .session(&mut *tx)
            .await?
        else {
            continue;
        };
        let mut fields = doc! {"state":"queued","workspace_run_id":destination,"workspace_result_turn":turn,"lease_id":null,"lease_until":null};
        match w.get_str("state") {
            Ok("ready" | "queued") => (),
            Ok("submitting" | "waiting")
                if w.get_datetime("deadline")
                    .is_ok_and(|d| *d <= DateTime::now())
                    || w.get_datetime("expires_at")
                        .is_ok_and(|d| *d <= DateTime::now()) =>
            {
                fields.insert("reason", "timeout");
            }
            Ok("cancelled" | "cancelling") => continue,
            _ => return Err(AppError::AssistantTurnActive),
        }
        watches
            .update_one(filter, doc! {"$set":fields})
            .session(&mut *tx)
            .await?;
    }
    Ok(remaining)
}

/// Server-only watch authentication. Never lend a later active turn, its
/// permissions or a new credential to the poller.
pub(crate) async fn polling_thread(
    db: &Database,
    w: &AsyncServiceOperation,
    key: &crate::models::api_key::ApiKey,
) -> AppResult<(
    AssistantConversation,
    crate::models::assistant_agent::AssistantAgent,
)> {
    let run = w.workspace_run_id.as_deref().ok_or_else(invalid)?;
    let lease = w.lease_id.as_deref().ok_or_else(invalid)?;
    if w.state != "waiting" {
        return Err(invalid());
    }
    let agent = watch_agent(db, w, key).await?;
    if db.collection::<Document>(crate::models::assistant_agent_credential::COLLECTION_NAME)
        .find_one(doc!{"user_id":&w.user_id,"api_key_id":&key.id,"conversation_id":&w.conversation_id,"collaboration":{"$ne":true}})
        .projection(doc!{"_id":1}).await?.is_none(){return Err(invalid());}
    let mut thread = db
        .collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
        .find_one(
            doc! {"_id":&w.conversation_id,"user_id":&w.user_id,"agent_id":&w.agent_id,
            "credential_api_key_id":&key.id,"guild_run_id":run,"automation_thread":true},
        )
        .await?
        .ok_or_else(invalid)?;
    if !thread.owns_agent(&w.agent_id)
        || thread.channel.is_some()
        || thread.guest_turn
        || thread.group_id.is_some()
        || thread.collaboration.is_some()
        || thread.shared_agent_thread
        || thread.stopped_window.is_some()
        || key.state_version < thread.credential_version_floor()
        || thread
            .active_turn
            .as_ref()
            .is_some_and(|t| t.stop_requested)
    {
        return Err(invalid());
    }
    let identity = doc! {"_id":run,"user_id":&w.user_id,"agent_id":&w.agent_id,
    "conversation_id":&w.conversation_id,"owner_kind":{"$ne":"organization"},
    "stop_check":null,"revoked":{"$ne":true},
    "$or":[{"turn_id":&w.turn_id},{"previous_turns":&w.turn_id},{"child_turns":&w.turn_id,"service_jobs":&w.id}]};
    let row = jobs(db)
        .find_one(identity.clone())
        .await?
        .ok_or_else(invalid)?;
    let mut live = if row.phase == "waiting" {
        if thread.active_turn.is_some() || !continuation::checked(w) {
            return Err(invalid());
        }
        continuation::parked(w)
    } else {
        let mut filter = store::live(run, row.epoch, row.generation);
        filter.insert("phase", doc! {"$in":["running","settled"]});
        filter
    };
    live.extend(identity);
    live.insert("generation", row.generation);

    if thread.active_turn.as_ref().is_some_and(|t| {
        t.guild.as_ref().is_none_or(|m| {
            m.worker_epoch != row.epoch || m.run_id != row.id || !m.owner_kind.is_person()
        })
    }) {
        return Err(invalid());
    }
    if store::revoked(db, &row).await?
        || store::share(db, &row).await?.is_none()
        || jobs(db).find_one(live).await?.is_none()
    {
        return Err(invalid());
    }
    let now = DateTime::now();
    if db.collection::<Document>(WATCHES).find_one(doc!{
        "_id":&w.id,"user_id":&w.user_id,"agent_id":&w.agent_id,"conversation_id":&w.conversation_id,
        "turn_id":&w.turn_id,"workspace_run_id":run,"api_key_id":&key.id,"service_id":&w.service_id,
        "lease_id":lease,"lease_until":{"$gt":now},"state":"waiting","deadline":{"$gt":now},"expires_at":{"$gt":now}
    }).projection(doc!{"_id":1}).await?.is_none() { return Err(invalid()); }
    thread.active_turn = None;
    Ok((thread, agent))
}

pub(crate) async fn watch_agent(
    db: &Database,
    w: &AsyncServiceOperation,
    key: &crate::models::api_key::ApiKey,
) -> AppResult<crate::models::assistant_agent::AssistantAgent> {
    if !key.is_active
        || key.expires_at.is_some_and(|at| at <= Utc::now())
        || key.assistant_group_id.is_some()
        || !crate::mw::auth::is_assistant_conversation_key_candidate(key)
        || key.id != w.api_key_id
        || key.user_id != w.user_id
        || !crate::mw::auth::scope_allows_rest_proxy(&key.scopes)
        || w.shared_execution.is_some()
        || w.delivery.invocation_id.is_some()
        || w.delivery.automation_work.is_some()
        || w.delivery.trigger_run_id.is_some()
        || w.delivery.origin != assistant_conversation::TurnOrigin::Trigger
    {
        return Err(invalid());
    }
    let agent = db
        .collection::<crate::models::assistant_agent::AssistantAgent>(
            crate::models::assistant_agent::COLLECTION_NAME,
        )
        .find_one(doc! {"_id":&w.agent_id,"user_id":&w.user_id,"destroyed_at":null})
        .await?
        .ok_or_else(invalid)?;
    if agent.is_nyxbot()
        || key.assistant_agent_owner_id.as_deref() != Some(w.user_id.as_str())
        || key.allow_all_services
        || key.allow_auto_connected_services
        || agent.grants.service_ids != key.allowed_service_ids
        || agent.grants.platform_service_ids != key.allowed_platform_service_ids
        || agent.operation_scopes != key.assistant_operation_scopes
        || !(key.allowed_service_ids.contains(&w.service_id)
            || key.allowed_platform_service_ids.contains(&w.service_id))
    {
        return Err(AppError::Forbidden(
            "Assistant service access changed".into(),
        ));
    }
    Ok(agent)
}
